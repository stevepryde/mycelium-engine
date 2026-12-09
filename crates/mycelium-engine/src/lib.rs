//! Mycelium Engine facade crate (`mycelium-engine`, `ARCH-6`, `ARCH-7`, `D-27`).

#[cfg(feature = "dev")]
pub mod control;
pub mod runtime;
#[cfg(feature = "dev")]
pub mod tools;
#[cfg(feature = "dev")]
pub mod watchpoint;

use std::path::PathBuf;
use std::process::ExitCode;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

pub use mycelium_api::{LogicVTable, SimRole};
pub use mycelium_ecs::{MigrationReport, StepOutcome, World};
pub use runtime::{EngineRuntime, LogicHolder, RecordedInputEdge, RuntimeManifest};

/// Entry point invoked by a game's `shells/client/src/main.rs` (`standalone`, `client`, and `web` roles).
pub fn run_client(vtable: &'static LogicVTable) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let role = if args.iter().any(|a| a == "--connect") {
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
    let project_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let max_ticks = parse_ticks_flag(args);
    let smoke_only = args.iter().any(|a| a == "--smoke");

    let mut runtime = EngineRuntime::new(vtable, role, project_root)?;
    if smoke_only {
        let _ = runtime.step_once();
        return Ok(());
    }

    #[cfg(feature = "dev")]
    let control =
        control::ControlClient::connect_from_env(role_name(role), &runtime.manifest.title)?;

    #[cfg(not(target_arch = "wasm32"))]
    {
        let step_dur = runtime.clock.fixed_step();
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

            runtime.clock.begin_frame(elapsed);
            while runtime.clock.step() {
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
            runtime.clock.finish();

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
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--ticks" {
            return iter.next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    None
}

#[cfg(feature = "dev")]
const fn role_name(role: SimRole) -> &'static str {
    match role {
        SimRole::Standalone => "standalone",
        SimRole::Server => "server",
        SimRole::Client => "client",
    }
}
