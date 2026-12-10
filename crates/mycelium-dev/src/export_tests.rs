//! Tests for Phase 4 release bundle, notices, web template, WGSL validation, and multi-process DevHost (`PROJ-6`..`PROJ-8`, `NET-10`).

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{
    ContentFile, ENGINE_VERSION, EngineConfig, GameMessage, Hello, HostMessage, PROTOCOL_VERSION,
    RoleConfig,
};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::bundle::{BundleReader, pack_bundle};
use crate::compiler::{ContentSyncResult, RustSyncResult, SyncReport};
use crate::control;
use crate::export::{
    ExportTarget, detect_client_export_features, ingest_assets_for_export, render_web_html,
    web_headers_template,
};
use crate::host::DevHost;
use crate::notices::{
    extract_cargo_notices_from_metadata, generate_third_party_notices_for_target,
};
use crate::pages::content_type_for_file;
use crate::watch::build_content_files;
use crate::wgsl_check::validate_wgsl_shaders_dir;

#[test]
fn pack_bundle_includes_engine_ron_and_server_only_strips_media() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("world/regions")).unwrap();
    std::fs::create_dir_all(root.join("shaders")).unwrap();
    std::fs::create_dir_all(root.join("assets/textures")).unwrap();
    std::fs::create_dir_all(root.join(".mycelium/cache/assets/textures")).unwrap();

    let cfg_ron = EngineConfig::default().to_ron_pretty().unwrap();
    std::fs::write(root.join("engine.ron"), &cfg_ron).unwrap();
    std::fs::write(
        root.join("world/regions/start.region.ron"),
        "(slug: \"start\")",
    )
    .unwrap();
    std::fs::write(root.join("shaders/fx.wgsl"), "@fragment fn fs_main() {}").unwrap();
    std::fs::write(
        root.join(".mycelium/cache/assets/textures/wall.ktx2"),
        b"ktx2",
    )
    .unwrap();
    std::fs::write(root.join("assets/sfx.wav"), b"RIFF").unwrap();
    std::fs::write(root.join("assets/nav.bin"), b"nav").unwrap();

    let client_bundle = root.join("out/client.bundle");
    let client_manifest = pack_bundle(root, &client_bundle, false).expect("pack client bundle");
    for entry in &client_manifest.entries {
        assert_eq!(entry.offset % 64, 0, "entry {} not 64B aligned", entry.path);
    }
    let bytes = std::fs::read(&client_bundle).unwrap();
    let reader = BundleReader::from_slice(&bytes).unwrap();
    reader.verify_hashes().unwrap();
    assert_eq!(
        reader.get_str("engine.ron").unwrap(),
        Some(cfg_ron.as_str())
    );
    assert!(reader.get("shaders/fx.wgsl").is_some());
    assert!(reader.get("assets/textures/wall.ktx2").is_some());
    assert!(reader.get("assets/sfx.wav").is_some());

    let srv_bundle = root.join("out/server.bundle");
    let srv_manifest = pack_bundle(root, &srv_bundle, true).expect("pack server bundle");
    let srv_paths: Vec<&str> = srv_manifest
        .entries
        .iter()
        .map(|e| e.path.as_str())
        .collect();
    assert_eq!(
        srv_paths,
        vec![
            "assets/nav.bin",
            "engine.ron",
            "world/regions/start.region.ron"
        ]
    );
    let srv_bytes = std::fs::read(&srv_bundle).unwrap();
    let srv_reader = BundleReader::from_slice(&srv_bytes).unwrap();
    srv_reader.verify_hashes().unwrap();
    assert_eq!(
        srv_reader.get_str("engine.ron").unwrap(),
        Some(cfg_ron.as_str())
    );
}

#[test]
fn web_html_template_fetches_relative_bundle_and_reads_connect_query() {
    let html = render_web_html("Lantern & Post");
    assert!(html.contains("<title>Lantern &amp; Post</title>"));
    assert!(html.contains("import init from \"./game.js\";"));
    assert!(html.contains("globalThis.__MYCELIUM_BUNDLE_PROMISE = fetch(\"./game.bundle\")"));
    assert!(html.contains("globalThis.__MYCELIUM_CONNECT"));
    assert!(html.contains("params.get(\"connect\")"));
    assert!(html.contains("id=\"mycelium-canvas\""));
    assert!(html.contains("id=\"mycelium-boot-overlay\""));
    assert!(html.contains("id=\"mycelium-boot-status\""));
    assert!(html.contains("\"gpu\" in navigator"));
    assert!(!html.contains("\"/game."));

    let headers = web_headers_template();
    assert!(headers.contains("Cross-Origin-Opener-Policy: same-origin"));
    assert!(headers.contains("Cross-Origin-Embedder-Policy: credentialless"));
    assert!(headers.contains("Content-Type: application/wasm"));
    assert!(headers.contains("Content-Type: application/octet-stream"));
}

