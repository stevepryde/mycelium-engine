//! Clean-slate game repository scaffolding for `myce new` (`PROJ-1`, `PROJ-2`).

use std::path::Path;

use mycelium_protocol::EngineConfig;

#[derive(Clone, Debug)]
pub struct ScaffoldOptions<'a> {
    pub dir: &'a Path,
    pub engine_path: Option<&'a Path>,
    pub port: u16,
    pub mode_2d: bool,
}

/// Scaffold a complete Mycelium game repository at `opts.dir` (`PROJ-1`, `PROJ-2`).
pub fn scaffold_project(opts: &ScaffoldOptions<'_>) -> Result<(), String> {
    let dir = opts.dir;
    if dir.exists() {
        let mut entries =
            std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "destination `{}` already exists and is not empty",
                dir.display()
            ));
        }
    } else {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }

    let raw_name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("mycelium-game");
    let pkg_slug = sanitize_crate_slug(raw_name);
    let title = title_from_slug(raw_name);

    for rel in [
        "crates/game-logic/src",
        "crates/game-logic-dylib/src",
        "shells/client/src",
        "shells/server/src",
        "shells/dev/src",
        "world/prefabs",
        "world/regions",
        "world/tuning",
        "shaders",
        "assets",
        "tapes",
    ] {
        std::fs::create_dir_all(dir.join(rel)).map_err(|e| format!("creating {rel}: {e}"))?;
    }

    let engine_deps = format_engine_workspace_deps(opts.engine_path)?;
    let mut root_cargo = format!(
        r#"[workspace]
members = ["crates/*", "shells/*"]
resolver = "3"

[workspace.package]
version = "0.1.0"
edition = "2024"
license = "MIT OR Apache-2.0"
publish = false

[workspace.lints.rust]
unsafe_code = "forbid"

[workspace.lints.clippy]
all = {{ level = "warn", priority = -1 }}

[workspace.dependencies]
{engine_deps}
ron = "0.12"
serde = {{ version = "1.0", features = ["derive"] }}
serde_json = "1.0"

[profile.dev]
overflow-checks = true

[profile.dev.package."*"]
opt-level = 3

[profile.dev-hot]
inherits = "dev"
opt-level = 1
debug = "line-tables-only"
codegen-units = 16
incremental = true

[profile.dev-hot.package."*"]
opt-level = 3

[profile.release]
opt-level = 3
lto = "thin"
strip = "symbols"

[profile.web]
inherits = "release"
opt-level = "s"
lto = "fat"
codegen-units = 1
strip = "symbols"
"#
    );
    // Cargo only honors patches in the top-level workspace. Carry the
    // engine's SGL pins into the game, which has its own workspace root.
    let manifest = match opts.engine_path {
        Some(root) => std::fs::read_to_string(root.join("Cargo.toml"))
            .map_err(|e| format!("reading the engine workspace: {e}"))?,
        None => include_str!("../../../Cargo.toml").to_owned(),
    };
    if let Some((_, patches)) = manifest.split_once("[patch.crates-io]") {
        root_cargo.push_str("\n[patch.crates-io]\n");
        for line in patches
            .lines()
            .map(str::trim)
            .take_while(|line| !line.starts_with('['))
        {
            if line.starts_with("sgl-") {
                root_cargo.push_str(line);
                root_cargo.push('\n');
            }
        }
    }
    write_file(&dir.join("Cargo.toml"), &root_cargo)?;

    let cfg = EngineConfig {
        title: title.clone(),
        mcp_port: opts.port,
        ..EngineConfig::default()
    };
    let engine_ron = cfg.to_ron_pretty()?;
    write_file(&dir.join("engine.ron"), &engine_ron)?;

    let mcp_json = serde_json::json!({
        "mcpServers": {
            "mycelium": {
                "type": "http",
                "url": format!("http://127.0.0.1:{}/mcp", opts.port)
            }
        }
    });
    let mcp_text = serde_json::to_string_pretty(&mcp_json).map_err(|e| e.to_string())?;
    write_file(&dir.join(".mcp.json"), &format!("{mcp_text}\n"))?;

    write_file(
        &dir.join(".gitignore"),
        "/target\n/.mycelium\n/export\n*.DS_Store\n",
    )?;

    write_file(&dir.join("world.annotations.json"), "[]\n")?;
    let agents_md = format!(
        "# {title} — Agent Guide\n\n\
        This game runs on **Mycelium Engine** (100% Rust + RON + WGSL).\n\n\
        - **Start the game** — read `world.annotations.json`, run `myce dev` in the current T3 thread and confirm game and agent connection with `myce status`. Busy includes the current turn. Leave it running. Use `myce dev --web` for a browser or `myce dev --host-only` for MCP alone.\n\
        - **Finish the session** — check `myce status`, resolve outstanding requests and save lasting decisions. Review, test and commit session changes including `world.annotations.json`. Leave unrelated edits alone. Run `myce stop` and confirm with `myce status`. Push only when explicitly requested.\n\
        - Validate code, RON manifests, WGSL shaders, and dependency boundaries: `myce check`\n\
        - Run unit/probe/tape tests: `myce test`\n\
        - Run visual/spatial QA audit: `myce audit [--region <slug>]`\n\
        - Export release builds: `myce export <native|macos-app|web|server>`\n\
        - Multiplayer shells (`engine.ron` `roles`): run `shells/server` (`--listen <addr>` / `--port <n>`) and `shells/client` (`--connect <host:port>`, or `?connect=<host:port>` for `web`).\n\
        - Inspect live schemas, Director pins/zones, and simulations via MCP at `http://127.0.0.1:{}/mcp` (`describe_schemas`, `get_director_focus`, `audit_region`, `fork_world`, `step_sim`).\n\
        - Read `world.annotations.json` before changing the world. Apply relevant rules and consult notes. Only explicit human instructions request work.\n\
        - Save lasting decisions with `add_annotation`. Review and commit annotation changes alongside related code at session end.\n\
        - History is read-only. Use temporary test forks and call `dispose_fork` when finished.\n\
        - All gameplay logic lives in `crates/game-logic` (`#![forbid(unsafe_code)]`, hot-reloaded via `game-logic-dylib`).\n",
        opts.port
    );
    write_file(&dir.join("AGENTS.md"), &agents_md)?;
    write_file(&dir.join("CLAUDE.md"), "@AGENTS.md\n")?;

    // crates/game-logic
    write_file(
        &dir.join("crates/game-logic/Cargo.toml"),
        r#"[package]
name = "game-logic"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lints]
workspace = true

