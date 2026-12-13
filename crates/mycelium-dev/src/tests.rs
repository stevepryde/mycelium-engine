//! Unit and integration tests for `mycelium-dev`.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{
    DirectorFocusState, ENGINE_VERSION, EngineConfig, GameMessage, Hello, HostMessage, LineageInfo,
    PROTOCOL_VERSION, Severity, SpatialPin, ToolOutcome,
};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header;

use crate::bundle::{BUNDLE_FILENAME, BundleReader, pack_bundle};
use crate::compiler::{Compiler, SyncOutcome, find_dylib_artifact, parse_rustc_json_diagnostics};
use crate::control;
use crate::export::{MacosAppSpec, generate_third_party_notices, package_macos_app};
use crate::host::DevHost;

#[test]
fn bundle_packs_64_byte_aligned_and_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("world/regions")).unwrap();
    std::fs::create_dir_all(root.join("shaders")).unwrap();
    std::fs::create_dir_all(root.join("assets/textures")).unwrap();
    std::fs::create_dir_all(root.join("tapes")).unwrap();
    std::fs::create_dir_all(root.join(".hidden")).unwrap();

    std::fs::write(
        root.join("world/regions/start.region.ron"),
        "(slug: \"start\")",
    )
    .unwrap();
    std::fs::write(root.join("shaders/sky.wgsl"), "@fragment fn fs_main() {}").unwrap();
    std::fs::write(root.join("assets/crate.bin"), vec![0xAB_u8; 137]).unwrap();
    std::fs::write(root.join("assets/textures/albedo.png"), b"png-bytes").unwrap();
    std::fs::write(root.join("assets/sound.ogg"), b"ogg-bytes").unwrap();
    std::fs::write(root.join("tapes/repro.tape.ron"), "should-be-excluded").unwrap();
    std::fs::write(root.join(".hidden/secret.ron"), "should-be-excluded").unwrap();

    let out_full = root.join("out/game.bundle");
    let manifest = pack_bundle(root, &out_full, false).expect("pack full bundle");
    assert_eq!(manifest.entries.len(), 5);
    for entry in &manifest.entries {
        assert_eq!(entry.offset % 64, 0, "entry {} not 64B aligned", entry.path);
    }

    let bytes = std::fs::read(&out_full).unwrap();
    let reader = BundleReader::from_slice(&bytes).expect("read full bundle");
    reader.verify_hashes().expect("BLAKE3 hashes match");
    assert_eq!(
        reader.get("world/regions/start.region.ron").unwrap(),
        b"(slug: \"start\")"
    );
    assert_eq!(
        reader.get("shaders/sky.wgsl").unwrap(),
        b"@fragment fn fs_main() {}"
    );
    assert_eq!(reader.get("assets/crate.bin").unwrap(), &[0xAB_u8; 137]);
    assert!(reader.get("tapes/repro.tape.ron").is_none());
    assert!(reader.get(".hidden/secret.ron").is_none());

    // Server-only bundle excludes .png/.ktx2/.wav/.mp3/.ogg/.wgsl
    let out_server = root.join("out/server.bundle");
    let srv_manifest = pack_bundle(root, &out_server, true).expect("pack server bundle");
    let paths: Vec<&str> = srv_manifest
        .entries
        .iter()
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec!["assets/crate.bin", "world/regions/start.region.ron"]
    );
    for entry in &srv_manifest.entries {
        assert_eq!(entry.offset % 64, 0);
    }

    // Tampering payload fails BLAKE3 verification
    let mut tampered = bytes.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    let _ = BundleReader::from_slice(&tampered).unwrap();
    // Tamper inside first entry payload
    let first_off = manifest.entries[0].offset as usize;
    let mut bad_payload = bytes;
    bad_payload[first_off] ^= 0x55;
    let bad_reader = BundleReader::from_slice(&bad_payload).unwrap();
    assert!(bad_reader.verify_hashes().is_err());
}

