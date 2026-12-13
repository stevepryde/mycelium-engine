//! Mycelium Engine facade crate (`mycelium-engine`, `ARCH-6`, `ARCH-7`, `D-27`).

#[cfg(all(target_arch = "wasm32", feature = "client"))]
pub mod browser;
#[cfg(feature = "dev")]
pub mod control;
#[cfg(feature = "dev")]
mod history;
pub mod net_bundle;
pub mod runtime;
#[cfg(feature = "dev")]
pub mod tools;
#[cfg(feature = "dev")]
pub mod tools_media;
#[cfg(feature = "dev")]
pub mod tools_qa;
#[cfg(feature = "dev")]
pub mod tools_sim;
#[cfg(feature = "dev")]
pub mod watchpoint;
#[cfg(feature = "client")]
pub mod window_app;

#[cfg(feature = "dev")]
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

pub use mycelium_api::{LogicVTable, SimRole};
#[cfg(feature = "dev")]
pub use mycelium_director;
pub use mycelium_ecs::{MigrationReport, StepOutcome, World};
#[cfg(feature = "client")]
pub use mycelium_render;
pub use mycelium_sim;
pub use mycelium_world;
pub use runtime::{
    EngineRuntime, LogicHolder, RecordedAimSample, RecordedInputEdge, RuntimeManifest,
};
#[cfg(all(feature = "client", feature = "dev"))]
pub use window_app::DirectorWindowHarness;

/// Entry point invoked by a game's `shells/client/src/main.rs` (`standalone`, `client`, and `web` roles).
pub fn run_client(vtable: &'static LogicVTable) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has_connect_flag = parse_str_flag(&args, "--connect").is_some();
    #[cfg(target_arch = "wasm32")]
    let browser_has_connect = has_connect_flag || net_bundle::browser_url_has_connect();
    #[cfg(not(target_arch = "wasm32"))]
    let browser_has_connect = has_connect_flag;

    let role = if browser_has_connect {
        SimRole::Client
    } else {
        SimRole::Standalone
    };
    match run_with_args(vtable, role, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mycelium-engine ({role:?}): {err}");
            ExitCode::FAILURE
        }
    }
}

/// Entry point invoked by a game's `shells/server/src/main.rs` (`server` role, zero `wgpu`/`winit`).
pub fn run_server(vtable: &'static LogicVTable) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run_with_args(vtable, SimRole::Server, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mycelium-engine (Server): {err}");
            ExitCode::FAILURE
        }
    }
}