[dependencies]
mycelium-api.workspace = true
serde_json.workspace = true
"#,
    )?;

    let game_logic_lib = if opts.mode_2d {
        GAME_LOGIC_2D_RS
    } else {
        GAME_LOGIC_3D_RS
    };
    write_file(&dir.join("crates/game-logic/src/lib.rs"), game_logic_lib)?;

    // crates/game-logic-dylib
    write_file(
        &dir.join("crates/game-logic-dylib/Cargo.toml"),
        r#"[package]
name = "game-logic-dylib"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lints.rust]
unsafe_code = "deny"

[lib]
crate-type = ["cdylib"]

[dependencies]
game-logic = { path = "../game-logic" }
mycelium-loader = { workspace = true, features = ["dev-hot"] }
"#,
    )?;
    write_file(
        &dir.join("crates/game-logic-dylib/src/lib.rs"),
        "//! Hot-reloadable cdylib wrapper (`HOT-1`).\nmycelium_loader::export_dylib_entry!(game_logic);\n",
    )?;

    // shells/client
    let client_features = if opts.mode_2d {
        "default = [\"client\"]"
    } else {
        "default = [\"client\", \"render-3d\"]"
    };
    let client_cargo = format!(
        r#"[package]
name = "client"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lints]
workspace = true

[features]
{client_features}
client = ["mycelium-engine/client"]
render-3d = ["mycelium-engine/render-3d"]
dev = ["mycelium-engine/dev"]
dev-hot = ["dev", "mycelium-engine/dev-hot"]

[dependencies]
game-logic = {{ path = "../../crates/game-logic" }}
mycelium-engine.workspace = true
"#
    );
    write_file(&dir.join("shells/client/Cargo.toml"), &client_cargo)?;
    write_file(
        &dir.join("shells/client/src/main.rs"),
        &format!(
            r#"//! {pkg_slug} client shell (`standalone`, `client`, and `web` roles).

fn main() -> std::process::ExitCode {{
    mycelium_engine::run_client(game_logic::logic_vtable())
}}
"#
        ),
    )?;

    // shells/server
    write_file(
        &dir.join("shells/server/Cargo.toml"),
        r#"[package]
name = "server"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lints]
workspace = true

[features]
default = ["server"]
server = ["mycelium-engine/server"]
dev = ["mycelium-engine/dev"]
dev-hot = ["dev", "mycelium-engine/dev-hot"]

