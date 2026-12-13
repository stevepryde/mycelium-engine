//! Outbound loopback WebSocket control-channel client (`DEV-2`, `HOT-2`, `HOT-5`).
//!
//! Note (`HOT-5`): `HeartbeatPing` messages are answered **exclusively on the main simulation
//! thread** inside [`EngineRuntime::poll_control`], never on the background socket I/O thread.
//! If a hot-reloaded Rust system enters an infinite loop on the simulation thread, heartbeats
//! cease and `mycelium-dev`'s watchdog samples and respawns the process.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::{
    Mutex,
    mpsc::{self, Receiver, Sender},
};

use mycelium_protocol::{
    ContentFile, ENGINE_VERSION, GameMessage, Hello, HostMessage, PROTOCOL_VERSION, Severity,
    WireDiagnostic,
};
#[cfg(not(target_arch = "wasm32"))]
use mycelium_protocol::{ENV_CONTROL_URL, ENV_PROCESS_ID};

use crate::runtime::EngineRuntime;

/// Lifecycle action requested by `mycelium-dev` over the control socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlDirective {
    Continue,
    Restart,
    Shutdown,
}

/// Non-blocking outbound WebSocket client handle driven from the simulation loop.
pub struct ControlClient {
    rx: Receiver<HostMessage>,
    deferred: Mutex<VecDeque<HostMessage>>,
    tx: Sender<GameMessage>,
    #[cfg(target_arch = "wasm32")]
    _ws: web_sys::WebSocket,
    #[cfg(target_arch = "wasm32")]
    pub(crate) annotation_replies: std::cell::RefCell<VecDeque<HostMessage>>,
    #[cfg(target_arch = "wasm32")]
    _on_open: wasm_bindgen::prelude::Closure<dyn FnMut()>,
    #[cfg(target_arch = "wasm32")]
    _on_message: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::MessageEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for ControlClient {
    fn drop(&mut self) {
        self._ws.set_onopen(None);
        self._ws.set_onmessage(None);
        let _ = self._ws.close();
    }
}

impl ControlClient {
    /// Connect to `MYCELIUM_CONTROL_URL` (native) or `?control=...` query parameter (`wasm32`) if configured.
    pub fn connect_from_env(role: &str, title: &str) -> Result<Option<Self>, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Ok(url) = std::env::var(ENV_CONTROL_URL) else {
                return Ok(None);
            };
            if url.trim().is_empty() {
                return Ok(None);
            }
            let process_id = std::env::var(ENV_PROCESS_ID).ok();
            Self::connect_native(&url, process_id, role, title).map(Some)
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self::connect_wasm(role, title)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_native(
        url: &str,
        process_id: Option<String>,
        role: &str,
        title: &str,
    ) -> Result<Self, String> {
        use tungstenite::Message;

        let (mut socket, _) =
            tungstenite::connect(url).map_err(|e| format!("connecting to {url}: {e}"))?;

        let hello = GameMessage::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id,
            role: role.to_string(),
            pid: Some(std::process::id()),
            title: title.to_string(),
        });
        let hello_json = serde_json::to_string(&hello).map_err(|e| e.to_string())?;
        socket
            .send(Message::Text(hello_json.into()))
            .map_err(|e| format!("sending Hello: {e}"))?;

        // Set the underlying TCP stream to short read timeout so a single thread can multiplex
        // outbound `GameMessage`s and inbound `HostMessage`s cleanly without `unsafe` or `tokio`.
        if let tungstenite::stream::MaybeTlsStream::Plain(tcp) = socket.get_ref() {
            let _ = tcp.set_read_timeout(Some(std::time::Duration::from_millis(5)));
        }

        let (in_tx, in_rx) = mpsc::channel::<HostMessage>();
        let (out_tx, out_rx) = mpsc::channel::<GameMessage>();