#[test]
fn pages_mime_types_and_client_export_features_and_cache_priority() {
    assert_eq!(
        content_type_for_file("index.html"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        content_type_for_file("game.js"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        content_type_for_file("snippets/helper.mjs"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        content_type_for_file("game_bg.wasm"),
        Some("application/wasm")
    );
    assert_eq!(
        content_type_for_file("game.bundle"),
        Some("application/octet-stream")
    );
    assert_eq!(
        content_type_for_file("THIRD_PARTY_NOTICES.txt"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        content_type_for_file("manifest.json"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(content_type_for_file("secret.env"), None);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("shells/client")).unwrap();
    std::fs::write(
        root.join("shells/client/Cargo.toml"),
        "[package]\nname = \"client\"\n[features]\ndefault = [\"client\", \"dev\"]\n",
    )
    .unwrap();
    assert_eq!(detect_client_export_features(root, "client"), "client");

    std::fs::write(
        root.join("shells/client/Cargo.toml"),
        "[package]\nname = \"client\"\n[features]\ndefault = [\"client\", \"render-3d\"]\n",
    )
    .unwrap();
    assert_eq!(
        detect_client_export_features(root, "client"),
        "client,render-3d"
    );

    // Compiled cache takes precedence over raw source asset when building browser ContentFiles.
    std::fs::create_dir_all(root.join("assets/models")).unwrap();
    std::fs::create_dir_all(root.join(".mycelium/cache/assets/models")).unwrap();
    std::fs::write(root.join("assets/models/hero.glb"), b"raw-glb").unwrap();
    std::fs::write(
        root.join(".mycelium/cache/assets/models/hero.glb"),
        b"compiled-glb",
    )
    .unwrap();
    let files = build_content_files(root, &["assets/models/hero.glb".to_string()]);
    assert_eq!(files.len(), 1);
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(files[0].bytes_base64.as_ref().unwrap())
        .unwrap();
    assert_eq!(decoded, b"compiled-glb");
}

#[test]
fn export_ingest_fails_on_broken_assets() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(root.join("assets/bad.glb"), b"not-a-glb").unwrap();
    let err = ingest_assets_for_export(root).unwrap_err();
    assert!(err.contains("assets/bad.glb"));
}

#[test]
fn notices_filter_cargo_metadata_per_target_root() {
    let meta = json!({
        "workspace_members": ["client 0.1.0", "server 0.1.0"],
        "packages": [
            { "id": "client 0.1.0", "name": "client", "version": "0.1.0", "license": "MIT" },
            { "id": "server 0.1.0", "name": "server", "version": "0.1.0", "license": "MIT" },
            { "id": "sgl-3d 0.16.0", "name": "sgl-3d", "version": "0.16.0", "license": "MIT OR Apache-2.0" },
            { "id": "wgpu 30.0.1", "name": "wgpu", "version": "30.0.1", "license": "MIT OR Apache-2.0" },
            { "id": "sgl-net 0.16.0", "name": "sgl-net", "version": "0.16.0", "license": "MIT OR Apache-2.0" },
            { "id": "tempfile 3.0.0", "name": "tempfile", "version": "3.0.0", "license": "MIT" }
        ],
        "resolve": {
            "nodes": [
                {
                    "id": "client 0.1.0",
                    "deps": [
                        { "pkg": "sgl-3d 0.16.0", "dep_kinds": [{ "kind": null }] },
                        { "pkg": "sgl-net 0.16.0", "dep_kinds": [{ "kind": null }] },
                        { "pkg": "tempfile 3.0.0", "dep_kinds": [{ "kind": "dev" }] }
                    ]
                },
                {
                    "id": "sgl-3d 0.16.0",
                    "deps": [{ "pkg": "wgpu 30.0.1", "dep_kinds": [{ "kind": null }] }]
                },
                {
                    "id": "server 0.1.0",
                    "deps": [
                        { "pkg": "sgl-net 0.16.0", "dep_kinds": [{ "kind": null }] },
                        { "pkg": "tempfile 3.0.0", "dep_kinds": [{ "kind": "dev" }] }
                    ]
                },
                { "id": "sgl-net 0.16.0", "deps": [] },
                { "id": "wgpu 30.0.1", "deps": [] },
                { "id": "tempfile 3.0.0", "deps": [] }
            ]
        }
    });

    let srv = extract_cargo_notices_from_metadata(&meta, Some("server"));
    assert!(srv.lines.iter().any(|l| l.starts_with("sgl-net ")));
    assert!(!srv.lines.iter().any(|l| l.starts_with("sgl-3d ")));
    assert!(!srv.lines.iter().any(|l| l.starts_with("wgpu ")));
    assert!(!srv.lines.iter().any(|l| l.starts_with("tempfile ")));

    let cli = extract_cargo_notices_from_metadata(&meta, Some("client"));
    assert!(cli.lines.iter().any(|l| l.starts_with("sgl-3d ")));
    assert!(cli.lines.iter().any(|l| l.starts_with("wgpu ")));
    assert!(cli.lines.iter().any(|l| l.starts_with("sgl-net ")));
    assert!(!cli.lines.iter().any(|l| l.starts_with("tempfile ")));

    let dir = tempfile::tempdir().unwrap();
    let cfg = EngineConfig::default();
    let txt = generate_third_party_notices_for_target(dir.path(), &cfg, Some(ExportTarget::Server));
    assert!(txt.contains("Target: server"));
    assert!(txt.contains("SGL (https://github.com/stevepryde/sgl)"));
}

#[test]
fn wgsl_validation_accepts_valid_and_rejects_loop_budget_and_unbounded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("shaders/sub")).unwrap();

    std::fs::write(
        root.join("shaders/surface.wgsl"),
        r#"
struct ShaderParams { tint: vec4<f32>, }
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 8u; i += 1u) {
        out.base_color *= params.tint;
    }
    return out;
}
"#,
    )
    .unwrap();

    std::fs::write(
        root.join("shaders/sub/hdr.wgsl"),
        r#"
struct EffectParams { strength: f32, }
fn hdr_effect(color: vec3<f32>, ctx: EffectContext, params: EffectParams) -> vec3<f32> {
    return color * params.strength;
}
"#,
    )
    .unwrap();

    assert_eq!(validate_wgsl_shaders_dir(root).unwrap(), 2);

    // Exceeds SHADER_LOOP_BUDGET (256)
    std::fs::write(
        root.join("shaders/over_budget.wgsl"),
        r#"
struct ShaderParams { tint: vec4<f32>, }
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex { return v; }
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 300u; i += 1u) {
        out.roughness *= 0.99;
    }
    return out;
}
"#,
    )
    .unwrap();
    let err = validate_wgsl_shaders_dir(root).unwrap_err();
    assert!(err.contains("over_budget.wgsl"), "got: {err}");
    assert!(err.contains("SHADER_LOOP_BUDGET"), "got: {err}");

    // Unbounded loop {}
    std::fs::remove_file(root.join("shaders/over_budget.wgsl")).unwrap();
    std::fs::write(
        root.join("shaders/unbounded.wgsl"),
        r#"
struct ShaderParams { tint: vec4<f32>, }
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex { return v; }
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    loop { break; }
    return s;
}
"#,
    )
    .unwrap();
    let err = validate_wgsl_shaders_dir(root).unwrap_err();
    assert!(err.contains("unbounded.wgsl"), "got: {err}");
    assert!(err.contains("SHADER_LOOP_BUDGET"), "got: {err}");
}

