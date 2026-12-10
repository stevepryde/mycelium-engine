//! Tests for `myce` CLI scaffolding and dependency boundary checks.

use std::path::PathBuf;

use mycelium_protocol::EngineConfig;

use crate::check::{
    AuditOptions, find_forbidden_crate_in_tree, parse_audit_args, run_check,
    validate_project_assets,
};
use crate::scaffold::{ScaffoldOptions, scaffold_project};

#[test]
fn myce_new_scaffolds_complete_project_structure() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("my-game");
    let fake_engine = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();

    scaffold_project(&ScaffoldOptions {
        dir: &project_dir,
        engine_path: Some(&fake_engine),
        port: 7905,
        mode_2d: false,
    })
    .expect("scaffold project");

    for expected in [
        "Cargo.toml",
        "engine.ron",
        ".mcp.json",
        ".gitignore",
        "AGENTS.md",
        "CLAUDE.md",
        "crates/game-logic/Cargo.toml",
        "crates/game-logic/src/lib.rs",
        "crates/game-logic-dylib/Cargo.toml",
        "crates/game-logic-dylib/src/lib.rs",
        "shells/client/Cargo.toml",
        "shells/client/src/main.rs",
        "shells/server/Cargo.toml",
        "shells/server/src/main.rs",
        "shells/dev/Cargo.toml",
        "shells/dev/src/main.rs",
        "world/prefabs/sample.prefab.ron",
        "world/regions/start.region.ron",
        "world/tuning/.gitkeep",
        "shaders/.gitkeep",
        "assets/.gitkeep",
        "tapes/.gitkeep",
    ] {
        assert!(
            project_dir.join(expected).is_file(),
            "missing scaffolded file: {expected}"
        );
    }

    let root_toml = std::fs::read_to_string(project_dir.join("Cargo.toml")).unwrap();
    assert!(root_toml.contains("[profile.dev.package.\"*\"]"));
    assert!(root_toml.contains("[profile.dev-hot]"));
    assert!(root_toml.contains("[profile.release]"));
    assert!(root_toml.contains("[profile.web]"));
    assert!(root_toml.contains("unsafe_code = \"forbid\""));

    let engine_ron = std::fs::read_to_string(project_dir.join("engine.ron")).unwrap();
    let cfg = EngineConfig::from_ron_str(&engine_ron).expect("valid engine.ron");
    assert_eq!(cfg.mcp_port, 7905);
    assert_eq!(cfg.title, "My Game");
    assert!(cfg.roles.contains_key("server"));
    assert!(cfg.roles.contains_key("client"));
    assert!(cfg.roles.contains_key("standalone"));
    assert!(cfg.roles.contains_key("web"));

    let agents_md = std::fs::read_to_string(project_dir.join("AGENTS.md")).unwrap();
    assert!(agents_md.contains("--listen"));
    assert!(agents_md.contains("--connect"));

    let mcp_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(project_dir.join(".mcp.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["mycelium"]["url"],
        "http://127.0.0.1:7905/mcp"
    );

    let dylib_toml =
        std::fs::read_to_string(project_dir.join("crates/game-logic-dylib/Cargo.toml")).unwrap();
    assert!(dylib_toml.contains("unsafe_code = \"deny\""));

    let dylib_rs =
        std::fs::read_to_string(project_dir.join("crates/game-logic-dylib/src/lib.rs")).unwrap();
    assert!(dylib_rs.contains("mycelium_loader::export_dylib_entry!(game_logic);"));

    let logic_rs =
        std::fs::read_to_string(project_dir.join("crates/game-logic/src/lib.rs")).unwrap();
    assert!(logic_rs.contains("Component"));
    assert!(logic_rs.contains("SystemDescriptor"));
    assert!(logic_rs.contains("ProbeDescriptor"));

    let prefab_ron =
        std::fs::read_to_string(project_dir.join("world/prefabs/sample.prefab.ron")).unwrap();
    ron::from_str::<ron::Value>(&prefab_ron).expect("valid prefab ron");
    let region_ron =
        std::fs::read_to_string(project_dir.join("world/regions/start.region.ron")).unwrap();
    ron::from_str::<ron::Value>(&region_ron).expect("valid region ron");

    // Non-empty directory fails cleanly
    let err = scaffold_project(&ScaffoldOptions {
        dir: &project_dir,
        engine_path: Some(&fake_engine),
        port: 7905,
        mode_2d: true,
    })
    .unwrap_err();
    assert!(err.contains("not empty"));
}

#[test]
fn check_detects_forbidden_crates_in_cargo_tree() {
    let clean = "\
game-logic v0.1.0
├── mycelium-api v0.2.0
│   ├── glam v0.33.2
│   └── sgl-core v0.16.0
└── serde_json v1.0.140
";
    assert_eq!(find_forbidden_crate_in_tree(clean), None);

    let dirty = "\
game-logic v0.1.0
├── mycelium-api v0.2.0
└── tokio v1.45.0
";
    assert_eq!(find_forbidden_crate_in_tree(dirty), Some("tokio"));

    let dirty_wgpu = "\
game-logic v0.1.0
└── wgpu v30.0.1
";
    assert_eq!(find_forbidden_crate_in_tree(dirty_wgpu), Some("wgpu"));

    for extra in ["naga", "sgl-post-fx", "symphonia", "rmcp"] {
        let tree = format!("game-logic v0.1.0\n└── {extra} v1.0.0\n");
        assert_eq!(find_forbidden_crate_in_tree(&tree), Some(extra));
    }

    // WORLD-1: EngineConfig validates power-of-two chunk_size in 16..=128.
    assert!(EngineConfig::from_ron_str("(chunk_size: 24)").is_err());
    assert!(EngineConfig::from_ron_str("(chunk_size: 8)").is_err());
    assert!(EngineConfig::from_ron_str("(chunk_size: 64)").is_ok());
}

#[test]
fn audit_args_parser_validates_region_and_chunks() {
    assert_eq!(
        parse_audit_args(&["--region".into(), "start".into()]).unwrap(),
        AuditOptions {
            region: Some("start".into()),
            chunks: None,
        }
    );
    assert_eq!(
        parse_audit_args(&["--chunks=-1,0,-2..2,3,4".into()]).unwrap(),
        AuditOptions {
            region: None,
            chunks: Some("-1,0,-2..2,3,4".into()),
        }
    );
    assert!(parse_audit_args(&["--chunks".into(), "2,0,0..1,0,0".into()]).is_err());
    assert!(parse_audit_args(&["--unknown".into()]).is_err());
}

#[test]
fn check_fails_when_assets_contain_errors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("assets")).unwrap();
    std::fs::write(root.join("assets/broken.glb"), b"corrupt-glb").unwrap();
    let err = validate_project_assets(root).unwrap_err();
    assert!(err.contains("assets/broken.glb"));
}

#[test]
fn check_rejects_unbounded_loop_wgsl_shader() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("shaders")).unwrap();
    std::fs::write(
        root.join("shaders/bad_loop.wgsl"),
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
    let err = run_check(root).unwrap_err();
    assert!(err.contains("bad_loop.wgsl"), "got: {err}");
    assert!(err.contains("SHADER_LOOP_BUDGET"), "got: {err}");
}
