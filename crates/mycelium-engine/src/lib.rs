//! Mycelium Engine facade crate (`mycelium-engine`, `ARCH-6`, `ARCH-7`, `D-27`).

#[cfg(all(target_arch = "wasm32", feature = "client"))]
pub mod browser;
#[cfg(feature = "dev")]
pub mod control;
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
mod window_app;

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
    let force_headless = role == SimRole::Server
        || max_ticks.is_some()
        || args.iter().any(|a| a == "--headless")
        || std::env::var("MYCELIUM_HEADLESS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    #[cfg(all(target_arch = "wasm32", feature = "client"))]
    if !smoke_only && !force_headless && web_sys::window().is_some() {
        browser::spawn_browser_client(vtable, role, args.to_vec());
        return Ok(());
    }

    let mut runtime = EngineRuntime::new(vtable, role, project_root)?;
    if smoke_only {
        let _ = runtime.step_once();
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

            runtime.sim.clock.begin_frame(elapsed);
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
