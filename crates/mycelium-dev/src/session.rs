//! One development host per game checkout. The game-pinned dev shell owns
//! the host. Later CLI invocations can reach it even while Cargo is busy.
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::host_launch::LaunchError;
use crate::{DevHost, start_dev_host};

const RECORD: &str = ".mycelium/session.json";
const SERVE: &str = "--serve-session";

#[derive(Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    key: String,
    root: PathBuf,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Action {
    Host,
    Native,
    Web,
    Status,
    Stop,
}

#[derive(Serialize, Deserialize)]
struct Request {
    key: String,
    root: PathBuf,
    action: Action,
    port: Option<u16>,
    thread: Option<String>,
    open: bool,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    summary: String,
    open_url: Option<String>,
}

fn parse(args: &[String]) -> Result<(Action, Option<u16>, bool), String> {
    let mut it = args.iter().map(String::as_str).peekable();
    let mut action = match it.peek() {
        Some(&"stop") => {
            it.next();
            Action::Stop
        }
        Some(&"status") => {
            it.next();
            Action::Status
        }
        Some(&"dev") => {
            it.next();
            Action::Native
        }
        _ => Action::Native,
    };
    let mut port = None;
    let mut open = true;
    while let Some(flag) = it.next() {
        match flag {
            "--port" => {
                port = Some(
                    it.next()
                        .and_then(|n| n.parse().ok())
                        .ok_or("Expected a port number after --port")?,
                )
            }
            "--web" if action == Action::Native => action = Action::Web,
            "--headless" | "--host-only" if action == Action::Native => action = Action::Host,
            "--no-open" => open = false,
            _ => return Err(format!("Unexpected session option: {flag}")),
        }
    }
    Ok((action, port, open))
}

/// Resolve the invoking checkout even when two games share a Cargo target directory.
pub fn find_project_root() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?;
    cwd.ancestors()
        .find(|dir| dir.join("engine.ron").is_file())
        .map(std::path::Path::to_owned)
        .ok_or_else(|| "No engine.ron found. Run myce inside a Mycelium game.".to_owned())
}

/// Entry point for the project's own dev shell, including bare `cargo run -p dev`.
pub fn run_dev_session(manifest_root: PathBuf, args: &[String]) -> Result<(), String> {
    // A cached dev binary can embed another checkout's CARGO_MANIFEST_DIR.
    // myce enters the requested game directory before invoking Cargo.
    let root = find_project_root().unwrap_or(manifest_root);
    run(&root, args, false)
}

/// Use the game's Cargo dependencies on first launch. Reuse and stop do not
/// rebuild the project, so they still work with a broken checkout.
pub fn run_cli_session(root: &Path, args: &[String]) -> Result<(), String> {
    run(root, args, true)
}

fn run(root: &Path, args: &[String], cli: bool) -> Result<(), String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if args.first().is_some_and(|s| s == SERVE) {
        let (_, port, _) = parse(&args[1..])?;
        return tokio::runtime::Runtime::new()
            .map_err(|e| e.to_string())?
            .block_on(serve(root, port));
    }
    let (action, port, open) = parse(args)?;
    let (mut socket, key) = if let Some(endpoint) = connect(&root)? {
        endpoint
    } else {
        if matches!(action, Action::Status | Action::Stop) {
            println!("Mycelium is stopped for {}", root.display());
            return Ok(());
        }
        if cli && root.join("shells/dev/Cargo.toml").is_file() {
            let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
                .current_dir(&root)
                .args(["run", "--quiet", "-p", "dev", "--"])
                .args(args)
                .status()
                .map_err(|e| format!("Starting the game's dev shell: {e}"))?;
            return if status.success() {
                Ok(())
            } else {
                Err(format!("Game dev shell exited with {status}"))
            };
        }
        launch(&root, port)?
    };
    let short = matches!(action, Action::Status);
    let request = Request {
        key,
        root,
        action,
        port,
        open,
        thread: std::env::var("T3CODE_THREAD_ID").ok(),
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(if short { 60 } else { 1800 })))
        .map_err(|e| e.to_string())?;
    serde_json::to_writer(&socket, &request).map_err(|e| e.to_string())?;
    socket.write_all(b"\n").map_err(|e| e.to_string())?;
    let mut response = String::new();
    BufReader::new(socket)
        .read_line(&mut response)
        .map_err(|e| format!("Reading session result: {e}"))?;
    let reply = serde_json::from_str::<Result<Reply, String>>(&response)
        .map_err(|e| format!("Invalid dev host response: {e}"))??;
    println!("{}", reply.summary);
    if open && let Some(url) = reply.open_url {
        open_browser(&url)?;
    }
    Ok(())
}

