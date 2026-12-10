//! Portable interactive `ClientWindowApp` bridging `WindowRunner`, `InputMapper`,
//! Director Mode, and fixed-step `EngineRuntime` across native and `wasm32` (`REN-13`, `ARCH-10`).

use std::time::Duration;

#[cfg(feature = "dev")]
use mycelium_ecs::StepOutcome;
#[cfg(feature = "dev")]
use winit::event::MouseButton;
use winit::event::{DeviceEvent, WindowEvent};
use winit::keyboard::PhysicalKey;

#[cfg(feature = "dev")]
use crate::control;
use crate::runtime::EngineRuntime;

/// Interactive `FrameCallback` hosting [`EngineRuntime`], [`mycelium_render::InputMapper`],
/// and optional dev Director Mode / control-channel supervision.
pub(crate) struct ClientWindowApp {
    runtime: EngineRuntime,
    input_mapper: mycelium_render::InputMapper,
    loaded_input_gen: u64,
    #[cfg(feature = "dev")]
    control: Option<control::ControlClient>,
    #[cfg(feature = "dev")]
    director: Option<mycelium_director::DirectorController>,
    #[cfg(feature = "dev")]
    director_rmb_held: bool,
    #[cfg(feature = "dev")]
    director_flycam_input: mycelium_director::FlycamInput,
}

impl ClientWindowApp {
    pub(crate) fn new(
        runtime: EngineRuntime,
        #[cfg(feature = "dev")] control: Option<control::ControlClient>,
    ) -> Self {
        let input_mapper =
            mycelium_render::InputMapper::new(&runtime.manifest.actions, runtime.manifest.input);
        let loaded_input_gen = runtime.input_config_generation;
        Self {
            runtime,
            input_mapper,
            loaded_input_gen,
            #[cfg(feature = "dev")]
            control,
            #[cfg(feature = "dev")]
            director: None,
            #[cfg(feature = "dev")]
            director_rmb_held: false,
            #[cfg(feature = "dev")]
            director_flycam_input: mycelium_director::FlycamInput::default(),
        }
    }
}

impl mycelium_render::FrameCallback for ClientWindowApp {
    fn on_init(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        self.runtime.configure_render_bridge(bridge);
        #[cfg(feature = "dev")]
        {
            let mut dir = mycelium_director::DirectorController::new(&mut bridge.assets_2d);
            dir.chunk_size = self.runtime.world_manager.chunk_size;
            dir.project_root = Some(self.runtime.project_root.clone());
            self.director = Some(dir);
        }
    }