#[test]
fn compiler_parses_rustc_json_and_tracks_content_changes() {
    let sample_json = r#"{"reason":"compiler-message","package_id":"game-logic","message":{"rendered":"error[E0425]...","children":[{"children":[],"code":null,"level":"help","message":"a local variable with a similar name exists: `health`","rendered":null,"spans":[]}],"code":{"code":"E0425","explanation":null},"level":"error","message":"cannot find value `helth` in this scope","spans":[{"byte_end":42,"byte_start":37,"column_end":15,"column_start":10,"expansion":null,"file_name":"crates/game-logic/src/lib.rs","is_primary":true,"label":"not found in this scope","line_end":12,"line_start":12}]}}
{"reason":"compiler-message","package_id":"game-logic","message":{"children":[],"code":null,"level":"warning","message":"unused variable: `dt`","spans":[{"file_name":"crates/game-logic/src/lib.rs","is_primary":true,"line_start":5,"column_start":9}]}}
{"reason":"compiler-message","package_id":"game-logic","message":{"children":[],"code":null,"level":"error","message":"aborting due to 1 previous error","spans":[]}}
{"reason":"compiler-artifact","target":{"kind":["cdylib"],"name":"game_logic_dylib"},"filenames":["/tmp/target/dev-hot/libgame_logic_dylib.dylib"]}"#;

    let diags = parse_rustc_json_diagnostics(sample_json);
    assert_eq!(diags.len(), 2);
    assert_eq!(diags[0].severity, Severity::Error);
    assert_eq!(
        diags[0].file.as_deref(),
        Some("crates/game-logic/src/lib.rs")
    );
    assert_eq!(diags[0].line, Some(12));
    assert_eq!(diags[0].column, Some(10));
    assert!(diags[0].message.contains("cannot find value `helth`"));
    assert!(diags[0].message.contains("similar name exists: `health`"));

    assert_eq!(diags[1].severity, Severity::Warning);
    assert_eq!(diags[1].line, Some(5));

    assert_eq!(
        find_dylib_artifact(sample_json),
        Some(PathBuf::from(
            "/tmp/target/dev-hot/libgame_logic_dylib.dylib"
        ))
    );

    // Content change tracking
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("world/regions")).unwrap();
    std::fs::write(root.join("world/regions/start.region.ron"), "(v: 1)").unwrap();

    let compiler = Compiler::new(root.to_path_buf());
    assert_eq!(compiler.sync_changes(), SyncOutcome::NoChanges);

    std::fs::write(root.join("world/regions/start.region.ron"), "(v: 2)").unwrap();
    match compiler.sync_changes() {
        SyncOutcome::FilesChanged {
            paths,
            content_files,
        } => {
            assert_eq!(paths, vec!["world/regions/start.region.ron"]);
            assert_eq!(content_files.len(), 1);
            assert!(content_files[0].bytes_base64.is_some());
        }
        other => panic!("expected FilesChanged, got {other:?}"),
    }
    assert_eq!(compiler.sync_changes(), SyncOutcome::NoChanges);
}