#[tokio::test]
async fn dev_host_attaches_one_server_and_two_clients_and_broadcasts_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let control_addr = listener.local_addr().unwrap();

    let mut cfg = EngineConfig::default();
    cfg.roles.insert(
        "client_2".to_string(),
        RoleConfig {
            package: "client".to_string(),
            browser: false,
            args: vec!["--connect".to_string(), "127.0.0.1:8801".to_string()],
        },
    );

    let host = DevHost::new(
        dir.path().to_path_buf(),
        cfg,
        format!("ws://{control_addr}"),
        "http://127.0.0.1:49997".to_string(),
    );
    host.register_external_process("srv-1", "server", false);
    host.register_external_process("cli-1", "client", false);
    host.register_external_process("cli-2", "client_2", false);

    let server_task = tokio::spawn(control::serve(listener, host.clone()));

    // Mismatched role ("client" claiming to be "server" slot) must be refused
    let (mut bad_ws, _) = tokio_tungstenite::connect_async(format!("ws://{control_addr}"))
        .await
        .unwrap();
    let bad_hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.to_string(),
        process_id: Some("srv-1".to_string()),
        role: "client".to_string(),
        pid: Some(10),
        title: "Net10".to_string(),
    });
    bad_ws
        .send(Message::text(serde_json::to_string(&bad_hello).unwrap()))
        .await
        .unwrap();
    let reply: HostMessage =
        serde_json::from_str(bad_ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(reply, HostMessage::Refused { .. }));

    // Attach 1 server + 2 clients (client_2 reports SimRole "client" or "standalone")
    let connect_peer = |id: &'static str, reported_role: &'static str| {
        let addr = format!("ws://{control_addr}");
        async move {
            let (mut ws, _) = tokio_tungstenite::connect_async(addr).await.unwrap();
            let hello = GameMessage::Hello(Hello {
                protocol_version: PROTOCOL_VERSION,
                engine_version: ENGINE_VERSION.to_string(),
                process_id: Some(id.to_string()),
                role: reported_role.to_string(),
                pid: Some(std::process::id()),
                title: "Net10".to_string(),
            });
            ws.send(Message::text(serde_json::to_string(&hello).unwrap()))
                .await
                .unwrap();
            let welcome: HostMessage =
                serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
            assert_eq!(welcome, HostMessage::Welcome);
            ws
        }
    };

    let mut srv_ws = connect_peer("srv-1", "server").await;
    let mut cli1_ws = connect_peer("cli-1", "client").await;
    let mut cli2_ws = connect_peer("cli-2", "client").await;

    host.broadcast_sync_report(&SyncReport {
        rust: Some(RustSyncResult {
            generation: 2,
            dylib_path: Some(PathBuf::from("/tmp/libgame_logic_dylib.dylib")),
            duration_ms: 120,
            success: true,
            diagnostics: Vec::new(),
        }),
        content: Some(ContentSyncResult {
            paths: vec!["world/regions/start.region.ron".to_string()],
            content_files: vec![ContentFile {
                path: "world/regions/start.region.ron".to_string(),
                bytes_base64: None,
            }],
        }),
    });

    for ws in [&mut srv_ws, &mut cli1_ws, &mut cli2_ws] {
        let mut got_files = false;
        let mut got_swap = false;
        for _ in 0..2 {
            let raw = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let msg: HostMessage = serde_json::from_str(raw.to_text().unwrap()).unwrap();
            match msg {
                HostMessage::FilesChanged { paths } => {
                    assert_eq!(paths, vec!["world/regions/start.region.ron"]);
                    got_files = true;
                }
                HostMessage::SwapLogic { generation, .. } => {
                    assert_eq!(generation, 2);
                    got_swap = true;
                }
                other => panic!("unexpected broadcast message: {other:?}"),
            }
        }
        assert!(got_files && got_swap);
    }

    server_task.abort();
}

