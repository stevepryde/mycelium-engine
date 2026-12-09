//! Mycelium Engine facade crate (`mycelium-engine`, `ARCH-6`, `ARCH-7`, `D-27`).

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
pub use runtime::{EngineRuntime, LogicHolder, RecordedInputEdge, RuntimeManifest};

/// Entry point invoked by a game's `shells/client/src/main.rs` (`standalone`, `client`, and `web` roles).
pub fn run_client(vtable: &'static LogicVTable) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has_connect_flag = parse_str_flag(&args, "--connect").is_some();
    #[cfg(target_arch = "wasm32")]
    let browser_has_connect = has_connect_flag || browser_url_has_connect();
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
    let project_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let max_ticks = parse_ticks_flag(args);
    let smoke_only = args.iter().any(|a| a == "--smoke");
    let force_headless = role == SimRole::Server
        || max_ticks.is_some()
        || args.iter().any(|a| a == "--headless")
        || std::env::var("MYCELIUM_HEADLESS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let mut runtime = EngineRuntime::new(vtable, role, project_root)?;
    if smoke_only {
        let _ = runtime.step_once();
        return Ok(());
    }

    #[cfg(not(target_arch = "wasm32"))]
    if role == SimRole::Server
        && let Some(listen_raw) = parse_str_flag(args, "--listen")
    {
        let udp_addr: std::net::SocketAddr = listen_raw
            .parse()
            .map_err(|e| format!("invalid `--listen` address `{listen_raw}`: {e}"))?;
        let ws_addr: std::net::SocketAddr = match parse_str_flag(args, "--ws-listen") {
            Some(ws_raw) => ws_raw
                .parse()
                .map_err(|e| format!("invalid `--ws-listen` address `{ws_raw}`: {e}"))?,
            None => std::net::SocketAddr::new(udp_addr.ip(), udp_addr.port().saturating_add(1)),
        };
        let _ = runtime.bind_dual_net_server(udp_addr, ws_addr, [0x4D; 32])?;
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
        let _ = runtime.detect_and_connect_browser_ws(parse_str_flag(args, "--connect"))?;
    }

    #[cfg(feature = "dev")]
    let control =
        control::ControlClient::connect_from_env(role_name(role), &runtime.manifest.title)?;

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    if !force_headless {
        let win_cfg = mycelium_render::WindowConfig {
            title: runtime.manifest.title.clone(),
            width: runtime.manifest.canvas.0.max(320),
            height: runtime.manifest.canvas.1.max(240),
            vsync: true,
            chunk_size: runtime.world_manager.chunk_size,
            resizable: true,
        };
        let app = ClientWindowApp {
            runtime,
            #[cfg(feature = "dev")]
            control,
            #[cfg(feature = "dev")]
            director: None,
        };
        return mycelium_render::run_window(win_cfg, app);
    }

    #[cfg(not(all(feature = "client", not(target_arch = "wasm32"))))]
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

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
struct ClientWindowApp {
    runtime: EngineRuntime,
    #[cfg(feature = "dev")]
    control: Option<control::ControlClient>,
    #[cfg(feature = "dev")]
    director: Option<mycelium_director::DirectorController>,
}

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
impl mycelium_render::FrameCallback for ClientWindowApp {
    fn on_init(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        #[cfg(feature = "dev")]
        {
            let mut dir = mycelium_director::DirectorController::new(&mut bridge.assets_2d);
            dir.chunk_size = self.runtime.world_manager.chunk_size;
            dir.project_root = Some(self.runtime.project_root.clone());
            self.director = Some(dir);
        }
        #[cfg(not(feature = "dev"))]
        let _ = bridge;
    }

    fn on_window_event(
        &mut self,
        _bridge: Option<&mut mycelium_render::RenderBridge>,
        event: &winit::event::WindowEvent,
    ) {
        #[cfg(feature = "dev")]
        if let winit::event::WindowEvent::KeyboardInput { event: key_ev, .. } = event
            && let winit::keyboard::PhysicalKey::Code(code) = key_ev.physical_key
            && let Some(ref mut dir) = self.director
            && dir.handle_winit_key(code, key_ev.state.is_pressed())
        {
            self.runtime.paused = dir.paused;
            let synced = dir
                .sync_focus_state(self.runtime.world.tick(), self.runtime.paused)
                .clone();
            self.runtime.director_focus = synced.clone();
            if let Some(ref client) = self.control {
                client.send(mycelium_protocol::GameMessage::DirectorFocus(synced));
            }
        }
        #[cfg(not(feature = "dev"))]
        let _ = event;
    }

    fn on_frame(&mut self, bridge: &mut mycelium_render::RenderBridge, dt_seconds: f32) -> bool {
        #[cfg(feature = "dev")]
        if let Some(ref client) = self.control {
            match self.runtime.poll_control(client) {
                control::ControlDirective::Continue => {}
                control::ControlDirective::Restart | control::ControlDirective::Shutdown => {
                    return false;
                }
            }
        }

        let elapsed = Duration::from_secs_f32(dt_seconds.max(0.0));
        self.runtime.sim.clock.begin_frame(elapsed);
        while self.runtime.sim.clock.step() {
            if !self.runtime.paused {
                #[cfg(feature = "render-3d")]
                bridge.extractor.capture_previous_poses();
                let outcome = self.runtime.step_once();
                #[cfg(feature = "dev")]
                if let StepOutcome::Panicked {
                    system_slug,
                    message,
                } = outcome
                    && let Some(ref client) = self.control
                {
                    client.send(mycelium_protocol::GameMessage::SystemPanicked {
                        tick: self.runtime.world.tick(),
                        system_slug,
                        message,
                        rolled_back: true,
                    });
                }
                #[cfg(not(feature = "dev"))]
                let _ = outcome;
            }
        }
        self.runtime.sim.clock.finish();

        #[cfg(feature = "render-3d")]
        let _ = self.runtime.sync_chunks_to_render_bridge(bridge);

        let alpha = if self.runtime.paused {
            1.0
        } else {
            self.runtime.sim.clock.alpha
        };
        let _ = bridge.render_surface_frame(&self.runtime.world, alpha);
        true
    }
}

fn parse_ticks_flag(args: &[String]) -> Option<u64> {
    parse_str_flag(args, "--ticks").and_then(|v| v.parse::<u64>().ok())
}

fn parse_str_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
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

#[cfg(target_arch = "wasm32")]
fn browser_url_has_connect() -> bool {
    if let Some(win) = web_sys::window()
        && let Ok(search) = win.location().search()
        && search
            .trim_start_matches('?')
            .split('&')
            .any(|p| p.starts_with("connect=") && p.len() > "connect=".len())
    {
        return true;
    }
    js_sys::Reflect::get(&js_sys::global(), &"__MYCELIUM_CONNECT".into())
        .ok()
        .and_then(|v| v.as_string())
        .is_some_and(|s| !s.trim().is_empty())
}

#[cfg(feature = "dev")]
const fn role_name(role: SimRole) -> &'static str {
    match role {
        SimRole::Standalone => "standalone",
        SimRole::Server => "server",
        SimRole::Client => "client",
    }
}
