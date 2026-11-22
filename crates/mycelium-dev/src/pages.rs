//! The web listener: serves the last build of each browser role under `/<role>/`, and
//! nothing else.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::host::Host;

pub fn router(host: Arc<Host>) -> axum::Router {
    axum::Router::new()
        .route("/{role}/", get(index))
        .route("/{role}/{*file}", get(file))
        .with_state(host)
}

async fn index(State(host): State<Arc<Host>>, Path(role): Path<String>) -> Response {
    serve(&host, &role, "index.html").await
}

async fn file(
    State(host): State<Arc<Host>>,
    Path((role, file)): Path<(String, String)>,
) -> Response {
    serve(&host, &role, &file).await
}

/// `file` of the role's build: never cached, since every build replaces it, and only the
/// page, its scripts and its module.
async fn serve(host: &Host, role: &str, file: &str) -> Response {
    let not_found = || StatusCode::NOT_FOUND.into_response();
    let Some(dir) = host.page_dir(role) else {
        return not_found();
    };
    // Plain names under the build directory only: nothing that climbs out of it.
    let outside =
        |part: &str| matches!(part, "" | "." | "..") || part.contains('\\') || part.contains(':');
    if file.split('/').any(outside) {
        return not_found();
    }
    let content_type = match file.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("wasm") => "application/wasm",
        _ => return not_found(),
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