#[tokio::test]
async fn dev_host_sends_browser_content_before_files_changed() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let control_addr = listener.local_addr().unwrap();

    let host = DevHost::new(
        dir.path().to_path_buf(),
        EngineConfig::default(),
        format!("ws://{control_addr}"),
        "http://127.0.0.1:49996".to_string(),
    );
    host.register_external_process("web-1", "web", true);
    let server_task = tokio::spawn(control::serve(listener, host.clone()));

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{control_addr}"))
        .await
        .unwrap();
    let hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.to_string(),
        process_id: Some("web-1".to_string()),
        role: "standalone".to_string(),
        pid: None,
        title: "BrowserOrder".to_string(),
    });
    ws.send(Message::text(serde_json::to_string(&hello).unwrap()))
        .await
        .unwrap();
    // Drain initial Welcome + initial Content snapshot.
    let first: HostMessage =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(first, HostMessage::Welcome);
    let second: HostMessage =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert!(matches!(second, HostMessage::Content { .. }));

    // Broadcast a live content edit: browser MUST receive `Content` BEFORE `FilesChanged`.
    host.broadcast_sync_report(&SyncReport {
        rust: None,
        content: Some(ContentSyncResult {
            paths: vec!["world/prefabs/hero.prefab.ron".to_string()],
            content_files: vec![ContentFile {
                path: "world/prefabs/hero.prefab.ron".to_string(),
                bytes_base64: Some("KCk=".to_string()),
            }],
        }),
    });

    let msg1: HostMessage = serde_json::from_str(
        tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    let msg2: HostMessage = serde_json::from_str(
        tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .to_text()
            .unwrap(),
    )
    .unwrap();
    assert!(
        matches!(msg1, HostMessage::Content { .. }),
        "expected HostMessage::Content first, got {msg1:?}"
    );
    assert!(
        matches!(msg2, HostMessage::FilesChanged { .. }),
        "expected HostMessage::FilesChanged second, got {msg2:?}"
    );

    server_task.abort();
}