        std::thread::Builder::new()
            .name("mycelium-control-ws".into())
            .spawn(move || {
                loop {
                    while let Ok(outgoing) = out_rx.try_recv() {
                        if let Ok(text) = serde_json::to_string(&outgoing)
                            && socket.send(Message::Text(text.into())).is_err()
                        {
                            return;
                        }
                    }

                    match socket.read() {
                        Ok(Message::Text(txt)) => {
                            if let Ok(msg) = serde_json::from_str::<HostMessage>(txt.as_str())
                                && in_tx.send(msg).is_err()
                            {
                                return;
                            }
                        }
                        Ok(Message::Close(_)) => return,
                        Ok(_) => {}
                        Err(tungstenite::Error::Io(ref io_err))
                            if matches!(
                                io_err.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => return,
                    }
                }
            })
            .map_err(|e| format!("spawning control ws thread: {e}"))?;

        Ok(Self {
            rx: in_rx,
            deferred: Mutex::new(VecDeque::new()),
            tx: out_tx,
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn connect_wasm(role: &str, title: &str) -> Result<Option<Self>, String> {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::prelude::Closure;

        let Some(win) = web_sys::window() else {
            return Ok(None);
        };
        let search = win.location().search().unwrap_or_default();
        let (Some(url), process_id) = parse_wasm_query(&search) else {
            return Ok(None);
        };

        let ws = web_sys::WebSocket::new(&url)
            .map_err(|e| format!("WebSocket::new({url}) failed: {e:?}"))?;
        let (in_tx, in_rx) = mpsc::channel::<HostMessage>();
        let (out_tx, out_rx) = mpsc::channel::<GameMessage>();

        let on_message = Closure::wrap(Box::new(move |ev: web_sys::MessageEvent| {
            if let Some(txt) = ev.data().as_string()
                && let Ok(msg) = serde_json::from_str::<HostMessage>(&txt)
            {
                let _ = in_tx.send(msg);
            }
        }) as Box<dyn FnMut(web_sys::MessageEvent)>);
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id,
            role: role.to_string(),
            pid: None,
            title: title.to_string(),
        };
        let hello = match browser_proof(&win) {
            Some(proof) => GameMessage::BrowserHello { hello, proof },
            None => GameMessage::Hello(hello),
        };
        let ws_open = ws.clone();
        let mut hello_opt = Some(hello);
        let on_open = Closure::wrap(Box::new(move || {
            if let Some(h) = hello_opt.take()
                && let Ok(text) = serde_json::to_string(&h)
            {
                let _ = ws_open.send_with_str(&text);
            }
            while let Ok(msg) = out_rx.try_recv() {
                if let Ok(text) = serde_json::to_string(&msg) {
                    let _ = ws_open.send_with_str(&text);
                }
            }
        }) as Box<dyn FnMut()>);
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));

        Ok(Some(Self {
            rx: in_rx,
            deferred: Mutex::new(VecDeque::new()),
            tx: out_tx,
            _ws: ws,
            annotation_replies: std::cell::RefCell::default(),
            _on_open: on_open,
            _on_message: on_message,
        }))
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn browser_connected(&self) -> bool {
        self._ws.ready_state() == web_sys::WebSocket::OPEN
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn request_annotations(
        &self,
        request: mycelium_protocol::wire::BrowserAnnotationRequest,
    ) -> Result<(), String> {
        if !self.browser_connected() {
            return Err("Disconnected from the dev host".into());
        }
        let message = serde_json::to_string(&GameMessage::BrowserAnnotations { request })
            .map_err(|e| e.to_string())?;
        self._ws
            .send_with_str(&message)
            .map_err(|_| "Cannot reach the dev host".into())
    }

    /// Send an outbound [`GameMessage`] to `mycelium-dev`.
    pub fn send(&self, msg: GameMessage) {
        #[cfg(target_arch = "wasm32")]
        {
            if self._ws.ready_state() == web_sys::WebSocket::OPEN
                && let Ok(text) = serde_json::to_string(&msg)
            {
                let _ = self._ws.send_with_str(&text);
                return;
            }
        }
        let _ = self.tx.send(msg);
    }

    /// Push a message back into the deferred queue so `poll_control` handles it on the first frame.
    #[cfg(target_arch = "wasm32")]
    pub fn push_deferred(&self, msg: HostMessage) {
        self.deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(msg);
    }

    /// Drain all currently queued [`HostMessage`]s without blocking.
    pub fn try_recv(&self) -> Option<HostMessage> {
        self.try_recv_control().ok()
    }

    fn try_recv_control(&self) -> Result<HostMessage, mpsc::TryRecvError> {
        if let Some(msg) = self
            .deferred
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        {
            return Ok(msg);
        }
        #[cfg(target_arch = "wasm32")]
        if self._ws.ready_state() == web_sys::WebSocket::CLOSED {
            return Err(mpsc::TryRecvError::Disconnected);
        }
        self.rx.try_recv()
    }
}

#[cfg(target_arch = "wasm32")]
fn browser_proof(window: &web_sys::Window) -> Option<mycelium_protocol::wire::BrowserProof> {
    // Key by the entire launch URL, including the control endpoint. A URL
    // pointing at another socket must never receive this launch's credential.
    let key = format!("mycelium-launch:{}", window.location().href().ok()?);
    let storage = window.session_storage().ok().flatten();
    let proof = if let Some(meta) = window
        .document()?
        .get_element_by_id("mycelium-browser-launch")
    {
        meta.remove();
        let value = meta.get_attribute("content")?;
        if let Some(storage) = storage {
            let _ = storage.set_item(&key, &value);
        }
        value
    } else {
        storage?.get_item(&key).ok()??
    };
    Some(mycelium_protocol::wire::BrowserProof(proof))
}

#[cfg(target_arch = "wasm32")]
fn parse_wasm_query(search: &str) -> (Option<String>, Option<String>) {
    let trimmed = search.trim_start_matches('?');
    let mut control = None;
    let mut process = None;
    for pair in trimmed.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded = js_sys::decode_uri_component(v)
                .ok()
                .and_then(|s| s.as_string())
                .unwrap_or_else(|| v.to_string());
            if k == mycelium_protocol::QUERY_CONTROL_URL && !decoded.is_empty() {
                control = Some(decoded);
            } else if k == mycelium_protocol::QUERY_PROCESS_ID && !decoded.is_empty() {
                process = Some(decoded);
            }
        }
    }
    (control, process)
}

