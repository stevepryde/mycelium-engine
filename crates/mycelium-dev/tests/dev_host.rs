//! End-to-end: a real dev host, real MCP over HTTP, and the `fake_game` example from
//! mycelium-editor built and run as a shell.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{ENGINE_VERSION, GameMessage, Hello, HostMessage, PROTOCOL_VERSION};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

type Client = RunningService<RoleClient, ()>;

/// A game project whose only role runs `crates/mycelium-editor/examples/fake_game.rs`.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let editor = crates.join("mycelium-editor");
    let write = |path: &str, text: String| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"shells/fake\"]\nresolver = \"3\"\n".into(),
    );
    write(
        "shells/fake/Cargo.toml",
        format!(
            "[package]\nname = \"fake-shell\"\nedition = \"2024\"\n\n\
             [features]\neditor = []\n\n\
             [dependencies]\nmycelium-editor = {{ path = {:?} }}\n\n\
             [[bin]]\nname = \"fake\"\npath = {:?}\n",
            editor,
            editor.join("examples/fake_game.rs"),
        ),
    );
    // Share pinned versions and a build directory across test runs.
    std::fs::copy(crates.join("../Cargo.lock"), root.join("Cargo.lock")).unwrap();
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("dev-host-fixture");
    write(
        ".cargo/config.toml",
        format!("[build]\ntarget-dir = {:?}\n", target),
    );
    write(
        "myce.ron",
        r#"(mcp_port: 0, roles: { "standalone": (package: "fake-shell") })"#.into(),
    );
    write("game/game.ron", "()".into());
    dir
}

async fn connect(host: &mycelium_dev::DevHost) -> Client {
    let url = format!("http://{}/mcp", host.mcp_addr);
    ().serve(StreamableHttpClientTransport::from_uri(url))
        .await
        .unwrap()
}

async fn call(client: &Client, tool: &str, args: Value) -> CallToolResult {
    let Value::Object(args) = args else { panic!() };
    client
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args))
        .await
        .unwrap()
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_error(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
}

async fn processes(client: &Client) -> Value {
    let result = call(client, "list_processes", json!({})).await;
    serde_json::from_str::<Value>(&text(&result)).unwrap()["processes"].clone()
}

/// Poll `check` every 50 ms for up to 15 s.
async fn eventually<F: Future<Output = bool>>(mut check: impl FnMut() -> F) -> bool {
    for _ in 0..300 {
        if check().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn agent_drives_a_game_process_through_mcp() {
    let project = fixture();
    let host = mycelium_dev::start(project.path()).await.unwrap();
    let a = connect(&host).await;
    let b = connect(&host).await;

    // Game-side tools are listed with no game running.
    let tools = a.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "screenshot"));
    let none = call(&a, "describe_game", json!({})).await;
    assert!(is_error(&none) && text(&none).contains("no game process is running"));

    let started = call(&a, "start_process", json!({ "role": "standalone" })).await;
    assert!(!is_error(&started), "{}", text(&started));
    let started: Value = serde_json::from_str(&text(&started)).unwrap();
    assert_eq!(started["connected"], true, "{started}");
    let id = started["id"].as_str().unwrap().to_string();
    let pid = started["pid"].as_u64().unwrap();

    // A second session sees the process the first one started.
    let seen_by_b = processes(&b).await;
    assert_eq!(seen_by_b[0]["id"], id.as_str());
    assert_eq!(seen_by_b[0]["state"], "running");

    // Forwarded tools reach the game and return its answers.
    let described = call(&a, "describe_game", json!({ "process": id })).await;
    assert_eq!(text(&described), "fake game: no components");
    let shot = call(&b, "screenshot", json!({})).await;
    let image = shot.content[0].as_image().expect("image content");
    assert_eq!(image.mime_type, "image/png");
    let unhandled = call(&a, "pause", json!({})).await;
    assert!(is_error(&unhandled) && text(&unhandled).contains("not implemented"));

    // A tool called right after an edit, with no wait, reaches the game behind the
    // notice of that edit, whatever the file watcher's timing.
    std::fs::write(project.path().join("game/edited.ron"), "()").unwrap();
    let seen = call(&b, "scene_info", json!({})).await;
    assert!(text(&seen).contains("game/edited.ron"), "{}", text(&seen));
    std::fs::write(project.path().join("game/edited.ron"), "(changed: true)").unwrap();
    let seen = call(&a, "scene_info", json!({})).await;
    assert_eq!(
        text(&seen).matches("game/edited.ron").count(),
        2,
        "the second edit too: {}",
        text(&seen)
    );

    // The guides are served by topic.
    let guide = call(&a, "read_guide", json!({ "topic": "workflow" })).await;
    assert!(
        !is_error(&guide) && text(&guide).starts_with('#'),
        "{}",
        text(&guide)
    );

    // A file written under game/ reaches the game as files_changed, which it logs back.
    std::fs::write(project.path().join("game/ball.ron"), "(speed: 3.0)").unwrap();
    let logged = eventually(|| async {
        let logs = text(&call(&a, "read_logs", json!({})).await);
        logs.contains("fake game started") && logs.contains("files_changed: game/ball.ron")
    })
    .await;
    assert!(logged, "{}", text(&call(&a, "read_logs", json!({})).await));

    // Killed from outside: the endpoint stays up and reports the process gone.
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let exited = eventually(|| async { processes(&a).await[0]["state"] == "exited" }).await;
    assert!(exited);
    assert_eq!(processes(&b).await[0]["state"], "exited");
    let gone = call(&a, "describe_game", json!({})).await;
    assert!(
        is_error(&gone) && text(&gone).contains("gone"),
        "{}",
        text(&gone)
    );
}

async fn hello_reply(host: &mycelium_dev::DevHost, hello: Hello) -> HostMessage {
    let url = format!("ws://{}", host.control_addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let text = serde_json::to_string(&GameMessage::Hello(hello)).unwrap();
    ws.send(Message::text(text)).await.unwrap();
    loop {
        if let Message::Text(reply) = ws.next().await.unwrap().unwrap() {
            return serde_json::from_str(&reply).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn version_mismatched_hello_is_refused() {
    let project = fixture();
    let host = mycelium_dev::start(project.path()).await.unwrap();
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.into(),
        process_id: Some("standalone-1".into()),
        role: "standalone".into(),
        pid: Some(std::process::id()),
        name: "impostor".into(),
    };

    let old_protocol = Hello {
        protocol_version: PROTOCOL_VERSION + 1,
        ..hello.clone()
    };
    let reply = hello_reply(&host, old_protocol).await;
    assert!(
        matches!(&reply, HostMessage::Refused { reason } if reason.contains("protocol")),
        "{reply:?}"
    );

    let other_engine = Hello {
        engine_version: "0.0.0-other".into(),
        ..hello
    };
    let reply = hello_reply(&host, other_engine).await;
    assert!(
        matches!(&reply, HostMessage::Refused { reason } if reason.contains("engine")),
        "{reply:?}"
    );
}
