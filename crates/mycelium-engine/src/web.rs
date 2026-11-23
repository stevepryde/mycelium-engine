//! The browser entry point: the game's content is the bundle beside the
//! page or, in an editor build on a page the dev host serves, the files the
//! host sends.

use std::sync::Arc;

use mycelium_core::{BUNDLE_FILE, DiagnosticKind, unpack_bundle};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::console;

use crate::Error;
use crate::client::{Game, Observer};

/// Start the game on the page and return at once: load the game, run it
/// until the page closes, and show on the page why it cannot start.
///
/// The game is [`BUNDLE_FILE`], fetched from beside the page. An editor
/// build on a page whose address names a dev host's process and control
/// channel (`?process=<id>&control=<ws url>`) joins that host instead, and
/// runs the files it sends, of which `content_dir` (`game`) is the
/// directory; elsewhere `content_dir` only names the content in
/// diagnostics, as it does natively.
pub fn run(content_dir: &str) -> Result<(), Error> {
    launch(content_dir, None)
}

pub(crate) fn launch(content_dir: &str, observer: Option<Observer>) -> Result<(), Error> {
    std::panic::set_hook(Box::new(|panic| {
        let message = panic.to_string();
        console::error_1(&message.as_str().into());
        // The dev host sees no console, and a page cannot go on after a
        // panic.
        #[cfg(feature = "editor")]
        mycelium_editor::fail(&message);
    }));
    let label = format!("{}/", content_dir.trim_end_matches('/'));
    wasm_bindgen_futures::spawn_local(async move {
        // The dev host's channel is closed by now, if it was ever open.
        let result = load(label)
            .await
            .and_then(|game| game.play(observer).map_err(|error| error.to_string()));
        if let Err(problem) = result {
            mycelium_client::show_failure(&problem);
        }
    });
    Ok(())
}

/// Load the game from the dev host or the bundle beside the page.
async fn load(label: String) -> Result<Game, String> {
    let server = server();
    #[cfg(feature = "editor")]
    if let Some(game) = join_dev_host(&label, server.as_deref()) {
        return game.await;
    }
    let source = fetch_bundle()
        .await
        .and_then(|bytes| unpack_bundle(&bytes))
        .map_err(|problem| Error::Content(format!("{BUNDLE_FILE}: {problem}")).to_string())?;
    Ok(Game::new(
        Arc::new(source),
        label,
        seed(),
        server.as_deref(),
    ))
}

/// Join the dev host the page address names, if it names one, and build
/// the game from the files it sends. The page's title names it to the host.
#[cfg(feature = "editor")]
fn join_dev_host(
    label: &str,
    server: Option<&str>,
) -> Option<impl Future<Output = Result<Game, String>>> {
    let role = match server {
        Some(_) => mycelium_core::Role::Client,
        None => mycelium_core::Role::Standalone,
    };
    let title = web_sys::window()
        .and_then(|window| window.document())
        .map(|document| document.title())
        .unwrap_or_default();
    let connecting = mycelium_editor::EditorLink::connect(crate::tools::role_name(role), &title)?;
    let label = label.to_string();
    let server = server.map(str::to_string);
    Some(async move {
        let (link, files) = connecting.await?;
        let mut source = mycelium_core::MemorySource::new();
        let problems = crate::tools::put_files(&mut source, &label, files);
        let source = Arc::new(source);
        let mut game = Game::new(source.clone(), label, seed(), server.as_deref());
        game.process.reports.extend(problems);
        game.process.attach(link, source);
        Ok(game)
    })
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