#[tokio::test]
async fn control_hub_handshake_origin_check_forwarding_and_director_focus() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let control_addr = listener.local_addr().unwrap();
    let web_origin = "http://127.0.0.1:49999".to_string();

    let host = DevHost::new(
        dir.path().to_path_buf(),
        EngineConfig::default(),
        format!("ws://{control_addr}"),
        web_origin.clone(),
    );
    host.register_external_process("client-1", "client", false);

    let server_task = tokio::spawn(control::serve(listener, host.clone()));

    // 1. Reject mismatched browser Origin
    let mut bad_req = format!("ws://{control_addr}")
        .into_client_request()
        .unwrap();
    bad_req
        .headers_mut()
        .insert(header::ORIGIN, "http://evil.example".parse().unwrap());
    let bad_res = tokio_tungstenite::connect_async(bad_req).await;
    assert!(bad_res.is_err(), "foreign Origin must be rejected");

    // 2. Reject incompatible protocol version
    let incompat_req = format!("ws://{control_addr}")
        .into_client_request()
        .unwrap();
    let (mut incompat_ws, _) = tokio_tungstenite::connect_async(incompat_req)
        .await
        .unwrap();
    let bad_hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION + 99,
        engine_version: ENGINE_VERSION.to_string(),
        process_id: Some("client-1".to_string()),
        role: "client".to_string(),
        pid: Some(123),
        title: "Test".to_string(),
    });
    incompat_ws
        .send(Message::text(serde_json::to_string(&bad_hello).unwrap()))
        .await
        .unwrap();
    let reply = incompat_ws.next().await.unwrap().unwrap();
    let parsed: HostMessage = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    assert!(matches!(parsed, HostMessage::Refused { .. }));
    let _ = incompat_ws.close(None).await;

    // 3. Connect with matching Origin + valid Hello
    let mut good_req = format!("ws://{control_addr}")
        .into_client_request()
        .unwrap();
    good_req
        .headers_mut()
        .insert(header::ORIGIN, web_origin.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(good_req).await.unwrap();
    let hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.to_string(),
        process_id: Some("client-1".to_string()),
        role: "client".to_string(),
        pid: Some(std::process::id()),
        title: "Test".to_string(),
    });
    ws.send(Message::text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();

    let welcome_msg = ws.next().await.unwrap().unwrap();
    let welcome: HostMessage = serde_json::from_str(welcome_msg.to_text().unwrap()).unwrap();
    assert_eq!(welcome, HostMessage::Welcome);

    // 4. Send DirectorFocus and verify caching
    let mut focus = DirectorFocusState {
        director_active: true,
        tick: 420,
        ..DirectorFocusState::default()
    };
    focus.pins.push(SpatialPin {
        asset_path: None,
        name: "@1".to_string(),
        chunk: mycelium_schema::ChunkCoord::new(1, 0, -2),
        local_pos: [3.0, 1.5, 4.0].into(),
        global_pos: None,
        normal: [0.0, 1.0, 0.0].into(),
        material: "stone".to_string(),
        entity: Some(99),
        lineage: LineageInfo::Dynamic,
        walkable: true,
        nav_island: None,
        world_aabb: None,
        components: None,
        thumbnail_path: None,
    });
    ws.send(Message::text(
        serde_json::to_string(&GameMessage::DirectorFocus(focus.clone())).unwrap(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let cached = host.director_focus(Some("client-1")).unwrap();
    assert_eq!(cached, focus);

    // 5. Forward a tool request and answer it
    let forward_host = host.clone();
    let call_task = tokio::spawn(async move {
        forward_host
            .forward_tool(Some("client-1"), "query_entities", json!({ "limit": 5 }))
            .await
    });

    let req_msg = ws.next().await.unwrap().unwrap();
    let req: HostMessage = serde_json::from_str(req_msg.to_text().unwrap()).unwrap();
    let HostMessage::Request { id, tool, args } = req else {
        panic!("expected HostMessage::Request, got {req:?}");
    };
    assert_eq!(tool, "query_entities");
    assert_eq!(args, json!({ "limit": 5 }));

    let resp = GameMessage::Response {
        id,
        outcome: ToolOutcome::text("entities: []"),
    };
    ws.send(Message::text(serde_json::to_string(&resp).unwrap()))
        .await
        .unwrap();

    let outcome = call_task.await.unwrap().unwrap();
    assert_eq!(outcome, ToolOutcome::text("entities: []"));

    server_task.abort();
}

#[tokio::test]
async fn watchdog_detects_hung_process_and_records_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let control_addr = listener.local_addr().unwrap();

    let host = DevHost::new(
        dir.path().to_path_buf(),
        EngineConfig::default(),
        format!("ws://{control_addr}"),
        "http://127.0.0.1:49998".to_string(),
    );
    host.set_watchdog_timeout(Some(Duration::from_millis(80)));
    host.register_external_process("standalone-1", "standalone", false);

    let server_task = tokio::spawn(control::serve(listener, host.clone()));
    let watchdog_task = host.spawn_watchdog();

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{control_addr}"))
        .await
        .unwrap();
    let hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.to_string(),
        process_id: Some("standalone-1".to_string()),
        role: "standalone".to_string(),
        pid: None,
        title: "WatchdogTest".to_string(),
    });
    ws.send(Message::text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    let _ = ws.next().await; // Welcome

    // Never answer HeartbeatPing; wait past the 80ms threshold.
    tokio::time::sleep(Duration::from_millis(220)).await;

    let procs = host.list_processes();
    let restarts = procs["processes"][0]["watchdog_restarts"].as_u64().unwrap();
    assert!(
        restarts >= 1,
        "expected watchdog_restarts >= 1, got {procs}"
    );
    let status = host.build_status();
    assert!(
        status
            .runtime_diagnostics
            .iter()
            .any(|d| d.message.contains("watchdog: process `standalone-1` hung")),
        "expected watchdog diagnostic in {:?}",
        status.runtime_diagnostics
    );

    watchdog_task.abort();
    server_task.abort();
}

#[test]
fn macos_app_packaging_and_notices_generation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("world")).unwrap();
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(root.join("world/start.ron"), "(ok: true)").unwrap();
    std::fs::write(
        root.join("assets/LICENSES.ron"),
        "[(\"kenney_crate.glb\", \"CC0-1.0\")]",
    )
    .unwrap();

    let cfg = EngineConfig {
        title: "Lantern & Post".to_string(),
        ..EngineConfig::default()
    };
    let notices = generate_third_party_notices(root, &cfg);
    assert!(notices.contains("Mycelium Engine"));
    assert!(notices.contains("SGL"));
    assert!(notices.contains("kenney_crate.glb"));

    let bundle_path = root.join(BUNDLE_FILENAME);
    pack_bundle(root, &bundle_path, false).unwrap();
    let bundle_bytes = std::fs::read(&bundle_path).unwrap();
    let exe = std::env::current_exe().unwrap();

    let staging = root.join("staging");
    std::fs::create_dir_all(&staging).unwrap();
    let app_dir = package_macos_app(
        &staging,
        &MacosAppSpec {
            app_name: "Lantern Post",
            display_name: &cfg.title,
            exe_name: "client",
            bundle_id: "dev.mycelium.lantern-post",
            exe_src: &exe,
            bundle_bytes: &bundle_bytes,
            notices_text: &notices,
            icon_src: None,
        },
    )
    .unwrap();

    assert!(app_dir.join("Contents/MacOS/client").is_file());
    assert!(app_dir.join("Contents/Resources/game.bundle").is_file());
    assert!(
        app_dir
            .join("Contents/Resources/THIRD_PARTY_NOTICES.txt")
            .is_file()
    );
    assert!(app_dir.join("Contents/Info.plist").is_file());

    #[cfg(target_os = "macos")]
    {
        let plutil = std::process::Command::new("plutil")
            .args(["-lint"])
            .arg(app_dir.join("Contents/Info.plist"))
            .output()
            .unwrap();
        assert!(plutil.status.success());

        let verify = std::process::Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app_dir)
            .output()
            .unwrap();
        assert!(
            verify.status.success(),
            "package_macos_app must ad-hoc sign cleanly: {}",
            String::from_utf8_lossy(&verify.stderr)
        );
    }
}

