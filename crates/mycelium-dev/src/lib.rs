//! Dev host: MCP endpoint, process supervision, build and export.
//!
//! A game repository's dev shell calls [`run`] with the project root. See the crate README for
//! the `myce.ron` format and the MCP tools.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;

mod config;
mod control;
mod host;
mod mcp;
mod watch;
pub mod web_export;

pub use config::{PROJECT_FILE, ProjectConfig, RoleConfig};

/// A running dev host. Its servers and child processes live as long as the Tokio runtime
/// that started it.
pub struct DevHost {
    /// Address of the MCP endpoint; the URL is `http://{mcp_addr}/mcp`.
    pub mcp_addr: SocketAddr,
    /// Address of the control channel listener.
    pub control_addr: SocketAddr,
    _watcher: Option<notify::RecommendedWatcher>,
}

/// Start the dev host for the project at `project_root` on the current Tokio runtime.
pub async fn start(project_root: &Path) -> std::io::Result<DevHost> {
    let root = project_root.canonicalize()?;
    let config = ProjectConfig::load(&root)?;
    let loopback = Ipv4Addr::LOCALHOST;

    let control = TcpListener::bind((loopback, 0)).await?;
    let control_addr = control.local_addr()?;
    let mcp = TcpListener::bind((loopback, config.mcp_port))
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("MCP port {}: {e}", config.mcp_port)))?;
    let mcp_addr = mcp.local_addr()?;

    let host = Arc::new(host::Host::new(
        root.clone(),
        config,
        format!("ws://{control_addr}"),
    ));
    tokio::spawn(control::serve(control, host.clone()));

    let watcher = if root.join("game").is_dir() {
        Some(watch::watch(host.clone()).map_err(std::io::Error::other)?)
    } else {
        eprintln!("mycelium-dev: no game/ directory; not watching files");
        None
    };

    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = None;
    let handler = mcp::McpHandler { host };
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(sessions),
        // Default allowed hosts are loopback only; reject any request carrying a browser
        // Origin so web pages cannot drive the host.
        StreamableHttpServerConfig::default().enforce_origin_validation(),
    );
    let router = axum::Router::new().nest_service("/mcp", service);
    tokio::spawn(async move {
        if let Err(e) = axum::serve(mcp, router).await {
            eprintln!("mycelium-dev: MCP server stopped: {e}");
        }
    });

    Ok(DevHost {
        mcp_addr,
        control_addr,
        _watcher: watcher,
    })
}

/// Run the dev host for the project at `project_root` until Ctrl-C. Game processes it
/// started are killed on exit.
pub fn run(project_root: impl AsRef<Path>) -> std::io::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let host = start(project_root.as_ref()).await?;
        eprintln!("mycelium-dev: MCP endpoint at http://{}/mcp", host.mcp_addr);
        tokio::signal::ctrl_c().await
    })
}