/// Run the engine runtime according to CLI flags and `MYCELIUM_CONTROL_URL` supervision.
pub fn run_with_args(
    vtable: &'static LogicVTable,
    role: SimRole,
    args: &[String],
) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    console_error_panic_hook::set_once();

    let project_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let max_ticks = parse_ticks_flag(args);
    let smoke_only = args.iter().any(|a| a == "--smoke");
    let cli_batch_mode = args.iter().any(|a| {
        a == "--audit" || a == "--replay-tapes" || a.starts_with("--replay-tapes=")
    });
    let force_headless = role == SimRole::Server
        || max_ticks.is_some()
        || cli_batch_mode
        || args.iter().any(|a| a == "--headless")
        || std::env::var("MYCELIUM_HEADLESS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    #[cfg(all(target_arch = "wasm32", feature = "client"))]
    if !smoke_only && !force_headless && web_sys::window().is_some() {
        browser::spawn_browser_client(vtable, role, args.to_vec());
        return Ok(());
    }

    #[cfg(feature = "dev")]
    if let Some(filter) = parse_replay_tapes_flag(args) {
        let _ = run_cli_replay_tapes(vtable, &project_root, filter)?;
        return Ok(());
    }

    let mut runtime = EngineRuntime::new(vtable, role, project_root)?;
    if smoke_only {
        let _ = runtime.step_once();
        return Ok(());
    }

    #[cfg(feature = "dev")]
    if args.iter().any(|a| a == "--audit") {
        let report = run_cli_audit(&mut runtime, args)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string())
        );
        if report.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            let count = report
                .get("finding_count")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1);
            return Err(format!("audit failed with {count} finding(s)"));
        }
        return Ok(());
    }

    #[cfg(not(target_arch = "wasm32"))]
    if role == SimRole::Server {
        let listen_addr: Option<std::net::SocketAddr> = match parse_str_flag(args, "--listen") {
            Some(raw) => Some(
                raw.parse()
                    .map_err(|e| format!("invalid `--listen` address `{raw}`: {e}"))?,
            ),
            None => match parse_str_flag(args, "--port") {
                Some(port_raw) => {
                    let port: u16 = port_raw
                        .parse()
                        .map_err(|e| format!("invalid `--port` `{port_raw}`: {e}"))?;
                    Some(std::net::SocketAddr::from(([0, 0, 0, 0], port)))
                }
                None => None,
            },
        };
        if let Some(udp_addr) = listen_addr {
            let ws_addr: std::net::SocketAddr = match parse_str_flag(args, "--ws-listen") {
                Some(ws_raw) => ws_raw
                    .parse()
                    .map_err(|e| format!("invalid `--ws-listen` address `{ws_raw}`: {e}"))?,
                None => std::net::SocketAddr::new(udp_addr.ip(), udp_addr.port().saturating_add(1)),
            };
            let _ = runtime.bind_dual_net_server(udp_addr, ws_addr, [0x4D; 32])?;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    if role == SimRole::Client
        && let Some(endpoint) = parse_str_flag(args, "--connect")
    {
        let player_name = parse_str_flag(args, "--name").unwrap_or("player");
        runtime.connect_net_client(endpoint, player_name)?;
    }

    #[cfg(target_arch = "wasm32")]
    if role == SimRole::Client {
        let _ = runtime.detect_and_connect_browser_ws(
            parse_str_flag(args, "--connect"),
            parse_str_flag(args, "--name"),
        )?;
    }

    #[cfg(feature = "dev")]
    let control =
        control::ControlClient::connect_from_env(role_name(role), &runtime.manifest.title)?;

    #[cfg(feature = "client")]
    {
        #[cfg(target_arch = "wasm32")]
        let has_window = web_sys::window().is_some();
        #[cfg(not(target_arch = "wasm32"))]
        let has_window = true;

        if !force_headless && has_window {
            let win_cfg = mycelium_render::WindowConfig {
                title: runtime.manifest.title.clone(),
                width: runtime.manifest.canvas.0.max(320),
                height: runtime.manifest.canvas.1.max(240),
                vsync: true,
                chunk_size: runtime.world_manager.chunk_size,
                resizable: true,
            };
            let app = window_app::ClientWindowApp::new(
                runtime,
                #[cfg(feature = "dev")]
                control,
            );
            return mycelium_render::run_window(win_cfg, app);
        }
    }

    #[cfg(not(feature = "client"))]
    let _ = force_headless;

    #[cfg(not(target_arch = "wasm32"))]
    {
        let step_dur = runtime.sim.clock.fixed_step();
        let mut last = web_time::Instant::now();

        loop {
            #[cfg(feature = "dev")]
            if let Some(ref client) = control {
                match runtime.poll_control(client) {
                    control::ControlDirective::Continue => {}
                    control::ControlDirective::Restart | control::ControlDirective::Shutdown => {
                        return Ok(());
                    }
                }
            }

            let now = web_time::Instant::now();
            let elapsed = now.saturating_duration_since(last);
            last = now;

            let scale = if runtime.time_scale.is_finite() {
                runtime.time_scale.clamp(0.05, 20.0)
            } else {
                1.0
            };
            runtime.sim.clock.begin_frame(elapsed.mul_f32(scale));
            while runtime.sim.clock.step() {
                if !runtime.paused {
                    let outcome = runtime.step_once();
                    #[cfg(feature = "dev")]
                    if let StepOutcome::Panicked {
                        system_slug,
                        message,
                    } = outcome
                        && let Some(ref client) = control
                    {
                        client.send(mycelium_protocol::GameMessage::SystemPanicked {
                            tick: runtime.world.tick(),
                            system_slug,
                            message,
                            rolled_back: true,
                        });
                    }
                    #[cfg(not(feature = "dev"))]
                    let _ = outcome;
                }
                if let Some(limit) = max_ticks
                    && runtime.world.tick() >= limit
                {
                    return Ok(());
                }
            }
            runtime.sim.clock.finish();

            std::thread::sleep(Duration::from_millis(2).min(step_dur / 4));
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        #[cfg(feature = "dev")]
        let _ = &control;
        let ticks = max_ticks.unwrap_or(1);
        for _ in 0..ticks {
            let _ = runtime.step_once();
        }
        Ok(())
    }
}

/// Run headless CLI `--audit` (`--region <slug>` or `--chunks <x0,y0,z0..x1,y1,z1>`) against `runtime` (`PROJ-2`, `AGT-8`).
#[cfg(feature = "dev")]
pub fn run_cli_audit(
    runtime: &mut EngineRuntime,
    args: &[String],
) -> Result<serde_json::Value, String> {
    use mycelium_protocol::{ToolContent, ToolOutcome};
    use mycelium_schema::ChunkCoord;

    let (min_chunk, max_chunk) = if let Some(raw_chunks) = parse_str_flag(args, "--chunks") {
        parse_chunk_box_spec(raw_chunks)?
    } else if let Some(region_slug) = parse_str_flag(args, "--region") {
        let loaded = runtime
            .world_manager
            .regions
            .get(region_slug)
            .ok_or_else(|| format!("unknown region `{region_slug}`"))?;
        if loaded.stamp_ranges.is_empty() {
            (ChunkCoord::ZERO, ChunkCoord::ZERO)
        } else {
            let mut min_c = loaded.stamp_ranges[0].min;
            let mut max_c = loaded.stamp_ranges[0].max;
            for range in &loaded.stamp_ranges[1..] {
                min_c.x = min_c.x.min(range.min.x);
                min_c.y = min_c.y.min(range.min.y);
                min_c.z = min_c.z.min(range.min.z);
                max_c.x = max_c.x.max(range.max.x);
                max_c.y = max_c.y.max(range.max.y);
                max_c.z = max_c.z.max(range.max.z);
            }
            (min_c, max_c)
        }
    } else {
        let r = runtime.manifest.sim_radius.max(0);
        (ChunkCoord::new(-r, 0, -r), ChunkCoord::new(r, 0, r))
    };

    runtime.deterministic_sync_streaming = true;
    for cy in min_chunk.y..=max_chunk.y {
        for cz in min_chunk.z..=max_chunk.z {
            for cx in min_chunk.x..=max_chunk.x {
                let coord = ChunkCoord::new(cx, cy, cz);
                if runtime.world_manager.chunk_state(coord) == mycelium_world::ChunkState::Unloaded
                {
                    runtime.world_manager.queue_chunk(coord);
                    runtime
                        .world_manager
                        .flush_all_pending_for_tests(&mut runtime.world);
                }
            }
        }
    }

    // Step 2 ticks so deferred PreSim level initialization on tick 1 feeds player/camera spawn on tick 2.
    for _ in 0..2 {
        let _ = runtime.step_once();
    }

    let audit_args = serde_json::json!({
        "bounds": {
            "chunks": [
                [min_chunk.x, min_chunk.y, min_chunk.z],
                [max_chunk.x, max_chunk.y, max_chunk.z]
            ]
        }
    });
    match runtime.handle_tool("audit_region", &audit_args) {
        ToolOutcome::Ok { content } => {
            let text = content
                .into_iter()
                .find_map(|c| match c {
                    ToolContent::Text { text } => Some(text),
                    _ => None,
                })
                .ok_or_else(|| "audit_region returned empty response".to_string())?;
            serde_json::from_str(&text).map_err(|e| format!("parsing audit_region JSON: {e}"))
        }
        ToolOutcome::Error { message } => Err(message),
        ToolOutcome::NotImplemented => Err("audit_region is not implemented".into()),
    }
}

/// Discover and deterministically replay all `tapes/**/*.tape.ron` under `project_root` matching `filter` (`PROJ-2`, `AGT-12`).
#[cfg(feature = "dev")]
pub fn run_cli_replay_tapes(
    vtable: &'static LogicVTable,
    project_root: &Path,
    filter: Option<&str>,
) -> Result<usize, String> {
    let tapes_dir = project_root.join("tapes");
    let mut tape_files = Vec::new();
    collect_tape_files(&tapes_dir, &mut tape_files)?;
    tape_files.sort();

    if let Some(f) = filter.filter(|s| !s.is_empty()) {
        tape_files.retain(|p| p.to_string_lossy().contains(f));
    }

    let mut verified_tapes = 0usize;
    let mut failures = Vec::new();
    for path in tape_files {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                failures.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let tape = match mycelium_protocol::ReplayTape::from_ron_str(&text) {
            Ok(t) => t,
            Err(e) => {
                failures.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        match tools_sim::replay_tape_in_project(&tape, vtable, project_root, true) {
            Ok(report) => {
                let ticks = report
                    .get("ticks_replayed")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(tape.total_ticks);
                let cps = report
                    .get("checkpoints_verified")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                println!("ok: tape {} ({ticks} ticks, {cps} checkpoints verified)", tape.name);
                verified_tapes += 1;
            }
            Err(err) => {
                failures.push(format!("{}: {err}", path.display()));
            }
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "{} tape(s) failed:\n  {}",
            failures.len(),
            failures.join("\n  ")
        ));
    }
    Ok(verified_tapes)
}

#[cfg(feature = "dev")]
fn parse_replay_tapes_flag(args: &[String]) -> Option<Option<&str>> {
    for (idx, arg) in args.iter().enumerate() {
        if let Some(val) = arg.strip_prefix("--replay-tapes=") {
            return Some((!val.is_empty()).then_some(val));
        }
        if arg == "--replay-tapes" {
            let filter = args
                .get(idx + 1)
                .map(String::as_str)
                .filter(|next| !next.starts_with("--"));
            return Some(filter);
        }
    }
    None
}

#[cfg(feature = "dev")]
fn parse_chunk_box_spec(
    spec: &str,
) -> Result<(mycelium_schema::ChunkCoord, mycelium_schema::ChunkCoord), String> {
    let parse_coord = |s: &str| -> Result<mycelium_schema::ChunkCoord, String> {
        let parts: Vec<&str> = s.trim().split(',').collect();
        if parts.len() != 3 {
            return Err(format!("invalid chunk coordinate `{s}` (expected `x,y,z`)"));
        }
        let x: i32 = parts[0]
            .trim()
            .parse()
            .map_err(|_| format!("invalid chunk x in `{s}`"))?;
        let y: i32 = parts[1]
            .trim()
            .parse()
            .map_err(|_| format!("invalid chunk y in `{s}`"))?;
        let z: i32 = parts[2]
            .trim()
            .parse()
            .map_err(|_| format!("invalid chunk z in `{s}`"))?;
        Ok(mycelium_schema::ChunkCoord::new(x, y, z))
    };

    if let Some((a_str, b_str)) = spec.split_once("..") {
        let b_clean = b_str.trim_start_matches('=');
        let a = parse_coord(a_str)?;
        let b = parse_coord(b_clean)?;
        Ok((
            mycelium_schema::ChunkCoord::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z)),
            mycelium_schema::ChunkCoord::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z)),
        ))
    } else {
        let c = parse_coord(spec)?;
        Ok((c, c))
    }
}

#[cfg(feature = "dev")]
fn collect_tape_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_tape_files(&path, out)?;
        } else if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".tape.ron"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn parse_ticks_flag(args: &[String]) -> Option<u64> {
    parse_str_flag(args, "--ticks").and_then(|v| v.parse::<u64>().ok())
}

pub(crate) fn parse_str_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let prefix = format!("{flag}=");
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(val) = arg.strip_prefix(&prefix) {
            return Some(val);
        }
        if arg == flag {
            return iter.next().map(String::as_str);
        }
    }
    None
}

#[cfg(feature = "dev")]
pub(crate) const fn role_name(role: SimRole) -> &'static str {
    match role {
        SimRole::Standalone => "standalone",
        SimRole::Server => "server",
        SimRole::Client => "client",
    }
}
