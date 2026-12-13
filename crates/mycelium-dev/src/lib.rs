//! Out-of-process MCP development host (`mycelium-dev`).

pub mod assets;
mod assets_audio;
pub mod assets_glb;
pub mod assets_media;
mod assets_mesh;
pub mod blake3_hash;
mod browser_annotations;
pub mod bundle;
pub mod compiler;
pub mod control;
mod delivery;
pub mod export;
pub mod host;
mod host_control;
mod host_launch;
pub mod mcp;
pub mod notices;
pub mod pages;
mod session;
pub use session::{find_project_root, run_cli_session, run_dev_session};
pub mod watch;
mod watchdog;
pub mod wgsl_check;
mod wgsl_lex;

#[cfg(test)]
mod assets_tests;
#[cfg(test)]
mod export_tests;
#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mycelium_protocol::EngineConfig;
use notify::RecommendedWatcher;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub use assets::{
    AssetCompiler, AssetIngestSummary, AssetKind, MAX_MESH_LODS, MAX_MESH_TRIANGLES,
    MAX_TEXTURE_DIM,
};
pub use bundle::{BUNDLE_FILENAME, BundleEntry, BundleManifest, BundleReader, pack_bundle};
pub use compiler::{BuildStatusSnapshot, Compiler, SyncOutcome, parse_rustc_json_diagnostics};
pub use export::{
    ExportReport, ExportTarget, NOTICES_FILENAME, WEB_HEADERS_FILENAME, export_target,
    generate_third_party_notices, generate_third_party_notices_for_target,
};
pub use host::DevHost;
pub use wgsl_check::validate_wgsl_shaders_dir;

/// Running dev host server handles (MCP HTTP, WebSocket control hub, web static pages,
/// file watcher, and Hang Watchdog).
pub struct RunningDevHost {
    pub mcp_addr: SocketAddr,
    pub control_addr: SocketAddr,
    pub web_addr: SocketAddr,
    pub host: DevHost,
    tasks: Vec<JoinHandle<()>>,
    _watcher: Option<RecommendedWatcher>,
}

impl RunningDevHost {
    pub async fn stop_all(&self) {
        self.host.stop_all().await;
    }
}

impl Drop for RunningDevHost {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.host.kill_all_now();
    }
}

/// Load `engine.ron` from `project_root`, falling back to [`EngineConfig::default`] if absent.
pub fn load_engine_config(project_root: &Path) -> Result<EngineConfig, String> {
    let manifest = project_root.join("engine.ron");
    if !manifest.is_file() {
        return Ok(EngineConfig::default());
    }
    let text = std::fs::read_to_string(&manifest)
        .map_err(|e| format!("reading {}: {e}", manifest.display()))?;
    EngineConfig::from_ron_str(&text)
}

/// Start all dev-host listeners and background tasks, returning a [`RunningDevHost`] handle.
pub async fn start_dev_host(
    project_root: &Path,
    port_override: Option<u16>,
) -> Result<RunningDevHost, String> {
    let root = project_root
        .canonicalize()
        .map_err(|e| format!("canonicalizing {}: {e}", project_root.display()))?;
    let mut config = load_engine_config(&root)?;
    if let Some(port) = port_override {
        config.mcp_port = port;
    }

    let loopback = Ipv4Addr::LOCALHOST;
    let mcp_listener = TcpListener::bind((loopback, config.mcp_port))
        .await
        .map_err(|e| format!("binding MCP port {}: {e}", config.mcp_port))?;
    let mcp_addr = mcp_listener
        .local_addr()
        .map_err(|e| format!("mcp local_addr: {e}"))?;

    let control_port = config.mcp_port.checked_add(1).unwrap_or(0);
    let control_listener = match TcpListener::bind((loopback, control_port)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind((loopback, 0))
            .await
            .map_err(|e| format!("binding control socket: {e}"))?,
    };
    let control_addr = control_listener
        .local_addr()
        .map_err(|e| format!("control local_addr: {e}"))?;

    let web_listener = TcpListener::bind((loopback, 0))
        .await
        .map_err(|e| format!("binding web socket: {e}"))?;
    let web_addr = web_listener
        .local_addr()
        .map_err(|e| format!("web local_addr: {e}"))?;

    let host = DevHost::new(
        root.clone(),
        config,
        format!("ws://{control_addr}"),
        format!("http://{web_addr}"),
    );

    let control_task = tokio::spawn(control::serve(control_listener, host.clone()));
    let web_router = pages::router(host.clone());
    let web_task = tokio::spawn(async move {
        if let Err(e) = axum::serve(web_listener, web_router).await {
            eprintln!("mycelium-dev: web server stopped: {e}");
        }
    });
    let watchdog_task = host.spawn_watchdog();
    let monitor = tokio::spawn(host.clone().monitor_agents());
    let web_rebuild = tokio::spawn(
        host.clone()
            .rebuild_pages(host.inner.rebuild_web.subscribe()),
    );

    let watch_host = host.clone();
    let watcher = compiler::spawn_watcher(&root, move || watch_host.sync_from_watcher()).ok();

    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = None;
    let handler = mcp::McpHandler { host: host.clone() };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(sessions),
        StreamableHttpServerConfig::default().enforce_origin_validation(),
    );
    let mcp_router = axum::Router::new().nest_service("/mcp", service);
    let mcp_task = tokio::spawn(async move {
        if let Err(e) = axum::serve(mcp_listener, mcp_router).await {
            eprintln!("mycelium-dev: MCP server stopped: {e}");
        }
    });

    Ok(RunningDevHost {
        mcp_addr,
        control_addr,
        web_addr,
        host,
        tasks: vec![
            control_task,
            web_task,
            watchdog_task,
            mcp_task,
            monitor,
            web_rebuild,
        ],
        _watcher: watcher,
    })
}

/// Serve `project_root` over HTTP MCP (`127.0.0.1:<mcp_port>/mcp`) until shutdown signal (`DEV-1`).
pub async fn serve_project(
    project_root: PathBuf,
    port_override: Option<u16>,
) -> Result<(), String> {
    let running = start_dev_host(&project_root, port_override).await?;
    eprintln!(
        "mycelium-dev: MCP endpoint at http://{}/mcp (control ws://{}, web http://{})",
        running.mcp_addr, running.control_addr, running.web_addr
    );
    let sig_res = wait_for_shutdown_signal().await;
    running.stop_all().await;
    drop(running);
    sig_res.map_err(|e| format!("signal handler error: {e}"))
}

/// Synchronous entry point called by `shells/dev` (`PROJ-1`).
pub fn run_dev_host(project_root: PathBuf, port_override: Option<u16>) -> Result<(), String> {
    let mut args: Vec<_> = std::env::args().skip(1).collect();
    if let Some(port) = port_override
        && !args.iter().any(|arg| arg == "--port")
    {
        args.extend(["--port".to_owned(), port.to_string()]);
    }
    run_dev_session(project_root, &args)
}

async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sighup = signal(SignalKind::hangup())?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => res,
            _ = sigterm.recv() => Ok(()),
            _ = sighup.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await
    }
}
