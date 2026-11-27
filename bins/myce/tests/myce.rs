//! `myce` driven as a user would, through its executable.

use std::io::{BufRead, BufReader};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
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

/// Issue #30: a server and two clients of a new repository under its dev host. Both clients
/// join, each gives its own screenshot, a call that names no process is refused naming them
/// all, a tool the server refuses reaches the agent in the engine's words, and one edit under
/// `game/` reloads all three.
///
/// Ignored by default, as `new_repository_runs_under_its_dev_host` (two game windows open).
#[test]
#[ignore]
fn server_and_two_clients_run_under_the_dev_host() {
    let engine = engine_root();
    let scratch = Scratch::new("multiplayer");
    let repo = scratch.0.join("paddle_game");
    // The template's game server listens on the port after the MCP port.
    let port = free_port_pair();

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

    let host = Command::new(MYCE)
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", e2e_target(&engine))
        .spawn()
        .unwrap();
    let mut host = KillOnDrop(host);
    let mut mcp = Mcp::connect(port, &mut host.0);

    for role in ["server", "client", "client"] {
        let started = mcp.tool("start_process", &format!(r#"{{"role":"{role}"}}"#));
        assert!(!started.contains("\"isError\":true"), "{started}");
    }
    let processes = ["client-1", "client-2", "server-1"];

    let unaddressed = mcp.tool("scene_info", "{}");
    assert!(unaddressed.contains("\"isError\":true"), "{unaddressed}");
    for id in processes {
        assert!(unaddressed.contains(id), "{unaddressed}");
    }

    let refused = mcp.tool("screenshot", r#"{"process":"server-1"}"#);
    assert!(
        refused.contains("\"isError\":true")
            && refused.contains("a server has none: call it on a client"),
        "{refused}"
    );

    for client in ["client-1", "client-2"] {
        let args = format!(r#"{{"process":"{client}"}}"#);
        let info = poll(&mut mcp, "scene_info", &args, |info| {
            info.contains("Joined")
        });
        assert!(info.contains("Joined"), "{client} did not join: {info}");
        let shot = poll(&mut mcp, "screenshot", &args, |shot| {
            shot.contains("\"type\":\"image\"")
        });
        assert!(
            shot.contains("\"data\":\"iVBORw0KGgo"),
            "{client}: {}",
            &shot[..shot.len().min(500)]
        );
    }

    let edited = "main.prefab.ron";
    for id in processes {
        let status = mcp.tool("reload_status", &format!(r#"{{"process":"{id}"}}"#));
        assert!(!status.contains(edited), "{id} before the edit: {status}");
    }
    let prefab = repo.join("game").join(edited);
    let text = std::fs::read_to_string(&prefab).unwrap();
    std::fs::write(
        &prefab,
        text.replace("The first scene.", "The first scene, edited."),
    )
    .unwrap();
    for id in processes {
        let args = format!(r#"{{"process":"{id}"}}"#);
        let status = poll(&mut mcp, "reload_status", &args, |status| {
            status.contains(edited)
        });
        assert!(status.contains(edited), "{id} did not reload: {status}");
    }
}

/// Issue #31: `myce export server` writes the server executable and the bundle, and the
/// executable, moved away from the deleted project and run with a bare environment, listens
/// and stays up. Its package's dependency tree holds neither wgpu nor winit, so it cannot
/// need a GPU or a window.
///
/// Ignored by default, as `exported_build_runs_alone_and_opens_no_control_channel`.
#[test]
#[ignore]
fn exported_server_runs_alone_and_needs_no_gpu() {
    let engine = engine_root();
    let scratch = Scratch::new("export-server");
    let repo = scratch.0.join("paddle_game");
    let target = e2e_target(&engine);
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
        .args(["export", "server"])
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let exported = repo.join("export/server");
    let mut files: Vec<_> = std::fs::read_dir(&exported)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    let exe_name = format!("paddle_game-server{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(files, ["game.bundle", exe_name.as_str()]);

    let tree = Command::new("cargo")
        .args([
            "tree", "-p", "server", "--edges", "normal", "--prefix", "none",
        ])
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(
        tree.status.success(),
        "{}",
        String::from_utf8_lossy(&tree.stderr)
    );
    let tree = String::from_utf8(tree.stdout).unwrap();
    let gpu: Vec<_> = tree
        .lines()
        .filter(|line| line.starts_with("wgpu ") || line.starts_with("winit "))
        .collect();
    assert!(gpu.is_empty(), "the server depends on {gpu:?}");

    let shipped = scratch.0.join("elsewhere");
    std::fs::create_dir(&shipped).unwrap();
    for file in &files {
        std::fs::copy(exported.join(file), shipped.join(file)).unwrap();
    }
    std::fs::remove_dir_all(&repo).unwrap();

    let server = Command::new(shipped.join(&exe_name))
        .args(["--port", "0"])
        .current_dir(&shipped)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = KillOnDrop(server);
    let stdout = server.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let ready = rx.recv_timeout(Duration::from_secs(30)).unwrap_or_default();
    assert!(ready.contains("server listening on port"), "{ready:?}");
    std::thread::sleep(Duration::from_secs(1));
    let running = server.0.try_wait().unwrap();
    assert!(running.is_none(), "the exported server exited: {running:?}");
}

/// Issue #51: `myce export macos-app` packages a `.app` bundle with `game.bundle` in
/// `Contents/Resources/` and no symlink in `Contents/MacOS/`. Ad-hoc `codesign --force --deep`
/// and `codesign --verify --deep --strict` succeed, and after deleting the project the signed
/// `.app` launches from `/` with no source directory available.
///
/// Ignored by default, as `exported_build_runs_alone_and_opens_no_control_channel`.
#[cfg(target_os = "macos")]
#[test]
#[ignore]
fn exported_macos_app_signs_strictly_and_runs_alone() {
    let engine = engine_root();
    let scratch = Scratch::new("export-macos-app");
    let repo = scratch.0.join("lantern_post");
    let target = e2e_target(&engine);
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
        .args(["export", "macos-app"])
        .current_dir(&repo)
        .env("CARGO_TARGET_DIR", &target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let app = repo.join("export/macos-app/lantern_post.app");
    assert!(app.join("Contents/Info.plist").is_file());
    assert!(app.join("Contents/MacOS/lantern_post").is_file());
    assert!(app.join("Contents/Resources/game.bundle").is_file());
    assert!(
        std::fs::symlink_metadata(app.join("Contents/MacOS/game.bundle")).is_err(),
        "no symlink or game.bundle beside the executable"
    );

    let shipped_app = scratch.0.join("lantern_post.app");
    let cp = Command::new("cp")
        .args(["-R"])
        .arg(&app)
        .arg(&shipped_app)
        .output()
        .unwrap();
    assert!(
        cp.status.success(),
        "{}",
        String::from_utf8_lossy(&cp.stderr)
    );
    std::fs::remove_dir_all(&repo).unwrap();

    let sign = Command::new("codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&shipped_app)
        .output()
        .unwrap();
    assert!(
        sign.status.success(),
        "{}",
        String::from_utf8_lossy(&sign.stderr)
    );
    let verify = Command::new("codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&shipped_app)
        .output()
        .unwrap();
    assert!(
        verify.status.success(),
        "{}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let game = Command::new(shipped_app.join("Contents/MacOS/lantern_post"))
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .spawn()
        .unwrap();
    let mut game = KillOnDrop(game);
    std::thread::sleep(Duration::from_secs(3));
    let running = game.0.try_wait().unwrap();
    assert!(
        running.is_none(),
        "the signed macOS app exited: {running:?}"
    );
}

/// Call `tool` until `done` holds of its answer, for up to 30 seconds; the last answer.
fn poll(mcp: &mut Mcp, tool: &str, args: &str, done: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let answer = mcp.tool(tool, args);
        if done(&answer) || Instant::now() > deadline {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn engine_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The build directory the whole-loop tests share.
fn e2e_target(engine: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| engine.join("target"))
        .join("myce-e2e")
}

/// A free port whose game port, 1000 above it, is free too, for TCP and UDP.
fn free_port_pair() -> u16 {
    loop {
        let port = free_port();
        if port <= u16::MAX - 1000
            && TcpListener::bind(("127.0.0.1", port + 1000)).is_ok()
            && UdpSocket::bind(("127.0.0.1", port + 1000)).is_ok()
        {
            return port;
        }
    }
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
