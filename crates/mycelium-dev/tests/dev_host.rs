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
        engine_version: format!("{}+000000000000", env!("CARGO_PKG_VERSION")),
        ..hello
    };
    let reply = hello_reply(&host, other_engine).await;
    assert!(
        matches!(&reply, HostMessage::Refused { reason } if reason.contains("engine")),
        "{reply:?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn named_processes_get_isolated_durable_data_dirs_and_reject_invalid_or_duplicate_names() {
    let project = fixture();
    let canonical_root = project.path().canonicalize().unwrap();
    let host = mycelium_dev::start(project.path()).await.unwrap();
    let client = connect(&host).await;

    // Invalid names are rejected before building or spawning.
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "../escape",
        "a/b",
        "a\\b",
        ".hidden",
        "has space",
        too_long.as_str(),
    ] {
        let res = call(
            &client,
            "start_process",
            json!({ "role": "standalone", "name": bad }),
        )
        .await;
        assert!(is_error(&res), "expected error for `{bad}`: {}", text(&res));
    }

    // Start two named processes and one auto-named process.
    let a = call(
        &client,
        "start_process",
        json!({ "role": "standalone", "name": "window-a" }),
    )
    .await;
    assert!(!is_error(&a), "{}", text(&a));
    let a: Value = serde_json::from_str(&text(&a)).unwrap();
    assert_eq!(a["id"], "window-a", "{a}");
    assert_eq!(a["connected"], true, "{a}");

    let b = call(
        &client,
        "start_process",
        json!({ "role": "standalone", "name": "window-b" }),
    )
    .await;
    assert!(!is_error(&b), "{}", text(&b));
    let b: Value = serde_json::from_str(&text(&b)).unwrap();
    assert_eq!(b["id"], "window-b", "{b}");
    assert_eq!(b["connected"], true, "{b}");

    let auto = call(&client, "start_process", json!({ "role": "standalone" })).await;
    assert!(!is_error(&auto), "{}", text(&auto));
    let auto: Value = serde_json::from_str(&text(&auto)).unwrap();
    assert_eq!(auto["id"], "standalone-1", "{auto}");
    assert_eq!(auto["connected"], true, "{auto}");

    // Starting a duplicate of a currently-running process is rejected cleanly.
    let dup = call(
        &client,
        "start_process",
        json!({ "role": "standalone", "name": "window-a" }),
    )
    .await;
    assert!(
        is_error(&dup) && text(&dup).contains("already running"),
        "{}",
        text(&dup)
    );

    let dir_a = PathBuf::from(a["data_dir"].as_str().unwrap());
    let dir_b = PathBuf::from(b["data_dir"].as_str().unwrap());
    let dir_auto = PathBuf::from(auto["data_dir"].as_str().unwrap());
    assert_eq!(dir_a, canonical_root.join(".mycelium/data/window-a"));
    assert_eq!(dir_b, canonical_root.join(".mycelium/data/window-b"));
    assert_eq!(dir_auto, canonical_root.join(".mycelium/data/standalone-1"));
    assert!(dir_a.is_dir() && dir_b.is_dir() && dir_auto.is_dir());
    assert_ne!(dir_a, dir_b);
    assert_ne!(dir_a, dir_auto);

    // list_processes reports data_dir for every native process.
    let listed = processes(&client).await;
    let find = |id: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(find("window-a")["data_dir"], a["data_dir"]);
    assert_eq!(find("window-b")["data_dir"], b["data_dir"]);
    assert_eq!(find("standalone-1")["data_dir"], auto["data_dir"]);

    // Each child process actually received MYCELIUM_DATA_DIR matching its data_dir.
    for (id, dir) in [
        ("window-a", &dir_a),
        ("window-b", &dir_b),
        ("standalone-1", &dir_auto),
    ] {
        let expected = format!("data_dir: {}", dir.display());
        let logged = eventually(|| async {
            text(&call(&client, "read_logs", json!({ "process": id })).await).contains(&expected)
        })
        .await;
        assert!(
            logged,
            "missing `{expected}` in logs of `{id}`:\n{}",
            text(&call(&client, "read_logs", json!({ "process": id })).await)
        );
    }

    // Write distinct save files into window-a and window-b.
    let save_a = dir_a.join("campaign.ron");
    let save_b = dir_b.join("campaign.ron");
    std::fs::write(&save_a, "(job: \"courier\")").unwrap();
    std::fs::write(&save_b, "(job: \"mechanic\")").unwrap();

    // Restart window-a: new pid, same data_dir, save file survives untouched.
    let old_pid_a = a["pid"].as_u64().unwrap();
    let restarted_a = call(&client, "restart_process", json!({ "process": "window-a" })).await;
    assert!(!is_error(&restarted_a), "{}", text(&restarted_a));
    let restarted_a: Value = serde_json::from_str(&text(&restarted_a)).unwrap();
    assert_eq!(restarted_a["id"], "window-a", "{restarted_a}");
    assert_eq!(restarted_a["connected"], true, "{restarted_a}");
    assert_eq!(restarted_a["data_dir"], a["data_dir"], "{restarted_a}");
    assert_ne!(restarted_a["pid"].as_u64().unwrap(), old_pid_a);
    assert_eq!(
        std::fs::read_to_string(&save_a).unwrap(),
        "(job: \"courier\")"
    );

    // Stop window-b, then start a fresh run with the same name: save file survives and
    // stays completely isolated from window-a.
    let old_pid_b = b["pid"].as_u64().unwrap();
    let stopped_b = call(&client, "stop_process", json!({ "process": "window-b" })).await;
    assert!(!is_error(&stopped_b), "{}", text(&stopped_b));
    let stopped_b: Value = serde_json::from_str(&text(&stopped_b)).unwrap();
    assert_eq!(stopped_b["state"], "exited", "{stopped_b}");
    assert_eq!(
        std::fs::read_to_string(&save_b).unwrap(),
        "(job: \"mechanic\")"
    );

    let resumed_b = call(
        &client,
        "start_process",
        json!({ "role": "standalone", "name": "window-b" }),
    )
    .await;
    assert!(!is_error(&resumed_b), "{}", text(&resumed_b));
    let resumed_b: Value = serde_json::from_str(&text(&resumed_b)).unwrap();
    assert_eq!(resumed_b["id"], "window-b", "{resumed_b}");
    assert_eq!(resumed_b["connected"], true, "{resumed_b}");
    assert_eq!(resumed_b["data_dir"], b["data_dir"], "{resumed_b}");
    assert_ne!(resumed_b["pid"].as_u64().unwrap(), old_pid_b);

    let expected_b = format!("data_dir: {}", dir_b.display());
    let seen_twice = eventually(|| async {
        text(&call(&client, "read_logs", json!({ "process": "window-b" })).await)
            .matches(&expected_b)
            .count()
            >= 2
    })
    .await;
    assert!(
        seen_twice,
        "expected `{expected_b}` in fresh run logs:\n{}",
        text(&call(&client, "read_logs", json!({ "process": "window-b" })).await)
    );
    assert_eq!(
        std::fs::read_to_string(&save_a).unwrap(),
        "(job: \"courier\")"
    );
    assert_eq!(
        std::fs::read_to_string(&save_b).unwrap(),
        "(job: \"mechanic\")"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_guide_lists_and_returns_audio_guide() {
    let project = fixture();
    let host = mycelium_dev::start(project.path()).await.unwrap();
    let client = connect(&host).await;

    let tools = client.list_all_tools().await.unwrap();
    let read_guide = tools
        .iter()
        .find(|tool| tool.name == "read_guide")
        .expect("read_guide tool listed");
    let topics = read_guide.input_schema["properties"]["topic"]["enum"]
        .as_array()
        .expect("topic enum");
    assert!(
        topics.iter().any(|t| t == "audio"),
        "expected `audio` in read_guide topics: {topics:?}"
    );

    let overview = call(&client, "read_guide", json!({ "topic": "overview" })).await;
    assert!(!is_error(&overview), "{}", text(&overview));
    assert!(
        text(&overview).contains("| `audio` |"),
        "overview should index the audio guide"
    );

    let audio = call(&client, "read_guide", json!({ "topic": "audio" })).await;
    assert!(!is_error(&audio), "{}", text(&audio));
    let body = text(&audio);
    assert!(body.starts_with("# Audio"), "{body}");
    assert!(body.contains("audio_listener"), "{body}");
    assert!(body.contains("audio_source3d"), "{body}");
    assert!(body.contains("play_sound("), "{body}");
    assert!(body.contains("play_sound_at("), "{body}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn stop_sends_graceful_shutdown_and_dropping_dev_host_kills_children() {
    let project = fixture();
    let host = mycelium_dev::start(project.path()).await.unwrap();
    let client = connect(&host).await;

    // 1. stop_process sends HostMessage::Shutdown so the process exits cleanly.
    let started = call(&client, "start_process", json!({ "role": "standalone" })).await;
    assert!(!is_error(&started), "{}", text(&started));
    let started: Value = serde_json::from_str(&text(&started)).unwrap();
    let id1 = started["id"].as_str().unwrap().to_string();

    let stopped = call(&client, "stop_process", json!({ "process": id1 })).await;
    assert!(!is_error(&stopped), "{}", text(&stopped));
    let stopped: Value = serde_json::from_str(&text(&stopped)).unwrap();
    assert_eq!(stopped["state"], "exited", "{stopped}");
    let logs = text(&call(&client, "read_logs", json!({ "process": id1 })).await);
    assert!(
        logs.contains("fake game shutting down"),
        "expected graceful shutdown log:\n{logs}"
    );

    // 2. Start another child process, then drop DevHost without calling stop_process:
    //    Drop for DevHost must kill the child process.
    let started2 = call(&client, "start_process", json!({ "role": "standalone" })).await;
    assert!(!is_error(&started2), "{}", text(&started2));
    let started2: Value = serde_json::from_str(&text(&started2)).unwrap();
    let pid2 = started2["pid"].as_u64().unwrap();
    let alive = |pid: u64| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(pid2), "child {pid2} should be running");

    drop(client);
    drop(host);

    let gone = eventually(|| async { !alive(pid2) }).await;
    assert!(gone, "dropping DevHost must stop spawned child {pid2}");
}
