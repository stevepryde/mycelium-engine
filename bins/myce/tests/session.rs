//! Exercise discovery and ownership across independent CLI processes.
use std::{
    fs,
    net::{SocketAddr, TcpStream},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

struct Game(tempfile::TempDir);

impl Game {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("engine.ron"), "(mcp_port: 0)").unwrap();
        let nested = dir.path().join("crates/game-logic");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("Cargo.toml"), "").unwrap();
        Self(dir)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_myce"));
        cmd.current_dir(self.0.path().join("crates/game-logic"))
            .env_remove("T3CODE_THREAD_ID")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = self.command().arg("stop").output();
    }
}

fn address(result: Output) -> SocketAddr {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let text = String::from_utf8(result.stdout).unwrap();
    let (_, url) = text.split_once("http://").unwrap();
    let addr = url
        .split_once('/')
        .unwrap()
        .0
        .parse::<SocketAddr>()
        .unwrap();
    TcpStream::connect(addr).expect("advertised MCP listener must be reachable");
    addr
}

#[test]
fn concurrent_launches_share_one_host_and_stop_only_the_selected_checkout() {
    let game = Game::new();
    let other = Game::new();
    let launch = || game.command().args(["dev", "--host-only"]).spawn().unwrap();
    let first = launch();
    let second = launch();
    let addr = address(first.wait_with_output().unwrap());
    assert_eq!(address(second.wait_with_output().unwrap()), addr);
    let record = game.0.path().join(".mycelium/session.json");
    let stale = fs::read(&record).unwrap();
    let other_addr = address(
        other
            .command()
            .args(["dev", "--host-only"])
            .output()
            .unwrap(),
    );
    assert_ne!(addr, other_addr);
    assert_eq!(
        address(game.command().arg("status").output().unwrap()),
        addr
    );
    assert!(game.command().arg("stop").status().unwrap().success());
    let deadline = Instant::now() + Duration::from_secs(2);
    while TcpStream::connect(addr).is_ok() {
        assert!(Instant::now() < deadline, "old host still listening");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        address(other.command().arg("status").output().unwrap()),
        other_addr
    );
    // A killed supervisor can leave an otherwise valid discovery record.
    fs::write(record, stale).unwrap();
    address(launch().wait_with_output().unwrap());
}

#[test]
fn repairing_a_failed_first_build_opens_the_requested_game_without_a_second_command() {
    let game = Game::new();
    let root = game.0.path();
    fs::create_dir_all(root.join("shells/client/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"
[workspace]
[package]
name = "client"
version = "0.1.0"
edition = "2024"
[[bin]]
name = "client"
path = "shells/client/src/main.rs"
[features]
dev-hot = []
[profile.dev-hot]
inherits = "dev"
"#,
    )
    .unwrap();
    let source = root.join("shells/client/src/main.rs");
    fs::write(&source, "fn main() { missing(); }").unwrap();
    let failed = game.command().arg("dev").output().unwrap();
    assert!(!failed.status.success());
    address(game.command().arg("status").output().unwrap());
    fs::write(
        source,
        r#"fn main() { std::fs::write("opened", "ready").unwrap(); }"#,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !root.join("opened").exists() {
        assert!(
            Instant::now() < deadline,
            "the repaired executable was never launched"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}
