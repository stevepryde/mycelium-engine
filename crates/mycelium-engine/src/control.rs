//! Outbound loopback WebSocket control-channel client (`DEV-2`, `HOT-2`, `HOT-5`).
//!
//! Note (`HOT-5`): `HeartbeatPing` messages are answered **exclusively on the main simulation
//! thread** inside [`EngineRuntime::poll_control`], never on the background socket I/O thread.
//! If a hot-reloaded Rust system enters an infinite loop on the simulation thread, heartbeats
//! cease and `mycelium-dev`'s watchdog samples and respawns the process.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

use mycelium_protocol::{
    ENGINE_VERSION, GameMessage, Hello, HostMessage, PROTOCOL_VERSION, Severity, WireDiagnostic,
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
    tx: Sender<GameMessage>,
    #[cfg(target_arch = "wasm32")]
    _ws: web_sys::WebSocket,
    #[cfg(target_arch = "wasm32")]
    _on_message: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::MessageEvent)>,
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

        let hello = GameMessage::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id,
            role: role.to_string(),
            pid: None,
            title: title.to_string(),
        });
        let ws_open = ws.clone();
        let on_open = Closure::once(move || {
            if let Ok(text) = serde_json::to_string(&hello) {
                let _ = ws_open.send_with_str(&text);
            }
            while let Ok(msg) = out_rx.try_recv() {
                if let Ok(text) = serde_json::to_string(&msg) {
                    let _ = ws_open.send_with_str(&text);
                }
            }
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        on_open.forget();

        Ok(Some(Self {
            rx: in_rx,
            tx: out_tx,
            _ws: ws,
            _on_message: on_message,
        }))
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

    /// Drain all currently queued [`HostMessage`]s without blocking.
    pub fn try_recv(&self) -> Option<HostMessage> {
        self.rx.try_recv().ok()
    }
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
    /// Process all pending control-channel messages on the simulation thread (`DEV-2`, `HOT-2`, `HOT-5`).
    pub fn poll_control(&mut self, client: &ControlClient) -> ControlDirective {
        while let Some(msg) = client.try_recv() {
            match msg {
                HostMessage::Welcome => {}
                HostMessage::Content { files } => {
                    use base64::Engine as _;
                    for file in files {
                        if let Some(b64) = file.bytes_base64 {
                            match base64::engine::general_purpose::STANDARD.decode(&b64) {
                                Ok(bytes) => {
                                    self.pending_virtual_assets.push((file.path, Some(bytes)));
                                }
                                Err(err) => {
                                    client.send(GameMessage::Diagnostic(WireDiagnostic {
                                        severity: Severity::Error,
                                        message: format!(
                                            "failed decoding HostMessage::Content `{}`: {err}",
                                            file.path
                                        ),
                                        file: Some(file.path),
                                        line: None,
                                        column: None,
                                    }));
                                }
                            }
                        } else {
                            self.pending_virtual_assets.push((file.path, None));
                        }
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
                    let outcome = self.handle_tool(&tool, &args);
                    client.send(GameMessage::Response { id, outcome });
                }
                HostMessage::Restart => return ControlDirective::Restart,
                HostMessage::Shutdown => return ControlDirective::Shutdown,
            }
        }
        ControlDirective::Continue
    }
}