#[tokio::test]
async fn dev_host_starts_mcp_control_and_web_listeners_and_shuts_down() {
    let dir = tempfile::tempdir().unwrap();
    let running = crate::start_dev_host(dir.path(), Some(0))
        .await
        .expect("start_dev_host on ephemeral ports");
    assert_ne!(running.mcp_addr.port(), 0);
    assert_ne!(running.control_addr.port(), 0);
    assert_ne!(running.web_addr.port(), 0);

    let handler = crate::mcp::McpHandler {
        host: running.host.clone(),
    };
    let info = rmcp::ServerHandler::get_info(&handler);
    assert_eq!(info.server_info.name, "mycelium-dev");

    let list = handler.list_all_tools();
    assert!(list.iter().any(|t| t.name == "list_processes"));
    assert!(list.iter().any(|t| t.name == "build_status"));
    assert!(list.iter().any(|t| t.name == "export_game"));
    assert!(list.iter().any(|t| t.name == "get_director_focus"));
    assert!(list.iter().any(|t| t.name == "audit_region"));

    running.stop_all().await;
}

#[tokio::test]
async fn dev3_sync_before_tool_blocks_game_tools_after_watcher_consumes_failed_build() {
    let dir = tempfile::tempdir().unwrap();
    let running = crate::start_dev_host(dir.path(), Some(0))
        .await
        .expect("start_dev_host");
    running.host.inject_failed_build_for_test(vec![
        mycelium_protocol::WireDiagnostic {
            severity: mycelium_protocol::Severity::Error,
            message: "expected `;`, found `}`".to_string(),
            file: Some("crates/game-logic/src/lib.rs".to_string()),
            line: Some(14),
            column: Some(5),
        },
    ]);

    // `sync_before_tool` must fail even when no new file mtime changes exist since the watcher's build.
    let err = running
        .host
        .sync_before_tool()
        .await
        .expect_err("sync_before_tool must block while last_build_ok == false");
    assert!(err.contains("crates/game-logic/src/lib.rs:14:5"));

    // Meanwhile `build_status` remains inspectable so the agent can read structured diagnostics.
    let status = running.host.build_status();
    assert!(!status.last_build_ok);
    assert_eq!(status.diagnostics.len(), 1);

    running.stop_all().await;
}

#[test]
fn watcher_wgsl_edit_validates_loop_budget_and_records_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("shaders")).unwrap();
    let compiler = crate::compiler::Compiler::new(dir.path().to_path_buf());

    // Write an over-budget loop WGSL shader after Compiler initialization.
    std::fs::write(
        dir.path().join("shaders/broken.wgsl"),
        "fn surface() {\n    for (var i: i32 = 0; i < 1000; i = i + 1) {}\n}\n",
    )
    .unwrap();

    let report = compiler.sync_changes_detailed();
    assert!(
        report.content.is_none(),
        "invalid WGSL must not be broadcast as a valid content reload"
    );
    let status = compiler.status();
    assert_eq!(status.runtime_diagnostics.len(), 1);
    assert_eq!(
        status.runtime_diagnostics[0].file.as_deref(),
        Some("shaders/broken.wgsl")
    );
    assert!(status.runtime_diagnostics[0].line.is_some());
}
