//! Asynchronous `wasm32` browser client bootstrap, `game.bundle` fetch, dev-host initial content
//! sync, and DOM boot-overlay status reporting (`PROJ-6`, `PROJ-7`, `ARCH-10`, `D-25`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use mycelium_api::{LogicVTable, SimRole};
use mycelium_schema::BundleReader;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

#[cfg(feature = "dev")]
use crate::control::ControlClient;
use crate::net_bundle::{load_manifest_from_bundle_or_virtual, parse_browser_query_params};
use crate::runtime::EngineRuntime;
use crate::window_app::ClientWindowApp;

/// High-level browser boot lifecycle state exposed to diagnostics and `#mycelium-boot-overlay`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserBootPhase {
    Booting,
    FetchingContent,
    InitializingRuntimeAndGpu,
    CompilingPipelines,
    Running,
    Error,
}

/// Spawn the asynchronous browser client lifecycle onto the browser microtask queue.
pub(crate) fn spawn_browser_client(vtable: &'static LogicVTable, role: SimRole, args: Vec<String>) {
    console_error_panic_hook::set_once();
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(err) = boot_browser_client_async(vtable, role, &args).await {
            report_browser_fatal_error(&err);
        }
    });
}

async fn boot_browser_client_async(
    vtable: &'static LogicVTable,
    role: SimRole,
    args: &[String],
) -> Result<(), String> {
    let win = web_sys::window().ok_or_else(|| "browser window is unavailable".to_string())?;

    // 1. WebGPU preflight check before allocating runtime or downloading large assets.
    let has_webgpu = js_sys::Reflect::get(&win, &JsValue::from_str("navigator"))
        .ok()
        .and_then(|nav| js_sys::Reflect::get(&nav, &JsValue::from_str("gpu")).ok())
        .is_some_and(|gpu| !gpu.is_undefined() && !gpu.is_null());
    if !has_webgpu {
        return Err(
            "WebGPU is not available in this browser. Please use Chromium 113+, Edge 113+, Firefox 141+, or Safari 26+ with WebGPU enabled."
                .to_string(),
        );
    }

    // 2. Parse URL search parameters (`?connect=`, `?name=`, `?compile_jobs=`, `?control=`).
    let search = win.location().search().unwrap_or_default();
    let query = parse_browser_query_params(&search);
    let allow_missing_dev_bundle = cfg!(feature = "dev") && query.has_dev_control;

    // 3. Fetch & verify `game.bundle` (or reuse parallel `__MYCELIUM_BUNDLE_PROMISE` / preloaded bytes).
    let bundle_bytes = fetch_bundle_bytes_async(&win, allow_missing_dev_bundle).await?;

    // 4. Dev-mode browser control socket & initial virtual content sync (`myce dev`).
    #[cfg_attr(not(feature = "dev"), allow(unused_mut))]
    let mut initial_virtual_files: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
    #[cfg(feature = "dev")]
    let control = {
        let client =
            ControlClient::connect_from_env(crate::role_name(role), "Mycelium Browser Dev")?;
        if bundle_bytes.is_none()
            && let Some(ref ctrl) = client
        {
            set_browser_boot_status("Syncing project files from myce dev…");
            sync_initial_dev_content(&win, ctrl, &mut initial_virtual_files).await?;
        }
        client
    };

    // 5. Load manifest & construct `EngineRuntime` with bundle / virtual world content before networking.
    set_browser_boot_status("Initializing WebGPU…");
    let manifest =
        load_manifest_from_bundle_or_virtual(bundle_bytes.as_deref(), &initial_virtual_files)?;
    let mut runtime = EngineRuntime::with_manifest_and_bundle_and_virtual(
        vtable,
        role,
        PathBuf::from("."),
        manifest,
        bundle_bytes,
        initial_virtual_files,
    )?;

    if let Some(doc) = win.document() {
        doc.set_title(&runtime.manifest.title);
    }

    let player_name = crate::parse_str_flag(args, "--name").or(query.player_name.as_deref());
    if role == SimRole::Client {
        let _ = runtime
            .detect_and_connect_browser_ws(crate::parse_str_flag(args, "--connect"), player_name)?;
    }

    // 6. Launch interactive `WindowRunner` on `#mycelium-canvas`.
    let compile_jobs = crate::parse_str_flag(args, "--compile-jobs")
        .and_then(|v| v.parse::<usize>().ok())
        .or(query.compile_jobs);
    let win_cfg = mycelium_render::WindowConfig {
        title: runtime.manifest.title.clone(),
        width: runtime.manifest.canvas.0.max(320),
        height: runtime.manifest.canvas.1.max(240),
        vsync: true,
        chunk_size: runtime.world_manager.chunk_size,
        resizable: true,
    };
    let app = ClientWindowApp::new_with_compile_budget(
        runtime,
        compile_jobs,
        #[cfg(feature = "dev")]
        control,
    );
    mycelium_render::run_window(win_cfg, app)
}

