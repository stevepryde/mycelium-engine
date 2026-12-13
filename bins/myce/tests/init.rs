//! Exercise setup through the installed command's entry point and real files.
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};

fn init(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_myce"))
        .current_dir(dir)
        .arg("init")
        .output()
        .unwrap()
}

fn refresh(dir: &Path) {
    let output = init(dir);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_late_starter_collision_leaves_the_repository_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let existing = root.join("shells/client/src/main.rs");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, "fn main() { println!(\"Existing app\"); }").unwrap();
    let before = fs::read(&existing).unwrap();
    assert!(!init(root).status.success());
    assert_eq!(fs::read(existing).unwrap(), before);
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn refresh_preserves_game_work_and_leaves_a_second_run_clean() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let guide = root.join("AGENTS.md");
    let notes = root.join("world.annotations.json");
    fs::write(
        &guide,
        "# House rules\nKeep dialogue in the localization table.\n",
    )
    .unwrap();
    fs::write(&notes, r#"[{"kind":"rule","text":"Keep the oak tree."}]"#).unwrap();
    let saved = fs::read(&notes).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("AGENTS.md", root.join("CLAUDE.md")).unwrap();
    refresh(root);
    let client = root.join("shells/client/src");
    fs::write(
        client.join("main.rs"),
        "fn main() { println!(\"Edited game\"); }",
    )
    .unwrap();
    let code = fs::read(client.join("main.rs")).unwrap();
    let mut edited = fs::read_to_string(&guide).unwrap();
    edited.push_str("\n# Sound\nKeep the player settings on restart.\n");
    fs::write(&guide, &edited).unwrap();
    refresh(&client);
    assert_eq!(fs::read_to_string(&guide).unwrap(), edited);
    assert_eq!(fs::read(&notes).unwrap(), saved);
    assert_eq!(fs::read(client.join("main.rs")).unwrap(), code);
    #[cfg(unix)]
    assert!(root.join("CLAUDE.md").is_symlink());
}

#[tokio::test]
async fn refreshed_mcp_config_reaches_the_games_actual_listener() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(root.join("engine.ron"), format!("(mcp_port: {port})")).unwrap();
    let path = root.join(".mcp.json");
    let old = serde_json::json!({"mcpServers":{
        "mycelium": {"type":"http", "url":"http://localhost:0/mcp"},
        "other": {"command":"local-tool", "args":["--stdio"]}
    }});
    fs::write(&path, old.to_string()).unwrap();
    refresh(root);
    let config: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(config["mcpServers"]["other"], old["mcpServers"]["other"]);
    let url = config["mcpServers"]["mycelium"]["url"].as_str().unwrap();
    let addr = url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/mcp")
        .unwrap();
    drop(listener);
    let running = mycelium_dev::start_dev_host(root, None).await.unwrap();
    let socket = TcpStream::connect(addr).unwrap();
    assert_eq!(socket.peer_addr().unwrap(), running.mcp_addr);
}
