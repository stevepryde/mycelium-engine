//! Dev host: MCP endpoint, process supervision, build and export.
//!
//! A game repository's dev shell calls [`main`] with the project root and its arguments. See
//! the crate README for the `myce.ron` format, the MCP tools and export.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;

mod config;
mod control;
mod export;
mod host;
mod mcp;
mod pages;
#[cfg(test)]
mod tests;
mod watch;
mod web_export;

pub use config::{PROJECT_FILE, ProjectConfig, RoleConfig};
pub use export::{EXPORT_DIR, Exported, Target, export};

/// A running dev host. Its servers and child processes live as long as the Tokio runtime
/// that started it.
pub struct DevHost {
    /// Address of the MCP endpoint; the URL is `http://{mcp_addr}/mcp`.
    pub mcp_addr: SocketAddr,
    /// Address of the control channel listener.
    pub control_addr: SocketAddr,
    /// Address of the web listener, which serves each browser role's page under
    /// `http://{web_addr}/<role>/`.
    pub web_addr: SocketAddr,
    _watcher: Option<notify::RecommendedWatcher>,
}

/// Start the dev host for the project at `project_root` on the current Tokio runtime.
pub async fn start(project_root: &Path) -> std::io::Result<DevHost> {
    Ok(serve(project_root).await?.0)
}

/// [`start`], also returning the state its servers share.
async fn serve(project_root: &Path) -> std::io::Result<(DevHost, Arc<host::Host>)> {
    let root = project_root.canonicalize()?;
    let config = ProjectConfig::load(&root)?;
    let loopback = Ipv4Addr::LOCALHOST;

    let control = TcpListener::bind((loopback, 0)).await?;
    let control_addr = control.local_addr()?;
    let mcp = TcpListener::bind((loopback, config.mcp_port))
        .await
        .map_err(|e| std::io::Error::new(e.kind(), format!("MCP port {}: {e}", config.mcp_port)))?;
    let mcp_addr = mcp.local_addr()?;
    // Apart from the MCP endpoint, which refuses requests from pages.
    let web = TcpListener::bind((loopback, 0)).await?;
    let web_addr = web.local_addr()?;

    let host = Arc::new(host::Host::new(
        root.clone(),
        config,
        format!("ws://{control_addr}"),
        format!("http://{web_addr}"),
    ));
    tokio::spawn(control::serve(control, host.clone()));
    let pages = pages::router(host.clone());
    tokio::spawn(async move {
        if let Err(e) = axum::serve(web, pages).await {
            eprintln!("mycelium-dev: web server stopped: {e}");
        }
    });

    let watcher = if root.join("game").is_dir() {
        Some(watch::watch(host.clone()).map_err(std::io::Error::other)?)
    } else {
        eprintln!("mycelium-dev: no game/ directory; not watching files");
        None
    };

    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = None;
    let handler = mcp::McpHandler { host: host.clone() };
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

    let dev_host = DevHost {
        mcp_addr,
        control_addr,
        web_addr,
        _watcher: watcher,
    };
    Ok((dev_host, host))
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

/// A dev shell's whole `main`: with no arguments, [`run`] the dev host; with `export <target>`,
/// export the project for that target, print what was written and exit.
pub fn main(
    project_root: impl AsRef<Path>,
    args: impl IntoIterator<Item = String>,
) -> std::process::ExitCode {
    let args: Vec<String> = args.into_iter().collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] => run(project_root).map_err(|e| e.to_string()),
        ["export", target] => export_command(project_root.as_ref(), target),
        _ => Err(format!("usage: dev [export <{}>]", Target::NAMES.join("|"))),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn export_command(project_root: &Path, target: &str) -> Result<(), String> {
    let target = Target::parse(target)?;
    let root = project_root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", project_root.display()))?;
    let config = ProjectConfig::load(&root).map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let exported = runtime.block_on(export(&root, &config, target))?;
    println!("{}", exported.dir.display());
    for (file, bytes) in &exported.files {
        println!("  {file}  {bytes} bytes");
    }
    Ok(())
}