[dependencies]
game-logic = { path = "../../crates/game-logic" }
mycelium-engine.workspace = true
"#,
    )?;
    write_file(
        &dir.join("shells/server/src/main.rs"),
        &format!(
            r#"//! {pkg_slug} headless authoritative server shell (`server` role).

fn main() -> std::process::ExitCode {{
    mycelium_engine::run_server(game_logic::logic_vtable())
}}
"#
        ),
    )?;

    // shells/dev
    write_file(
        &dir.join("shells/dev/Cargo.toml"),
        r#"[package]
name = "dev"
version.workspace = true
edition.workspace = true
license.workspace = true
publish.workspace = true

[lints]
workspace = true

[dependencies]
mycelium-dev.workspace = true
"#,
    )?;
    write_file(
        &dir.join("shells/dev/src/main.rs"),
        r#"//! Version-pinned dev host runner (`PROJ-1`).

fn main() -> std::process::ExitCode {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    let args: Vec<_> = std::env::args().skip(1).collect();
    match mycelium_dev::run_dev_session(root, &args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mycelium-dev: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}
"#,
    )?;

    // Content directories
    write_file(
        &dir.join("world/prefabs/sample.prefab.ron"),
        "(\n    slug: \"sample_actor\",\n    components: {\n        \"sample_actor\": (speed: 5.0, active: true),\n    },\n)\n",
    )?;
    write_file(
        &dir.join("world/regions/start.region.ron"),
        "(\n    slug: \"start\",\n    stamps: [\n        (\n            key: \"spawn_sample\",\n            priority: 0,\n            shape: Box3d(\n                center: (16.0, 0.0, 16.0),\n                half_extents: (4.0, 2.0, 4.0),\n            ),\n            op: SpawnPrefab(\n                prefab: \"sample_actor\",\n            ),\n        ),\n    ],\n)\n",
    )?;
    write_file(&dir.join("world/tuning/.gitkeep"), "")?;
    write_file(&dir.join("shaders/.gitkeep"), "")?;
    write_file(&dir.join("assets/.gitkeep"), "")?;
    write_file(&dir.join("tapes/.gitkeep"), "")?;

    Ok(())
}

const GAME_LOGIC_3D_RS: &str = r#"//! Pure safe Rust gameplay logic (`D-1`, `ARCH-2`).

use mycelium_api::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "sample_actor", replicated)]
#[repr(C)]
pub struct SampleActor {
    #[tune(min = 0.0, max = 50.0, step = 0.5, unit = "m/s")]
    pub speed: f32,
    pub active: bool,
}

fn sample_tick(_ctx: &mut SystemCtx<'_>) {}

fn sample_probe(_ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
    if tick >= 10 {
        Some(ProbeOutcome {
            passed: true,
            ticks_run: tick,
            message: "3D sample probe passed".to_string(),
            metrics: serde_json::json!({ "ticks": tick }),
        })
    } else {
        None
    }
}

export_game!(
    components: [SampleActor],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("sample_tick", sample_tick)],
    procgen: [],
    probes: [ProbeDescriptor {
        slug: "sample_probe",
        description: "Baseline deterministic 3D smoke probe.",
        step_bot: sample_probe,
    }],
);
"#;

const GAME_LOGIC_2D_RS: &str = r#"//! Pure safe Rust 2D gameplay logic (`D-1`, `ARCH-2`).

use mycelium_api::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "sample_actor_2d", replicated)]
#[repr(C)]
pub struct SampleActor2d {
    #[tune(min = 0.0, max = 500.0, step = 5.0, unit = "px/s")]
    pub speed: f32,
    pub active: bool,
}

fn sample_tick_2d(_ctx: &mut SystemCtx<'_>) {}

fn sample_probe_2d(_ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
    if tick >= 10 {
        Some(ProbeOutcome {
            passed: true,
            ticks_run: tick,
            message: "2D sample probe passed".to_string(),
            metrics: serde_json::json!({ "ticks": tick }),
        })
    } else {
        None
    }
}

export_game!(
    components: [SampleActor2d],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("sample_tick_2d", sample_tick_2d)],
    procgen: [],
    probes: [ProbeDescriptor {
        slug: "sample_probe_2d",
        description: "Baseline deterministic 2D smoke probe.",
        step_bot: sample_probe_2d,
    }],
);
"#;

fn format_engine_workspace_deps(engine_path: Option<&Path>) -> Result<String, String> {
    let crates = [
        "mycelium-schema",
        "mycelium-api",
        "mycelium-world",
        "mycelium-sim",
        "mycelium-render",
        "mycelium-director",
        "mycelium-loader",
        "mycelium-protocol",
        "mycelium-engine",
        "mycelium-dev",
    ];
    let mut lines = Vec::with_capacity(crates.len());
    if let Some(path) = engine_path {
        let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        for c in crates {
            let crate_dir = abs.join("crates").join(c);
            lines.push(format!("{c} = {{ path = \"{}\" }}", crate_dir.display()));
        }
    } else {
        for c in crates {
            lines.push(format!(
                "{c} = {{ git = \"https://github.com/stevepryde/mycelium-engine.git\" }}"
            ));
        }
    }
    Ok(lines.join("\n"))
}

fn write_file(path: &Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| format!("writing {}: {e}", path.display()))
}

fn sanitize_crate_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == '_' {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() || trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("game-{trimmed}")
    } else {
        trimmed
    }
}

fn title_from_slug(raw: &str) -> String {
    let words: Vec<String> = raw
        .split(['-', '_', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Mycelium Game".to_string()
    } else {
        words.join(" ")
    }
}
