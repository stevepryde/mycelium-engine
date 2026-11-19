//! `myce` driven as a user would, through its executable.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

const MYCE: &str = env!("CARGO_BIN_EXE_myce");

/// A fresh directory under the system temp dir, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("myce-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn myce(args: &[&str], cwd: &Path) -> Output {
    Command::new(MYCE)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn new_refuses_a_non_empty_directory() {
    let scratch = Scratch::new("non-empty");
    let dir = scratch.0.join("game");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "mine").unwrap();

    let output = myce(&["new", dir.to_str().unwrap()], &scratch.0);

    assert!(!output.status.success());
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["notes.txt"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "mine"
    );
}

/// The whole loop: `myce new` against this engine checkout, then `myce` inside the new
/// repository starts its dev host, which builds and starts the empty game and returns a
/// screenshot over MCP.
///
/// Ignored by default: it builds the engine twice (dev host and game, into
/// `target/myce-e2e`; minutes from cold, about 20 seconds warm), opens a game
/// window on the desktop, and needs `curl`. Run it with
/// `cargo test -p myce -- --ignored`.
#[test]
#[ignore]
fn new_repository_runs_under_its_dev_host() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let scratch = Scratch::new("e2e");
    let repo = scratch.0.join("paddle_game");
    let port = free_port();

    let output = myce(
        &[
            "new",
            repo.to_str().unwrap(),
            "--engine",
            engine.to_str().unwrap(),
            "--port",
            &port.to_string(),
        ],
        &scratch.0,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(repo.join(".git").is_dir());

    // No subcommand, from a directory below the repository root.
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| engine.join("target"))
        .join("myce-e2e");
    let host = Command::new(MYCE)
        .current_dir(repo.join("game"))
        .env("CARGO_TARGET_DIR", target)
        .spawn()
        .unwrap();
    let mut host = KillOnDrop(host);

    let mut mcp = Mcp::connect(port, &mut host.0);
    let tools = mcp.call("tools/list", "{}");
    assert!(
        tools.contains("\"start_process\"") && tools.contains("\"screenshot\""),
        "{tools}"
    );

    let started = mcp.tool("start_process", r#"{"role":"standalone"}"#);
    assert!(!started.contains("\"isError\":true"), "{started}");

    // The first frame may not be drawn the moment the process connects.
    let deadline = Instant::now() + Duration::from_secs(30);
    let shot = loop {
        let shot = mcp.tool("screenshot", "{}");
        if shot.contains("\"type\":\"image\"") || Instant::now() > deadline {
            break shot;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    // A PNG file starts with these 8 bytes, which base64 encodes as `iVBORw0KGgo`.
    assert!(
        shot.contains("\"data\":\"iVBORw0KGgo"),
        "{}",
        &shot[..shot.len().min(500)]
    );

    let stopped = mcp.tool("stop_process", "{}");
    assert!(!stopped.contains("\"isError\":true"), "{stopped}");
}

/// `myce export native` with no dev host running, then the exported directory moved away from
/// the project, the project deleted, and the executable run with a bare environment. It keeps
/// running and never connects to a control channel it is pointed at, which an editor build of
/// the same shell does.
///
/// Ignored by default, as `new_repository_runs_under_its_dev_host` (a release build of the
/// engine, minutes from cold; two game windows open for a few seconds each).
#[test]
#[ignore]
fn exported_build_runs_alone_and_opens_no_control_channel() {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let scratch = Scratch::new("export");
    let repo = scratch.0.join("paddle_game");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| engine.join("target"))
        .join("myce-e2e");
    let output = myce(
        &[
            "new",
            repo.to_str().unwrap(),
            "--engine",
            engine.to_str().unwrap(),
        ],
        &scratch.0,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let output = Command::new(MYCE)
        .args(["export", "native"])
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let exported = repo.join("export/native");
    let mut files: Vec<_> = std::fs::read_dir(&exported)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    let exe_name = format!("paddle_game{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(files, ["game.bundle", exe_name.as_str()]);

    let control = TcpListener::bind("127.0.0.1:0").unwrap();
    control.set_nonblocking(true).unwrap();
    let control_url = format!("ws://{}", control.local_addr().unwrap());

    // The editor build of the same shell, as the dev host runs it, does connect.
    let built = Command::new("cargo")
        .args(["build", "-p", "client", "--features", "editor"])
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .unwrap();
    assert!(built.success());
    let editor = Command::new(target.join("debug/client"))
        .current_dir(&repo)
        .env("MYCELIUM_CONTROL_URL", &control_url)
        .env("MYCELIUM_PROCESS_ID", "standalone-1")
        .spawn()
        .unwrap();
    let editor = KillOnDrop(editor);
    assert!(
        accepted_within(&control, Duration::from_secs(30)),
        "the editor build never connected"
    );
    drop(editor);

    let shipped = scratch.0.join("elsewhere");
    std::fs::create_dir(&shipped).unwrap();
    for file in &files {
        std::fs::copy(exported.join(file), shipped.join(file)).unwrap();
    }
    std::fs::remove_dir_all(&repo).unwrap();

    let game = Command::new(shipped.join(&exe_name))
        .current_dir(&shipped)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("MYCELIUM_CONTROL_URL", &control_url)
        .env("MYCELIUM_PROCESS_ID", "standalone-1")
        .spawn()
        .unwrap();
    let mut game = KillOnDrop(game);
    let connected = accepted_within(&control, Duration::from_secs(5));
    let running = game.0.try_wait().unwrap();
    assert!(running.is_none(), "the exported game exited: {running:?}");
    assert!(
        !connected,
        "the exported game connected to the control channel"
    );
}

/// Whether anything connects to `listener` within `limit`.
fn accepted_within(listener: &TcpListener, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if listener.accept().is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // Ctrl-C, so the dev host stops the game processes it started.
        let _ = Command::new("kill")
            .args(["-INT", &self.0.id().to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.0.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A minimal MCP client over streamable HTTP, through `curl`.
struct Mcp {
    url: String,
    session: String,
    next_id: u32,
}

impl Mcp {
    /// Wait for the dev host to build and listen, then initialize a session.
    fn connect(port: u16, host: &mut Child) -> Mcp {
        let url = format!("http://127.0.0.1:{port}/mcp");
        let init = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"myce-test","version":"0"}}}"#;
        let deadline = Instant::now() + Duration::from_secs(900);
        loop {
            if let Some(status) = host.try_wait().unwrap() {
                panic!("dev host exited: {status}");
            }
            if let Some((headers, _)) = post(&url, None, init) {
                let session = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("mcp-session-id")
                            .then(|| value.trim().to_string())
                    })
                    .expect("no mcp-session-id header");
                let mcp = Mcp {
                    url,
                    session,
                    next_id: 1,
                };
                post(
                    &mcp.url,
                    Some(&mcp.session),
                    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                );
                return mcp;
            }
            assert!(
                Instant::now() < deadline,
                "dev host did not answer at {url}"
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn call(&mut self, method: &str, params: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        let body =
            format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#);
        let (_, response) =
            post(&self.url, Some(&self.session), &body).expect("MCP request failed");
        response
    }

    fn tool(&mut self, name: &str, arguments: &str) -> String {
        self.call(
            "tools/call",
            &format!(r#"{{"name":"{name}","arguments":{arguments}}}"#),
        )
    }
}

/// POST one JSON-RPC message; the response headers and body, or `None` if nothing listens.
fn post(url: &str, session: Option<&str>, body: &str) -> Option<(String, String)> {
    let mut curl = Command::new("curl");
    curl.args([
        "-sS",
        "-N",
        "-D",
        "-",
        "--max-time",
        "900",
        "-X",
        "POST",
        url,
    ])
    .args(["-H", "Content-Type: application/json"])
    .args(["-H", "Accept: application/json, text/event-stream"])
    .args(["--data-binary", body]);
    if let Some(session) = session {
        curl.args(["-H", &format!("Mcp-Session-Id: {session}")]);
    }
    let output = curl.output().expect("curl");
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).unwrap();
    let (headers, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    Some((headers.to_string(), body.to_string()))
}