impl EngineRuntime {
    /// Decode a `HostMessage::Content` batch into `self.virtual_files` and queue virtual asset
    /// updates for `RenderBridge::assets`, returning any base64 decode diagnostics.
    pub fn apply_dev_content_files(&mut self, files: Vec<ContentFile>) -> Vec<WireDiagnostic> {
        use base64::Engine as _;
        let mut diagnostics = Vec::new();
        for file in files {
            if let Some(b64) = file.bytes_base64 {
                match base64::engine::general_purpose::STANDARD.decode(&b64) {
                    Ok(bytes) => {
                        let arc: Arc<[u8]> = Arc::from(bytes);
                        self.virtual_files
                            .insert(file.path.clone(), Arc::clone(&arc));
                        self.pending_virtual_assets.push((file.path, Some(arc)));
                    }
                    Err(err) => {
                        diagnostics.push(WireDiagnostic {
                            severity: Severity::Error,
                            message: format!(
                                "failed decoding HostMessage::Content `{}`: {err}",
                                file.path
                            ),
                            file: Some(file.path),
                            line: None,
                            column: None,
                        });
                    }
                }
            } else {
                self.virtual_files.remove(&file.path);
                self.pending_virtual_assets.push((file.path, None));
            }
        }
        diagnostics
    }

    /// Process all pending control-channel messages on the simulation thread (`DEV-2`, `HOT-2`, `HOT-5`).
    pub fn poll_control(&mut self, client: &ControlClient) -> ControlDirective {
        self.poll_control_with_bridge(
            client,
            #[cfg(feature = "client")]
            None,
        )
    }

