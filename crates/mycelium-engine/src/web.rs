//! The browser entry point: the game's content is the bundle beside the
//! page.

use std::sync::Arc;

use mycelium_core::{BUNDLE_FILE, DiagnosticKind, unpack_bundle};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::console;

use crate::Error;
use crate::client::Game;

/// Start the game on the page and return at once: fetch [`BUNDLE_FILE`]
/// from beside the page, load it into the world and run until the page
/// closes. A failure to start is shown on the page. `content_dir` only names
/// the content in diagnostics, as it does natively.
pub fn run(content_dir: &str) -> Result<(), Error> {
    std::panic::set_hook(Box::new(|panic| {
        console::error_1(&panic.to_string().into());
    }));
    let label = format!("{}/", content_dir.trim_end_matches('/'));
    wasm_bindgen_futures::spawn_local(async move {
        let started = match fetch_bundle().await.and_then(|bytes| unpack_bundle(&bytes)) {
            Ok(source) => {
                let game = Game::new(Arc::new(source), label, seed(), server().as_deref());
                let config = game.config.clone();
                mycelium_client::run(config, game).map_err(Error::Client)
            }
            Err(problem) => Err(Error::Content(format!("{BUNDLE_FILE}: {problem}"))),
        };
        if let Err(error) = started {
            mycelium_client::show_failure(&error.to_string());
        }
    });
    Ok(())
}

/// The server the page address names: `?connect=<host[:port]>`, or a
/// `ws://` or `wss://` URL there, percent-encoded as a query value is.
fn server() -> Option<String> {
    let query = web_sys::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&query)
        .ok()?
        .get("connect")
}

/// The bundle's bytes, from a URL relative to the page.
async fn fetch_bundle() -> Result<Vec<u8>, String> {
    let window = web_sys::window().ok_or("no window")?;
    let response: web_sys::Response = JsFuture::from(window.fetch_with_str(BUNDLE_FILE))
        .await
        .map_err(|error| describe(&error))?
        .unchecked_into();
    if !response.ok() {
        return Err(format!("{} {}", response.status(), response.status_text())
            .trim_end()
            .to_string());
    }
    let body = response.array_buffer().map_err(|error| describe(&error))?;
    let buffer = JsFuture::from(body)
        .await
        .map_err(|error| describe(&error))?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// A JavaScript error's message.
fn describe(error: &JsValue) -> String {
    error.dyn_ref::<js_sys::Error>().map_or_else(
        || format!("{error:?}"),
        |error| String::from(error.message()),
    )
}

/// A fresh random stream each run.
fn seed() -> u64 {
    // 53 random bits: all a JavaScript number carries.
    (js_sys::Math::random() * (1u64 << 53) as f64) as u64
}

/// Write one diagnostic to the console: a script's print as a log line,
/// anything else as an error.
pub(crate) fn report(kind: DiagnosticKind, line: &str) {
    if kind == DiagnosticKind::Log {
        console::log_1(&line.into());
    } else {
        console::error_1(&line.into());
    }
}