async fn fetch_bundle_bytes_async(
    win: &web_sys::Window,
    allow_missing_dev_bundle: bool,
) -> Result<Option<Vec<u8>>, String> {
    set_browser_boot_status("Downloading game.bundle…");
    let global = js_sys::global();

    // Priority 1: preloaded `globalThis.__MYCELIUM_BUNDLE_BYTES` (`Uint8Array`).
    let preloaded_key = JsValue::from_str("__MYCELIUM_BUNDLE_BYTES");
    if let Ok(val) = js_sys::Reflect::get(&global, &preloaded_key)
        && let Ok(arr) = val.dyn_into::<js_sys::Uint8Array>()
        && arr.length() > 0
    {
        let bytes = arr.to_vec();
        let _ = js_sys::Reflect::delete_property(&global, &preloaded_key);
        verify_bundle_bytes(&bytes)?;
        return Ok(Some(bytes));
    }

    // Priority 2: parallel `globalThis.__MYCELIUM_BUNDLE_PROMISE`, or fresh `fetch("./game.bundle")`.
    let promise_key = JsValue::from_str("__MYCELIUM_BUNDLE_PROMISE");
    let fetch_promise = if let Ok(val) = js_sys::Reflect::get(&global, &promise_key)
        && let Ok(promise) = val.dyn_into::<js_sys::Promise>()
    {
        let _ = js_sys::Reflect::delete_property(&global, &promise_key);
        promise
    } else {
        win.fetch_with_str("./game.bundle")
    };

    let resp_val = match JsFuture::from(fetch_promise).await {
        Ok(val) => val,
        Err(err) => {
            if allow_missing_dev_bundle {
                return Ok(None);
            }
            return Err(format!("Failed to fetch ./game.bundle: {err:?}"));
        }
    };
    let resp: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| "fetch('./game.bundle') did not resolve to a Response".to_string())?;

    if resp.ok() {
        let buf_promise = resp
            .array_buffer()
            .map_err(|err| format!("Failed reading game.bundle body: {err:?}"))?;
        let buf = JsFuture::from(buf_promise)
            .await
            .map_err(|err| format!("Failed awaiting game.bundle ArrayBuffer: {err:?}"))?;
        let bytes = js_sys::Uint8Array::new(&buf).to_vec();
        verify_bundle_bytes(&bytes)?;
        return Ok(Some(bytes));
    }

    if resp.status() == 404 && allow_missing_dev_bundle {
        return Ok(None);
    }

    Err(format!(
        "Failed to fetch ./game.bundle (HTTP {})",
        resp.status()
    ))
}

fn verify_bundle_bytes(bytes: &[u8]) -> Result<(), String> {
    let reader = BundleReader::from_slice(bytes)
        .map_err(|err| format!("Invalid game.bundle archive: {err}"))?;
    reader
        .verify_hashes()
        .map_err(|err| format!("Corrupt game.bundle hash check: {err}"))
}