    /// Process all pending control-channel messages while optionally sharing the window's live
    /// [`mycelium_render::RenderBridge`] for `observe_view`, `capture_clip`, and `audit_region`.
    pub fn poll_control_with_bridge(
        &mut self,
        client: &ControlClient,
        #[cfg(feature = "client")] mut live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> ControlDirective {
        for diag in self.shader_diagnostics.drain(..) {
            client.send(GameMessage::Diagnostic(diag));
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.poll_agent_replies(
            client,
            #[cfg(feature = "client")]
            live_bridge.as_deref_mut(),
        );
        if !self.forks.is_empty() {
            self.expire_forks(web_time::Instant::now());
        }
        loop {
            let msg = match client.try_recv_control() {
                Ok(msg) => msg,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.agent_status = Default::default();
                    self.forks.clear();
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        self.workers = None;
                    }
                    break;
                }
            };
            match msg {
                HostMessage::BrowserAnnotations { .. } => {
                    #[cfg(target_arch = "wasm32")]
                    client.annotation_replies.borrow_mut().push_back(msg);
                }
                HostMessage::AgentStatus { status } => self.agent_status = status,
                HostMessage::DirectorDelivery { id, error } => {
                    if let Some(error) = error {
                        self.delivery_errors.push_back(format!("{id}: {error}"));
                    }
                }
                HostMessage::Welcome => {}
                HostMessage::Content { files } => {
                    for diag in self.apply_dev_content_files(files) {
                        client.send(GameMessage::Diagnostic(diag));
                    }
                }
                HostMessage::FilesChanged { paths } => {
                    for err in self.reload_changed_files(&paths) {
                        client.send(GameMessage::Diagnostic(WireDiagnostic {
                            severity: Severity::Error,
                            message: err,
                            file: None,
                            line: None,
                            column: None,
                        }));
                    }
                }
                HostMessage::BuildDiagnostics { error_count } => {
                    self.host_compile_errors = error_count;
                }
                HostMessage::Refused { reason } => {
                    eprintln!("mycelium-engine: dev host refused connection: {reason}");
                    return ControlDirective::Shutdown;
                }
                HostMessage::HeartbeatPing { seq } => {
                    client.send(GameMessage::HeartbeatPong {
                        seq,
                        tick: self.world.tick(),
                    });
                }
                HostMessage::SwapLogic {
                    generation,
                    dylib_path,
                } => match self.swap_logic_dylib(generation, Path::new(&dylib_path)) {
                    Ok(report) => {
                        self.host_compile_errors = 0;
                        client.send(GameMessage::LogicSwapped {
                            generation,
                            tick: self.world.tick(),
                            migrated_components: report.migrated_components,
                            notices: report.notices,
                        });
                    }
                    Err(err) => {
                        client.send(GameMessage::Diagnostic(WireDiagnostic {
                            severity: Severity::Error,
                            message: format!("SwapLogic gen {generation} failed: {err}"),
                            file: Some(dylib_path),
                            line: None,
                            column: None,
                        }));
                    }
                },
                HostMessage::Request { id, tool, args } => {
                    #[cfg(not(target_arch = "wasm32"))]
                    match self.queue_agent_request(id, &tool, &args) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(error) => {
                            client.send(GameMessage::Response {
                                id,
                                outcome: mycelium_protocol::ToolOutcome::error(error),
                            });
                            continue;
                        }
                    }
                    let outcome = self.handle_tool_with_bridge(
                        &tool,
                        &args,
                        #[cfg(feature = "client")]
                        live_bridge.as_deref_mut(),
                    );
                    for diag in self.shader_diagnostics.drain(..) {
                        client.send(GameMessage::Diagnostic(diag));
                    }
                    client.send(GameMessage::Response { id, outcome });
                }
                HostMessage::Restart => return ControlDirective::Restart,
                HostMessage::Shutdown => return ControlDirective::Shutdown,
            }
        }
        ControlDirective::Continue
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use mycelium_api::prelude::*;
    use mycelium_protocol::ContentFile;

    use crate::runtime::{EngineRuntime, RuntimeManifest};

    #[cfg(not(target_arch = "wasm32"))]
    #[path = "workers.rs"]
    mod workers;

    export_game!(
        components: [],
        events: [],
        tuners: [],
        systems: [],
        procgen: [],
        probes: [],
    );

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn disconnect_and_inactivity_discard_forks_while_paused() {
        use mycelium_protocol::ToolOutcome;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let mut rt =
            EngineRuntime::new(logic_vtable(), SimRole::Standalone, dir.path().into()).unwrap();
        rt.paused = true;
        let (send, rx) = std::sync::mpsc::channel();
        let client = super::ControlClient {
            rx,
            tx: std::sync::mpsc::channel().0,
            deferred: Default::default(),
        };
        let target = json!({"target": "pending"});
        let start = |rt: &mut EngineRuntime| {
            let _ = rt.handle_tool("fork_world", &json!({"name": "pending"}));
            assert!(matches!(
                rt.handle_tool("step_sim", &target),
                ToolOutcome::Ok { .. }
            ));
        };
        start(&mut rt);
        rt.expire_forks(web_time::Instant::now() + std::time::Duration::from_secs(360));
        assert!(matches!(
            rt.handle_tool("step_sim", &target),
            ToolOutcome::Error { .. }
        ));

        start(&mut rt);
        drop(send);
        rt.poll_control(&client);
        assert!(matches!(
            rt.handle_tool("step_sim", &target),
            ToolOutcome::Error { .. }
        ));
        assert_eq!(rt.world.tick(), 0);
    }

    #[test]
    fn dev_content_message_updates_virtual_files_and_reloads_ron_without_disk() {
        let empty_dir = tempfile::tempdir().unwrap();
        let vtable = logic_vtable();
        let mut rt = EngineRuntime::with_manifest(
            vtable,
            SimRole::Standalone,
            empty_dir.path().to_path_buf(),
            RuntimeManifest::default(),
        )
        .expect("runtime");

        let prefab_ron = r#"(
    slug: "virtual_crate",
    components: {},
)"#;
        let region_ron = r#"(
    slug: "virtual_yard",
    stamps: [
        (
            key: "pad",
            priority: 1,
            shape: Box3d(center: (8.0, 0.0, 8.0), half_extents: (4.0, 2.0, 4.0)),
            op: Flatten(target_y: 1.5, falloff: 1.0),
        ),
    ],
)"#;
        let engine_ron = r#"(
    title: "VirtualBrowserDev",
    chunk_size: 32,
    tick_hz: 60,
    sim_radius: 1,
    render_radius: 2,
    world_seed: 99,
)"#;
        let wgsl = "fn material_surface(s: MaterialSurface) -> MaterialSurface { return s; }";

        let encode = |s: &str| Some(base64::engine::general_purpose::STANDARD.encode(s.as_bytes()));
        let diags = rt.apply_dev_content_files(vec![
            ContentFile {
                path: "world/prefabs/crate.prefab.ron".to_string(),
                bytes_base64: encode(prefab_ron),
            },
            ContentFile {
                path: "world/regions/yard.region.ron".to_string(),
                bytes_base64: encode(region_ron),
            },
            ContentFile {
                path: "engine.ron".to_string(),
                bytes_base64: encode(engine_ron),
            },
            ContentFile {
                path: "shaders/custom.wgsl".to_string(),
                bytes_base64: encode(wgsl),
            },
        ]);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        assert_eq!(rt.virtual_files.len(), 4);
        assert_eq!(rt.pending_virtual_assets.len(), 4);

        let before_gen = rt.input_config_generation;
        let errs = rt.reload_changed_files(&[
            "world/prefabs/crate.prefab.ron".to_string(),
            "world/regions/yard.region.ron".to_string(),
            "engine.ron".to_string(),
            "shaders/custom.wgsl".to_string(),
        ]);
        assert!(errs.is_empty(), "virtual reload failed: {errs:?}");
        assert!(rt.world_manager.prefabs.get("virtual_crate").is_some());
        assert!(rt.streaming_enabled);
        assert_eq!(rt.manifest.title, "VirtualBrowserDev");
        assert_eq!(rt.input_config_generation, before_gen + 1);
        assert_eq!(rt.dirty_shaders, vec!["shaders/custom.wgsl".to_string()]);
        assert_eq!(
            rt.collect_initial_shader_paths(),
            vec!["shaders/custom.wgsl".to_string()]
        );
        assert_eq!(
            rt.read_project_text("shaders/custom.wgsl").as_deref(),
            Some(wgsl)
        );

        #[cfg(feature = "client")]
        {
            let mut assets = mycelium_render::AssetSource::new();
            for (path, maybe_bytes) in rt.pending_virtual_assets.drain(..) {
                if let Some(bytes) = maybe_bytes {
                    assets.insert_virtual(&path, bytes);
                }
            }
            assert!(assets.exists_path("shaders/custom.wgsl"));
            let id = assets.register_path("shaders/custom.wgsl");
            assert_eq!(assets.load_utf8(id).unwrap(), wgsl);
        }
    }
}
