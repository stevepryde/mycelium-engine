//! Static HTTP server for browser role builds (`/<role>/`) with `Cache-Control: no-store`.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::host::DevHost;

pub fn router(host: DevHost) -> axum::Router {
    axum::Router::new()
        .route("/{role}/", get(index))
        .route("/{role}/{*file}", get(file))
        .with_state(host)
}

async fn index(
    State(host): State<DevHost>,
    Path(role): Path<String>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(dir) = host.page_dir(&role) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(mut html) = tokio::fs::read_to_string(dir.join("index.html")).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if method == Method::GET
        && let Some(proof) = launch_proof(&host, &role, &uri, &headers)
    {
        html = html.replacen(
            "<head>",
            &format!(r#"<head><meta id="mycelium-browser-launch" content="{proof}">"#),
            1,
        );
    }
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
            (
                header::HeaderName::from_static("cross-origin-opener-policy"),
                "same-origin",
            ),
        ],
        html,
    )
        .into_response()
}

/// A fetch, iframe, prefetch or different role URL must not claim the launch.
fn launch_proof(host: &DevHost, role: &str, uri: &Uri, headers: &HeaderMap) -> Option<String> {
    if headers.get("sec-fetch-dest")? != "document"
        || headers.get("sec-fetch-mode")? != "navigate"
        || headers.contains_key("sec-purpose")
        || headers.contains_key("purpose")
        || headers.get(header::HOST)?.to_str().ok()? != host.web_origin().strip_prefix("http://")?
    {
        return None;
    }
    let url = format!("{}{}", host.web_origin(), uri.path_and_query()?);
    let processes = host
        .inner
        .processes
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let process = processes.values().find(|p| {
        p.running && p.browser && p.role == role && p.page_url.as_deref() == Some(&url)
    })?;
    process
        .director_route
        .as_ref()?
        .browser_launch
        .issue()
        .map(str::to_owned)
}

async fn file(State(host): State<DevHost>, Path((role, file)): Path<(String, String)>) -> Response {
    serve(&host, &role, &file).await
}

pub(crate) fn content_type_for_file(file: &str) -> Option<&'static str> {
    match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => Some("text/html; charset=utf-8"),
        Some("js" | "mjs") => Some("text/javascript; charset=utf-8"),
        Some("wasm") => Some("application/wasm"),
        Some("bundle") => Some("application/octet-stream"),
        Some("txt") => Some("text/plain; charset=utf-8"),
        Some("json") => Some("application/json; charset=utf-8"),
        _ => None,
    }
}

async fn serve(host: &DevHost, role: &str, file: &str) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Some(dir) = host.page_dir(role) else {
        return not_found();
    };
    let unsafe_segment =
        |part: &str| matches!(part, "" | "." | "..") || part.contains('\\') || part.contains(':');
    if file.split('/').any(unsafe_segment) {
        return not_found();
    }
    let Some(content_type) = content_type_for_file(file) else {
        return not_found();
    };
    match tokio::fs::read(dir.join(file)).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => not_found(),
    }
}

impl DevHost {
    /// Wasm cannot swap the native dylib. Keep the last working page on a
    /// build error and reload only once the replacement is ready to serve.
    pub(crate) async fn rebuild_pages(self, mut updates: tokio::sync::watch::Receiver<u64>) {
        use mycelium_protocol::HostMessage;
        while updates.changed().await.is_ok() {
            let roles: std::collections::BTreeSet<_> = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .filter(|p| p.running && p.browser)
                .map(|p| p.role.clone())
                .collect();
            for role in roles {
                let Some(config) = self.config().roles.get(&role).cloned() else {
                    continue;
                };
                let name = role.clone();
                let host = self.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let _guard = host
                        .inner
                        .web_build
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    crate::export::build_browser_page(
                        host.project_root(),
                        &name,
                        &config,
                        &host.config().title,
                    )
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|x| x);
                if updates.has_changed().unwrap_or(true)
                    || self.inner.compiler.active_build_failure().is_some()
                {
                    break;
                }
                let mut games = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                for game in games
                    .values_mut()
                    .filter(|p| p.running && p.browser && p.role == role)
                {
                    if let Err(error) = &result {
                        game.push_log(true, format!("Browser build failed: {error}"));
                    }
                    if let Some(link) = &game.link {
                        let _ = link.tx.send(HostMessage::BuildDiagnostics {
                            error_count: usize::from(result.is_err()),
                        });
                        if result.is_ok() {
                            let _ = link.tx.send(HostMessage::Restart);
                        }
                    }
                }
            }
        }
    }
}