#[cfg(feature = "dev")]
async fn sync_initial_dev_content(
    win: &web_sys::Window,
    client: &ControlClient,
    out: &mut BTreeMap<String, Arc<[u8]>>,
) -> Result<(), String> {
    use base64::Engine as _;
    use mycelium_protocol::{GameMessage, HostMessage};

    const MAX_SLICES: usize = 120; // 120 * 25 ms = 3_000 ms cap
    let mut received_content = false;
    for _ in 0..MAX_SLICES {
        while let Some(msg) = client.try_recv() {
            match msg {
                HostMessage::Welcome => {}
                HostMessage::Content { files } => {
                    for file in files {
                        if let Some(b64) = file.bytes_base64 {
                            if let Ok(decoded) =
                                base64::engine::general_purpose::STANDARD.decode(&b64)
                            {
                                out.insert(file.path, Arc::from(decoded));
                            }
                        } else {
                            out.remove(&file.path);
                        }
                    }
                    received_content = true;
                }
                HostMessage::HeartbeatPing { seq } => {
                    client.send(GameMessage::HeartbeatPong { seq, tick: 0 });
                }
                HostMessage::Refused { reason } => {
                    return Err(format!("myce dev refused control connection: {reason}"));
                }
                HostMessage::Shutdown => {
                    return Err("myce dev requested shutdown during browser boot".to_string());
                }
                HostMessage::FilesChanged { .. }
                | HostMessage::SwapLogic { .. }
                | HostMessage::Request { .. }
                | HostMessage::Restart => {}
            }
        }
        if received_content {
            break;
        }
        sleep_ms_wasm(win, 25).await;
    }
    Ok(())
}

#[cfg(feature = "dev")]
async fn sleep_ms_wasm(win: &web_sys::Window, ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(promise).await;
}

/// Update the `#mycelium-boot-status` text node inside the HTML boot overlay if present.
pub fn set_browser_boot_status(text: &str) {
    if let Some(status) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("mycelium-boot-status"))
    {
        status.set_text_content(Some(text));
    }
}

/// Hide the HTML `#mycelium-boot-overlay` once the WebGPU canvas presents its first frame.
pub fn hide_browser_boot_overlay() {
    if let Some(overlay) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id("mycelium-boot-overlay"))
    {
        let _ = overlay.set_attribute("hidden", "");
        if let Ok(html_el) = overlay.dyn_into::<web_sys::HtmlElement>() {
            let _ = html_el.style().set_property("display", "none");
        }
    }
}

/// Surface a fatal browser boot error to `console.error`, `globalThis.__MYCELIUM_BOOT_ERROR`,
/// and `#mycelium-boot-overlay` (`role="alert"`) for both human users and automated tests.
pub fn report_browser_fatal_error(msg: &str) {
    web_sys::console::error_1(&JsValue::from_str(msg));
    let global = js_sys::global();
    let _ = js_sys::Reflect::set(
        &global,
        &JsValue::from_str("__MYCELIUM_BOOT_ERROR"),
        &JsValue::from_str(msg),
    );
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        if let Some(overlay) = doc.get_element_by_id("mycelium-boot-overlay") {
            let _ = overlay.remove_attribute("hidden");
            let _ = overlay.set_attribute("role", "alert");
            if let Ok(html_el) = overlay.clone().dyn_into::<web_sys::HtmlElement>() {
                let _ = html_el.style().set_property("display", "flex");
            }
            let existing = overlay.class_name();
            if !existing.split_whitespace().any(|c| c == "error") {
                let next = if existing.is_empty() {
                    "error".to_string()
                } else {
                    format!("{existing} error")
                };
                overlay.set_class_name(&next);
            }
        }
        if let Some(status) = doc.get_element_by_id("mycelium-boot-status") {
            status.set_text_content(Some(msg));
        }
    }
}
