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
    #[cfg(feature = "render-3d")]
    compile_jobs_override: Option<usize>,
    #[cfg(feature = "render-3d")]
    startup_gate_active: bool,
    #[cfg(feature = "render-3d")]
    startup_gate_frames: u32,
    #[cfg(target_arch = "wasm32")]
    dom_boot_overlay_hidden: bool,
    #[cfg(feature = "dev")]
    control: Option<control::ControlClient>,
    #[cfg(feature = "dev")]
    director: Option<mycelium_director::DirectorController>,
    #[cfg(feature = "dev")]
    director_rmb_held: bool,
    #[cfg(feature = "dev")]
    director_flycam_input: mycelium_director::FlycamInput,
    #[cfg(feature = "dev")]
    ui_input_state: mycelium_director::sgl_2d::ui::UiInput,
}

impl ClientWindowApp {
    pub(crate) fn new(
        runtime: EngineRuntime,
        #[cfg(feature = "dev")] control: Option<control::ControlClient>,
    ) -> Self {
        Self::new_with_compile_budget(
            runtime,
            None,
            #[cfg(feature = "dev")]
            control,
        )
    }

    pub(crate) fn new_with_compile_budget(
        runtime: EngineRuntime,
        compile_jobs_override: Option<usize>,
        #[cfg(feature = "dev")] control: Option<control::ControlClient>,
    ) -> Self {
        #[cfg(not(feature = "render-3d"))]
        let _ = compile_jobs_override;
        let input_mapper =
            mycelium_render::InputMapper::new(&runtime.manifest.actions, runtime.manifest.input);
        let loaded_input_gen = runtime.input_config_generation;
        Self {
            runtime,
            input_mapper,
            loaded_input_gen,
            #[cfg(feature = "render-3d")]
            compile_jobs_override,
            #[cfg(feature = "render-3d")]
            startup_gate_active: false,
            #[cfg(feature = "render-3d")]
            startup_gate_frames: 0,
            #[cfg(target_arch = "wasm32")]
            dom_boot_overlay_hidden: false,
            #[cfg(feature = "dev")]
            control,
            #[cfg(feature = "dev")]
            director: None,
            #[cfg(feature = "dev")]
            director_rmb_held: false,
            #[cfg(feature = "dev")]
            director_flycam_input: mycelium_director::FlycamInput::default(),
            #[cfg(feature = "dev")]
            ui_input_state: mycelium_director::sgl_2d::ui::UiInput::default(),
        }
    }
}