fn connect(root: &Path) -> Result<Option<(TcpStream, String)>, String> {
    let bytes = match fs::read(root.join(RECORD)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Reading session: {e}")),
    };
    let record: Endpoint =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid session record: {e}"))?;
    if record.root != root {
        return Ok(None);
    }
    match TcpStream::connect((Ipv4Addr::LOCALHOST, record.port)) {
        Ok(stream) => Ok(Some((stream, record.key))),
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(None),
        Err(e) => Err(format!("Connecting to Mycelium: {e}")),
    }
}

fn launch(root: &Path, port: Option<u16>) -> Result<(TcpStream, String), String> {
    let dir = root.join(".mycelium");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(dir.join("start.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    if let Some(existing) = connect(root)? {
        return Ok(existing);
    }
    let log = File::create(dir.join("session.log")).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    cmd.current_dir(root)
        .arg(SERVE)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    if let Some(port) = port {
        cmd.arg("--port").arg(port.to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Launching dev host: {e}"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            let log = fs::read_to_string(dir.join("session.log")).unwrap_or_default();
            return Err(format!(
                "Dev host exited ({status}): {}",
                log.lines().last().unwrap_or("See .mycelium/session.log")
            ));
        }
        if let Some(connection) = connect(root)? {
            return Ok(connection);
        }
        if start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Timed out starting Mycelium. See .mycelium/session.log".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn open_browser(url: &str) -> Result<(), String> {
    if !url.starts_with("http://127.0.0.1:") {
        return Err("Unexpected browser launch URL".into());
    }
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let mut cmd = Command::new("xdg-open");
    let result = cmd
        .arg(url)
        .status()
        .map_err(|e| format!("Opening {url}: {e}"))?;
    if result.success() {
        Ok(())
    } else {
        Err(format!("Browser exited with {result}. Open {url}"))
    }
}

async fn serve(root: PathBuf, port: Option<u16>) -> Result<(), String> {
    let owner = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(root.join(".mycelium/host.lock"))
        .map_err(|e| e.to_string())?;
    owner
        .try_lock()
        .map_err(|e| format!("Cannot claim the game session: {e}"))?;
    let running = start_dev_host(&root, port).await?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| e.to_string())?;
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|e| e.to_string())?;
    let key = format!("{:032x}", u128::from_le_bytes(nonce));
    let endpoint = Endpoint {
        port: listener.local_addr().map_err(|e| e.to_string())?.port(),
        key,
        root: root.clone(),
    };
    let temporary = root
        .join(".mycelium")
        .join(format!("session-{}.tmp", std::process::id()));
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&temporary).map_err(|e| e.to_string())?;
    serde_json::to_writer(file, &endpoint).map_err(|e| e.to_string())?;
    fs::rename(temporary, root.join(RECORD)).map_err(|e| e.to_string())?;
    let launch = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let (stop, mut stopped) = tokio::sync::mpsc::channel(1);
    let signal = crate::wait_for_shutdown_signal();
    tokio::pin!(signal);
    let mut requests = tokio::task::JoinSet::new();
    requests.spawn(retry_builds(
        running.host.clone(),
        running.mcp_addr,
        launch.clone(),
        running.host.inner.edits.subscribe(),
    ));
    let shutdown = loop {
        tokio::select! {
            _ = &mut signal => break None,
            socket = stopped.recv() => break socket,
            Some(_) = requests.join_next() => {},
            incoming = listener.accept() => {
                let (socket, _) = incoming.map_err(|e| e.to_string())?;
                requests.spawn(handle_request(
                    socket, running.host.clone(), running.mcp_addr,
                    endpoint.key.clone(), stop.clone(), launch.clone(),
                ));
            }
        }
    };
    requests.shutdown().await;
    running.stop_all().await;
    drop(running);
    fs::remove_file(root.join(RECORD)).map_err(|e| e.to_string())?;
    drop(listener);
    drop(owner);
    if let Some(socket) = shutdown {
        respond(
            socket,
            Ok(Reply {
                summary: "Mycelium stopped".into(),
                open_url: None,
            }),
        )
        .await;
    }
    Ok(())
}