    fn on_window_event(
        &mut self,
        _bridge: Option<&mut mycelium_render::RenderBridge>,
        event: &WindowEvent,
    ) {
        if let WindowEvent::Focused(false) = event {
            self.input_mapper.clear_transient_inputs();
            #[cfg(feature = "dev")]
            {
                self.director_rmb_held = false;
                self.director_flycam_input = mycelium_director::FlycamInput::default();
            }
            return;
        }

        #[cfg(feature = "dev")]
        if let Some(ref mut dir) = self.director {
            if let WindowEvent::KeyboardInput { event: key_ev, .. } = event
                && let PhysicalKey::Code(code) = key_ev.physical_key
            {
                let was_active = dir.active;
                if !key_ev.repeat && dir.handle_winit_key(code, key_ev.state.is_pressed()) {
                    if !was_active && dir.active {
                        self.input_mapper.clear_transient_inputs();
                    } else if was_active && !dir.active {
                        self.director_rmb_held = false;
                        self.director_flycam_input = mycelium_director::FlycamInput::default();
                    }
                    self.runtime.paused = dir.paused;
                    let synced = dir
                        .sync_focus_state(self.runtime.world.tick(), self.runtime.paused)
                        .clone();
                    self.runtime.director_focus = synced.clone();
                    if let Some(ref client) = self.control {
                        client.send(mycelium_protocol::GameMessage::DirectorFocus(synced));
                    }
                    return;
                }
                if dir.active {
                    update_director_flycam_key(
                        &mut self.director_flycam_input,
                        code,
                        key_ev.state.is_pressed(),
                    );
                    return;
                }
            }
            if dir.active {
                match event {
                    WindowEvent::MouseInput {
                        state,
                        button: MouseButton::Right,
                        ..
                    } => {
                        self.director_rmb_held = state.is_pressed();
                    }
                    WindowEvent::MouseWheel { delta, .. } => {
                        let steps = match delta {
                            winit::event::MouseScrollDelta::LineDelta(_, y) => *y,
                            winit::event::MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 32.0,
                        };
                        if steps.is_finite() {
                            self.director_flycam_input.scroll_steps += steps;
                        }
                    }
                    _ => {}
                }
                return;
            }
        }

        match event {
            WindowEvent::KeyboardInput { event: key_ev, .. } => {
                if let PhysicalKey::Code(code) = key_ev.physical_key {
                    if key_ev.state.is_pressed() && key_ev.repeat {
                        return;
                    }
                    self.input_mapper
                        .handle_key(code, key_ev.state.is_pressed());
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.input_mapper
                    .handle_mouse_button(*button, state.is_pressed());
            }
            _ => {}
        }
    }

    fn on_device_event(&mut self, event: &DeviceEvent, pointer_locked: bool) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            #[cfg(feature = "dev")]
            if self.is_director_active() {
                if self.director_rmb_held && dx.is_finite() && dy.is_finite() {
                    self.director_flycam_input.look_delta.x += *dx as f32;
                    self.director_flycam_input.look_delta.y += *dy as f32;
                }
                return;
            }

            if pointer_locked && !self.runtime.paused {
                self.input_mapper
                    .accumulate_mouse_motion(*dx as f32, *dy as f32);
            }
        }
    }

    fn wants_pointer_capture(&self) -> bool {
        !self.runtime.paused && self.runtime.world.pointer_capture_requested()
    }

    fn is_director_active(&self) -> bool {
        #[cfg(feature = "dev")]
        {
            self.director.as_ref().is_some_and(|d| d.active)
        }
        #[cfg(not(feature = "dev"))]
        {
            false
        }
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

        if self.loaded_input_gen != self.runtime.input_config_generation {
            self.input_mapper
                .reconfigure(&self.runtime.manifest.actions, self.runtime.manifest.input);
            self.loaded_input_gen = self.runtime.input_config_generation;
        }

        let director_active = self.is_director_active();

        #[cfg(feature = "dev")]
        if director_active && let Some(ref mut dir) = self.director {
            dir.flycam
                .step(&self.director_flycam_input, dt_seconds, dir.chunk_size);
            self.director_flycam_input.look_delta = glam::Vec2::ZERO;
            self.director_flycam_input.scroll_steps = 0.0;
            let synced = dir
                .sync_focus_state(self.runtime.world.tick(), self.runtime.paused)
                .clone();
            self.runtime.director_focus = synced;
        }

        self.input_mapper
            .poll_gamepads(!director_active && !self.runtime.paused);

        let elapsed = Duration::from_secs_f32(dt_seconds.max(0.0));
        self.runtime.sim.clock.begin_frame(elapsed);
        while self.runtime.sim.clock.step() {
            if !self.runtime.paused {
                let pid = self.runtime.local_player_id();
                let fixed_dt = mycelium_api::WorldHost::fixed_dt(&self.runtime.world);
                let mut next_aim: Option<(f32, f32)> = None;
                self.input_mapper.sample_tick(
                    fixed_dt,
                    !director_active,
                    |action, held, val| {
                        self.runtime.set_player_action(pid, action, held, val);
                    },
                    |yaw, pitch| {
                        next_aim = Some((yaw, pitch));
                    },
                );
                if let Some((yaw, pitch)) = next_aim {
                    self.runtime.set_player_aim(pid, yaw, pitch);
                }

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

#[cfg(feature = "dev")]
fn update_director_flycam_key(
    input: &mut mycelium_director::FlycamInput,
    code: winit::keyboard::KeyCode,
    pressed: bool,
) {
    use winit::keyboard::KeyCode;
    match code {
        KeyCode::KeyW | KeyCode::ArrowUp => input.forward = pressed,
        KeyCode::KeyS | KeyCode::ArrowDown => input.back = pressed,
        KeyCode::KeyA | KeyCode::ArrowLeft => input.left = pressed,
        KeyCode::KeyD | KeyCode::ArrowRight => input.right = pressed,
        KeyCode::KeyE => input.up = pressed,
        KeyCode::KeyQ => input.down = pressed,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => input.boost = pressed,
        _ => {}
    }
}