impl mycelium_render::FrameCallback for ClientWindowApp {
    fn on_init(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        self.runtime.configure_render_bridge(bridge);
        #[cfg(feature = "render-3d")]
        if let Some(jobs) = self.compile_jobs_override {
            bridge.precompiler.set_wasm_jobs_per_frame(jobs);
        }
        if self.runtime.world.tick() == 0 && !self.runtime.paused {
            let _ = self.runtime.step_once();
            #[cfg(feature = "render-3d")]
            {
                let _ = self.runtime.sync_chunks_to_render_bridge(bridge);
                bridge.extractor.mark_camera_cut();
            }
            #[cfg(not(feature = "render-3d"))]
            self.runtime.sync_dirty_assets_to_bridge(bridge);
        }
        #[cfg(feature = "render-3d")]
        if bridge.gate_on_compile {
            bridge
                .precompiler
                .request(mycelium_render::PrecompileMode::LoadingGate);
            self.startup_gate_active = true;
            self.startup_gate_frames = 0;
        }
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
        #[cfg_attr(not(feature = "dev"), allow(unused_mut))] mut bridge: Option<
            &mut mycelium_render::RenderBridge,
        >,
        event: &WindowEvent,
    ) {
        if let WindowEvent::Focused(false) = event {
            self.input_mapper.clear_transient_inputs();
            #[cfg(feature = "dev")]
            {
                self.director_rmb_held = false;
                self.director_flycam_input = mycelium_director::FlycamInput::default();
                self.ui_input_state = mycelium_director::sgl_2d::ui::UiInput::default();
                if let Some(ref mut dir) = self.director {
                    dir.ui.cancel_interactions();
                }
            }
            return;
        }

        if let WindowEvent::CursorMoved { position, .. } = event {
            let scale = bridge
                .as_deref()
                .map_or(1.0, |b| b.surface_logical_viewport().1)
                .max(0.25);
            let logical = glam::Vec2::new(position.x as f32 / scale, position.y as f32 / scale);
            self.runtime.world.set_cursor_position(logical);
            #[cfg(feature = "dev")]
            {
                self.ui_input_state.mouse_pos = logical;
            }
        }
        #[cfg(feature = "dev")]
        if let WindowEvent::ModifiersChanged(mods) = event {
            self.ui_input_state.shift = mods.state().shift_key();
        }

        #[cfg(feature = "dev")]
        if let Some(ref mut dir) = self.director {
            if let WindowEvent::KeyboardInput { event: key_ev, .. } = event
                && let PhysicalKey::Code(code) = key_ev.physical_key
            {
                let was_active = dir.active;
                let was_paused = self.runtime.paused;
                if !key_ev.repeat && dir.handle_winit_key(code, key_ev.state.is_pressed()) {
                    if !was_active && dir.active {
                        // Snap the detached flycam onto the live gameplay Camera3d so opening
                        // Director Mode never jumps to ChunkCoord::ZERO or unloads floor chunks.
                        if let Some((chunk, local_pos, rot, fov)) =
                            self.runtime.primary_gameplay_camera_pose()
                        {
                            let forward = (rot * glam::Vec3::NEG_Z)
                                .try_normalize()
                                .unwrap_or(glam::Vec3::NEG_Z);
                            dir.flycam.chunk = chunk;
                            dir.flycam.local_pos = local_pos;
                            dir.flycam.yaw_rad = (-forward.x).atan2(-forward.z);
                            dir.flycam.pitch_rad = forward.y.clamp(-0.999, 0.999).asin();
                            if fov.is_finite() && fov >= 10.0 {
                                dir.flycam.fov_y_degrees = fov;
                            }
                        }
                        self.input_mapper.clear_transient_inputs();
                        let pid = self.runtime.local_player_id();
                        self.input_mapper.clear_all_actions(|action, held, val| {
                            self.runtime.set_player_action(pid, action, held, val);
                        });
                        #[cfg(feature = "render-3d")]
                        if let Some(b) = bridge.as_deref_mut() {
                            b.extractor.mark_camera_cut();
                        }
                    } else if was_active && !dir.active {
                        self.director_rmb_held = false;
                        self.director_flycam_input = mycelium_director::FlycamInput::default();
                        self.ui_input_state.mouse_down = false;
                        self.ui_input_state.mouse_pressed = false;
                        self.ui_input_state.mouse_released = false;
                        self.input_mapper.force_resync();
                        #[cfg(feature = "render-3d")]
                        if let Some(b) = bridge.as_deref_mut() {
                            b.extractor.mark_camera_cut();
                        }
                    }
                    self.runtime.paused = dir.paused;
                    if was_paused && !self.runtime.paused {
                        self.input_mapper.force_resync();
                    }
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
                    let pressed = key_ev.state.is_pressed();
                    if pressed {
                        push_director_ui_key(
                            &mut self.ui_input_state,
                            code,
                            key_ev.text.as_deref(),
                            key_ev.repeat,
                        );
                    }
                    if !pressed || !dir.ui.keyboard_captured() {
                        update_director_flycam_key(&mut self.director_flycam_input, code, pressed);
                    }
                    return;
                }
            }
            if dir.active {
                match event {
                    WindowEvent::MouseInput {
                        state,
                        button: MouseButton::Left,
                        ..
                    } => {
                        if state.is_pressed() {
                            self.ui_input_state.mouse_pressed = true;
                            self.ui_input_state.mouse_down = true;
                        } else {
                            self.ui_input_state.mouse_released = true;
                            self.ui_input_state.mouse_down = false;
                        }
                    }
                    WindowEvent::MouseInput {
                        state,
                        button: MouseButton::Right,
                        ..
                    } => {
                        self.director_rmb_held = state.is_pressed();
                    }
                    WindowEvent::MouseWheel { delta, .. } => {
                        let (dx, dy) = match delta {
                            winit::event::MouseScrollDelta::LineDelta(x, y) => (*x, *y),
                            winit::event::MouseScrollDelta::PixelDelta(p) => {
                                ((p.x as f32) / 32.0, (p.y as f32) / 32.0)
                            }
                        };
                        if dx.is_finite() && dy.is_finite() {
                            self.ui_input_state.scroll += glam::Vec2::new(dx, dy);
                            if !dir.ui.pointer_captured() {
                                self.director_flycam_input.scroll_steps += dy;
                            }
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
        self.runtime
            .world
            .set_viewport_size(bridge.surface_logical_viewport().0);
        if dt_seconds.is_finite() && dt_seconds > 1e-4 {
            let sample_ms = (dt_seconds * 1000.0).clamp(0.1, 250.0);
            let prev = self.runtime.world.frame_time_ms();
            let smoothed = prev * 0.90 + sample_ms * 0.10;
            self.runtime.world.set_frame_time_ms(smoothed);
        }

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

        #[cfg(feature = "render-3d")]
        if self.startup_gate_active {
            if self.runtime.world.role() == mycelium_api::SimRole::Client {
                self.runtime.poll_net_during_loading(dt_seconds);
            }
            if self.runtime.streaming_enabled {
                self.runtime.pump_streaming_without_tick();
            }
            let _ = self.runtime.sync_chunks_to_render_bridge(bridge);

            const MAX_STARTUP_WAIT_FRAMES: u32 = 180;
            let chunks_settled = (self.runtime.world_manager.pending_chunk_count() == 0
                || self.startup_gate_frames >= MAX_STARTUP_WAIT_FRAMES)
                && bridge.chunks.pending_upload_count() == 0;
            let glbs_settled = bridge.glb_models.pending_async_count() == 0
                || self.startup_gate_frames >= MAX_STARTUP_WAIT_FRAMES;
            if !chunks_settled || !glbs_settled {
                bridge
                    .precompiler
                    .request(mycelium_render::PrecompileMode::LoadingGate);
            }

            let _ = bridge.render_surface_frame(&self.runtime.world, 1.0);
            #[cfg(target_arch = "wasm32")]
            if !self.dom_boot_overlay_hidden {
                crate::browser::hide_browser_boot_overlay();
                self.dom_boot_overlay_hidden = true;
            }
            self.startup_gate_frames = self.startup_gate_frames.saturating_add(1);
            if chunks_settled && glbs_settled && !bridge.precompiler.is_loading_gate_active() {
                self.startup_gate_active = false;
                bridge.extractor.mark_camera_cut();
            }
            return true;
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
        #[cfg(not(feature = "render-3d"))]
        self.runtime.sync_dirty_assets_to_bridge(bridge);

        #[cfg(feature = "dev")]
        if let Some(ref mut dir) = self.director {
            let mut ui_input = std::mem::take(&mut self.ui_input_state);
            self.ui_input_state.mouse_pos = ui_input.mouse_pos;
            self.ui_input_state.mouse_down = ui_input.mouse_down;
            self.ui_input_state.shift = ui_input.shift;
            ui_input.dt = dt_seconds.max(0.0);

            let compile_errors = {
                #[cfg(feature = "render-3d")]
                {
                    bridge.precompiler.progress().errors.len()
                }
                #[cfg(not(feature = "render-3d"))]
                {
                    0
                }
            };
            let status = mycelium_director::StatusBarFlags {
                paused: self.runtime.paused,
                rewound: dir.rewind.scrubbed_tick.is_some(),
                input_locked: false,
                compile_errors,
            };
            let was_paused = self.runtime.paused;
            let cs = self.runtime.world_manager.chunk_size;
            let world = &mut self.runtime.world;
            let rewind = &self.runtime.rewind;
            let sim = &mut self.runtime.sim;
            let wm = &mut self.runtime.world_manager;
            let mut reconstructed = false;
            bridge.prepare_director_overlay(|text, list, white, viewport| {
                reconstructed = dir.build_hud_with_step(
                    text,
                    list,
                    white,
                    &ui_input,
                    viewport,
                    status,
                    world,
                    rewind,
                    |w| {
                        wm.physics.sync_from_world(w);
                        wm.nav.sync_dynamic_blockers(w);
                        wm.hierarchy.update(w, cs);
                        let _ = sim.step_tick(w, wm, wm, false);
                    },
                );
            });
            if reconstructed {
                wm.physics.sync_from_world(world);
                wm.nav.sync_dynamic_blockers(world);
                wm.hierarchy.update(world, cs);
                self.input_mapper.force_resync();
                #[cfg(feature = "render-3d")]
                bridge.extractor.mark_camera_cut();
            }
            self.runtime.paused = dir.paused;
            if was_paused && !self.runtime.paused {
                self.input_mapper.force_resync();
            }
            let synced = dir
                .sync_focus_state(self.runtime.world.tick(), self.runtime.paused)
                .clone();
            if synced != self.runtime.director_focus {
                self.runtime.director_focus = synced.clone();
                if let Some(ref client) = self.control {
                    client.send(mycelium_protocol::GameMessage::DirectorFocus(synced));
                }
            }
            #[cfg(feature = "render-3d")]
            {
                bridge.director_camera_override = if dir.active {
                    let eye = dir.flycam.world_pos();
                    let look_at = eye.add_offset(dir.flycam.forward() * 10.0, dir.chunk_size);
                    Some(mycelium_render::AgentCameraPose {
                        eye,
                        look_at,
                        up: glam::Vec3::Y,
                        fov_y_degrees: dir.flycam.fov_y_degrees,
                        ..mycelium_render::AgentCameraPose::default()
                    })
                } else {
                    None
                };
            }
        }

        let alpha = if self.runtime.paused {
            1.0
        } else {
            self.runtime.sim.clock.alpha
        };
        let _ = bridge.render_surface_frame(&self.runtime.world, alpha);
        #[cfg(target_arch = "wasm32")]
        if !self.dom_boot_overlay_hidden {
            crate::browser::hide_browser_boot_overlay();
            self.dom_boot_overlay_hidden = true;
        }
        true
    }
}

#[cfg(feature = "dev")]
fn push_director_ui_key(
    ui: &mut mycelium_director::sgl_2d::ui::UiInput,
    code: winit::keyboard::KeyCode,
    text: Option<&str>,
    repeat: bool,
) {
    use mycelium_director::sgl_2d::ui::UiKey;
    use winit::keyboard::KeyCode;

    match code {
        KeyCode::Backspace => ui.backspace = true,
        KeyCode::Tab if !repeat && !ui.keys.contains(&UiKey::Tab) => ui.keys.push(UiKey::Tab),
        KeyCode::Enter | KeyCode::NumpadEnter if !repeat && !ui.keys.contains(&UiKey::Enter) => {
            ui.keys.push(UiKey::Enter);
        }
        KeyCode::Space if !repeat && !ui.keys.contains(&UiKey::Space) => {
            ui.keys.push(UiKey::Space);
        }
        KeyCode::Escape if !repeat && !ui.keys.contains(&UiKey::Escape) => {
            ui.keys.push(UiKey::Escape);
        }
        KeyCode::ArrowLeft => ui.keys.push(UiKey::Left),
        KeyCode::ArrowRight => ui.keys.push(UiKey::Right),
        KeyCode::Home => ui.keys.push(UiKey::Home),
        KeyCode::End => ui.keys.push(UiKey::End),
        KeyCode::Delete => ui.keys.push(UiKey::Delete),
        _ => {}
    }

    if let Some(s) = text {
        for ch in s.chars() {
            if !ch.is_control() {
                ui.chars.push(ch);
            }
        }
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