async fn handle_request(
    mut socket: tokio::net::TcpStream,
    host: DevHost,
    addr: SocketAddr,
    key: String,
    stop: tokio::sync::mpsc::Sender<tokio::net::TcpStream>,
    launch: PendingLaunches,
) {
    use tokio::io::AsyncReadExt as _;
    let mut line = String::new();
    let mut input = tokio::io::BufReader::new(&mut socket).take(8192);
    let read = tokio::time::timeout(Duration::from_secs(5), input.read_line(&mut line)).await;
    if !matches!(read, Ok(Ok(_))) {
        return;
    }
    let Ok(request) = serde_json::from_str::<Request>(&line) else {
        return;
    };
    if request.key != key || request.root != host.project_root() {
        return;
    }
    if request.action == Action::Stop {
        let _ = stop.send(socket).await;
        return;
    }
    let result = if matches!(request.action, Action::Native | Action::Web) {
        let mut pending = launch.lock().await;
        pending.retain(|old| old.action != request.action);
        try_launch(&host, addr, request, &mut pending).await
    } else {
        let mut result = host
            .session_request(addr, &request)
            .await
            .map_err(LaunchError::message);
        if let Ok(reply) = &mut result {
            match launch.try_lock() {
                Err(_) => reply.summary.push_str("\nStarting game…"),
                Ok(pending) if !pending.is_empty() => reply
                    .summary
                    .push_str("\nLaunch pending. Retrying after edits."),
                _ => {}
            }
        }
        result
    };
    respond(socket, result).await;
}

// Only a build failure retains launch intent. A clean close, process crash,
// or rejected thread switch must never be restarted by an unrelated edit.
type PendingLaunches = Arc<tokio::sync::Mutex<Vec<Request>>>;

async fn try_launch(
    host: &DevHost,
    addr: SocketAddr,
    request: Request,
    pending: &mut Vec<Request>,
) -> Result<Reply, String> {
    match host.session_request(addr, &request).await {
        Err(LaunchError::Build(message)) => {
            pending.push(request);
            Err(format!(
                "{message}\nWatching for edits. Launch will retry automatically."
            ))
        }
        result => result.map_err(LaunchError::message),
    }
}

async fn retry_builds(
    host: DevHost,
    addr: SocketAddr,
    launch: PendingLaunches,
    mut edits: tokio::sync::watch::Receiver<()>,
) {
    while edits.changed().await.is_ok() {
        let mut pending = launch.lock().await;
        for request in std::mem::take(&mut *pending) {
            let open = request.open;
            match try_launch(&host, addr, request, &mut pending).await {
                Ok(reply) => {
                    if open
                        && let Some(url) = reply.open_url
                        && let Err(error) = open_browser(&url)
                    {
                        eprintln!("{error}");
                    }
                }
                Err(error) => eprintln!("{error}"),
            }
        }
    }
}

async fn respond(mut socket: tokio::net::TcpStream, result: Result<Reply, String>) {
    if let Ok(mut data) = serde_json::to_vec(&result) {
        data.push(b'\n');
        let _ = socket.write_all(&data).await;
    }
}

mod roles;
