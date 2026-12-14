//! Portable interactive `ClientWindowApp` bridging `WindowRunner`, `InputMapper`,
//! Director Mode, and fixed-step `EngineRuntime` across native and `wasm32` (`REN-13`, `ARCH-10`, `DIR-1`..`DIR-7`).

use std::time::Duration;

#[cfg(feature = "dev")]
use mycelium_ecs::StepOutcome;
#[cfg(feature = "dev")]
use winit::event::MouseButton;
use winit::event::{DeviceEvent, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

#[cfg(feature = "dev")]
use crate::control;
use crate::runtime::EngineRuntime;

#[cfg(feature = "dev")]
mod annotations;
#[cfg(feature = "dev")]
mod capture;
#[cfg(feature = "dev")]
mod clipboard;
#[cfg(all(feature = "dev", target_arch = "wasm32"))]
mod web_annotations;

/// Interactive `FrameCallback` hosting [`EngineRuntime`], [`mycelium_render::InputMapper`],
/// and optional dev Director Mode / control-channel supervision.
pub(crate) struct ClientWindowApp {
    runtime: EngineRuntime,
    input_mapper: mycelium_render::InputMapper,
    loaded_input_gen: u64,
    #[cfg(feature = "render-3d")]
    compile_jobs_override: Option<usize>,
    #[cfg(feature = "render-3d")]
    loading_gate_active: bool,
    #[cfg(feature = "render-3d")]
    loading_gate_frames: u32,
    #[cfg(target_arch = "wasm32")]
    dom_boot_overlay_hidden: bool,
    #[cfg(feature = "dev")]
    control: Option<control::ControlClient>,
    #[cfg(feature = "dev")]
    director: Option<mycelium_director::DirectorController>,
    #[cfg(feature = "dev")]
    director_drag: Option<glam::Vec2>,
    #[cfg(feature = "dev")]
    ctrl_held: bool,
    // The last rendered hover ring identifies which hit a press can latch.
    #[cfg(feature = "dev")]
    director_preview_cursor: Option<glam::Vec2>,
    #[cfg(feature = "dev")]
    lmb_down_pos: Option<glam::Vec2>,
    #[cfg(feature = "dev")]
    lmb_down_hit: Option<mycelium_director::HoverTarget>,
    #[cfg(feature = "dev")]
    lmb_dragging_zone: bool,
    #[cfg(feature = "dev")]
    annotations: annotations::Session,
    #[cfg(all(feature = "dev", target_arch = "wasm32"))]
    web_annotations: web_annotations::WebAnnotations,
    #[cfg(feature = "dev")]
    synced_tuner_gen: u64,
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
        #[cfg(feature = "dev")]
        let synced_tuner_gen = runtime.tuner_sync_generation;
        Self {
            runtime,
            input_mapper,
            loaded_input_gen,
            #[cfg(feature = "render-3d")]
            compile_jobs_override,
            #[cfg(feature = "render-3d")]
            loading_gate_active: false,
            #[cfg(feature = "render-3d")]
            loading_gate_frames: 0,
            #[cfg(target_arch = "wasm32")]
            dom_boot_overlay_hidden: false,
            #[cfg(feature = "dev")]
            control,
            #[cfg(feature = "dev")]
            director: None,
            #[cfg(feature = "dev")]
            director_drag: None,
            #[cfg(feature = "dev")]
            ctrl_held: false,
            #[cfg(feature = "dev")]
            director_preview_cursor: None,
            #[cfg(feature = "dev")]
            lmb_down_pos: None,
            #[cfg(feature = "dev")]
            lmb_down_hit: None,
            #[cfg(feature = "dev")]
            lmb_dragging_zone: false,
            #[cfg(feature = "dev")]
            annotations: annotations::Session::default(),
            #[cfg(all(feature = "dev", target_arch = "wasm32"))]
            web_annotations: web_annotations::WebAnnotations::default(),
            #[cfg(feature = "dev")]
            synced_tuner_gen,
            #[cfg(feature = "dev")]
            director_flycam_input: mycelium_director::FlycamInput::default(),
            #[cfg(feature = "dev")]
            ui_input_state: mycelium_director::sgl_2d::ui::UiInput {
                mouse_pos: glam::Vec2::splat(-1.0),
                ..Default::default()
            },
        }
    }

    #[cfg(feature = "dev")]
    fn logical_viewport(&self, bridge: Option<&mycelium_render::RenderBridge>) -> glam::Vec2 {
        bridge.map_or_else(
            || self.runtime.world.viewport_size(),
            |b| b.surface_logical_viewport().0,
        )
    }

    #[cfg(feature = "dev")]
    fn sync_and_broadcast_director_focus(&mut self) {
        let Some(ref mut dir) = self.director else {
            return;
        };
        let synced = dir.sync_focus_state(self.runtime.world.tick(), self.runtime.paused);
        if synced != &self.runtime.director_focus {
            self.runtime.director_focus.clone_from(synced);
            if let Some(ref client) = self.control {
                client.send(mycelium_protocol::GameMessage::DirectorFocus(
                    synced.clone(),
                ));
            }
        }
    }

    #[cfg(feature = "dev")]
    fn refresh_director_hover(&mut self, viewport: glam::Vec2) {
        let Some(ref mut dir) = self.director else {
            return;
        };
        let mouse_pos = self.ui_input_state.mouse_pos;
        if !dir.active
            || self.director_drag.is_some()
            || !mouse_pos.cmpge(glam::Vec2::ZERO).all()
            || !mouse_pos.cmplt(viewport).all()
            || Self::pointer_over_director_panels(dir, mouse_pos, viewport)
        {
            dir.deixis.hovered = None;
            return;
        }
        if self.runtime.history_tick().is_none() {
            self.runtime
                .world_manager
                .physics
                .sync_from_world(&self.runtime.world);
        }
        #[cfg(feature = "render-3d")]
        {
            let cs = dir.chunk_size;
            let eye = dir.flycam.world_pos();
            let pose = mycelium_render::AgentCameraPose {
                eye,
                look_at: eye.add_offset(dir.flycam.forward() * 10.0, cs),
                up: glam::Vec3::Y,
                fov_y_degrees: dir.flycam.fov_y_degrees,
                ..mycelium_render::AgentCameraPose::default()
            };
            let vw = viewport.x.max(1.0).round() as u32;
            let vh = viewport.y.max(1.0).round() as u32;
            let px = (mouse_pos.x.floor().max(0.0) as u32).min(vw.saturating_sub(1));
            let py = (mouse_pos.y.floor().max(0.0) as u32).min(vh.saturating_sub(1));
            dir.deixis.hovered = mycelium_render::pick_pixel_with_world(
                px,
                py,
                vw,
                vh,
                &pose,
                self.runtime.viewed_manager(),
                self.runtime.viewed_world(),
            )
            .map(|p| mycelium_director::HoverTarget {
                distance: eye.delta_to(p.world_pos, cs).length(),
                from_gpu: false,
                entity: p.entity,
                position: p.world_pos,
                normal: p.normal,
                lineage: p.lineage,
                material: p.material,
            });
        }
        #[cfg(not(feature = "render-3d"))]
        dir.deixis.update_hover(
            &dir.flycam,
            mouse_pos,
            viewport,
            self.runtime.viewed_manager(),
            500.0,
            None,
        );
    }

    #[cfg(feature = "dev")]
    fn select_target(&mut self, mouse: glam::Vec2, hit: mycelium_director::HoverTarget) {
        let Some(dir) = &mut self.director else {
            return;
        };
        let world = self.runtime.viewed_world();
        if hit.entity.is_some_and(|e| !world.entities().is_alive(e)) {
            return;
        }
        let name = hit
            .entity
            .and_then(|id| world.entities().get(id))
            .and_then(|slot| world.arena().resolve_symbol(slot.name))
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                use mycelium_protocol::LineageInfo;
                match self.runtime.resolve_viewed_lineage_info(hit.lineage) {
                    LineageInfo::RegionStamp { stamp_key, .. } => stamp_key,
                    LineageInfo::Prefab { prefab_slug, .. } => prefab_slug,
                    LineageInfo::ProcGen { rule_tag, .. } => rule_tag,
                    LineageInfo::Dynamic => hit
                        .entity
                        .and_then(|id| EngineRuntime::mesh_path(world, id))
                        .and_then(|key| std::path::Path::new(key).file_stem())
                        .and_then(|stem| stem.to_str())
                        .map_or_else(
                            || {
                                if hit.material == "default" {
                                    String::new()
                                } else {
                                    hit.material.clone()
                                }
                            },
                            |name| name.replace(['_', '-'], " "),
                        ),
                }
            });
        dir.editor.select(hit, mouse, self.ui_input_state.shift);
        if dir.editor.selected.len() == 1 {
            dir.editor.target_label = name;
        }
        dir.deixis.selected_entity = dir.editor.selected.last().and_then(|h| h.entity);
        dir.ui.clear_focus();
        self.director_flycam_input = mycelium_director::FlycamInput::default();
        dir.paused = true;
        dir.rewind.playing = false;
        self.runtime.paused = true;
    }

    #[cfg(feature = "dev")]
    fn cursor_world_pos_or_ray(
        dir: &mycelium_director::DirectorController,
        cursor_px: glam::Vec2,
        viewport: glam::Vec2,
        wm: &mycelium_world::WorldManager,
        fallback_dist: f32,
    ) -> mycelium_api::WorldPos3d {
        use mycelium_api::SpatialQueryBackend as _;
        let (origin, ray_dir) = dir.flycam.unproject_cursor_ray(cursor_px, viewport);
        if let Some(hit) = wm.pick_ray3d(origin, ray_dir, 500.0, u32::MAX) {
            origin.add_offset(ray_dir * hit.distance, dir.chunk_size)
        } else {
            origin.add_offset(ray_dir * fallback_dist, dir.chunk_size)
        }
    }

    #[cfg(feature = "dev")]
    fn pointer_over_director_panels(
        dir: &mycelium_director::DirectorController,
        mouse_pos: glam::Vec2,
        viewport: glam::Vec2,
    ) -> bool {
        dir.hide_ui || dir.ui.pointer_captured() || dir.pointer_over_controls(mouse_pos, viewport)
    }

    #[cfg(feature = "dev")]
    fn teleport_local_avatar(&mut self, mut target: mycelium_api::WorldPos3d) {
        use mycelium_api::{Camera3d, Component, Mover3d, WorldHost, WorldTransform3d};

        let cs = self.runtime.world_manager.chunk_size;
        target.normalize(cs);

        let avatar = self
            .runtime
            .net_client
            .as_ref()
            .and_then(mycelium_sim::NetClient::avatar_entity)
            .filter(|&e| self.runtime.world.entities().is_alive(e))
            .or_else(|| crate::tools_qa::find_default_mover_actor(&self.runtime.world))
            .or_else(|| {
                let mut best: Option<(i32, mycelium_schema::EntityId)> = None;
                if let (Some(wt_id), Some(cam_id)) = (
                    self.runtime
                        .world
                        .components()
                        .id_by_slug(WorldTransform3d::SCHEMA.slug),
                    self.runtime
                        .world
                        .components()
                        .id_by_slug(Camera3d::SCHEMA.slug),
                ) {
                    self.runtime.world.for_each_read_pages(
                        &[wt_id, cam_id],
                        &[],
                        &mut |ids, cols| {
                            let cam_col = cols[1];
                            let cam_sz = core::mem::size_of::<Camera3d>();
                            for (i, &eid) in ids.iter().enumerate() {
                                let cam = Camera3d::read_component_bytes(
                                    &cam_col[i * cam_sz..(i + 1) * cam_sz],
                                );
                                if cam.active && best.is_none_or(|(p, _)| cam.priority > p) {
                                    best = Some((cam.priority, eid));
                                }
                            }
                        },
                    );
                }
                best.map(|(_, eid)| eid)
            });

        let Some(eid) = avatar else {
            return;
        };
        if let Some(mut wt) = self.runtime.world.get_component::<WorldTransform3d>(eid) {
            wt.chunk = target.chunk;
            wt.local_position = target.local;
            let _ = self.runtime.world.insert_component(eid, wt);
        }
        if let Some(mut mv) = self.runtime.world.get_component::<Mover3d>(eid) {
            mv.velocity = glam::Vec3::ZERO;
            let _ = self.runtime.world.insert_component(eid, mv);
        }
        self.runtime
            .world_manager
            .physics
            .sync_from_world(&self.runtime.world);
        self.runtime
            .world_manager
            .hierarchy
            .update(&self.runtime.world, cs);
    }

    fn handle_key_code(
        &mut self,
        #[cfg_attr(
            not(all(feature = "dev", feature = "render-3d")),
            allow(unused_variables)
        )]
        bridge: Option<&mut mycelium_render::RenderBridge>,
        code: KeyCode,
        pressed: bool,
        #[cfg_attr(not(feature = "dev"), allow(unused_variables))] text: Option<&str>,
        repeat: bool,
    ) {
        #[cfg(feature = "dev")]
        match code {
            KeyCode::ControlLeft
            | KeyCode::ControlRight
            | KeyCode::SuperLeft
            | KeyCode::SuperRight => {
                self.ctrl_held = pressed;
            }
            KeyCode::ShiftLeft | KeyCode::ShiftRight => {
                self.ui_input_state.shift = pressed;
            }
            _ => {}
        }

        #[cfg(feature = "dev")]
        if let Some(ref mut dir) = self.director {
            let was_active = dir.active;
            let was_paused = self.runtime.paused;
            if !was_active {
                dir.paused = was_paused;
            } else {
                if !pressed {
                    update_director_flycam_key(&mut self.director_flycam_input, code, false);
                    return;
                }
                if code == KeyCode::Escape && self.director_drag.take().is_some() {
                    return;
                }
                if !dir.hide_ui
                    && (code != KeyCode::Escape
                        || dir.review_tick.is_none()
                        || dir.editor.captures_keyboard())
                    && dir.editor.handle_key(
                        code,
                        text,
                        repeat,
                        self.ui_input_state.shift,
                        self.ctrl_held,
                    )
                {
                    self.director_flycam_input = mycelium_director::FlycamInput::default();
                    return;
                }
            }
            if !repeat && dir.handle_key(code, pressed, self.ui_input_state.shift) {
                if was_active != dir.active {
                    self.director_preview_cursor = None;
                }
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
                    self.annotations.refresh(dir, &self.runtime, true);
                    #[cfg(target_arch = "wasm32")]
                    self.annotations.bind(dir, &self.runtime, true);
                    self.input_mapper.clear_transient_inputs();
                    let pid = self.runtime.local_player_id();
                    self.input_mapper.clear_all_actions(|action, held, val| {
                        self.runtime.set_player_action(pid, action, held, val);
                    });
                    #[cfg(feature = "render-3d")]
                    if let Some(b) = bridge {
                        b.extractor.mark_camera_cut();
                    }
                } else if was_active && !dir.active {
                    let _ = self.runtime.inspect_history(None);
                    self.director_drag = None;
                    self.lmb_down_pos = None;
                    self.lmb_down_hit = None;
                    self.lmb_dragging_zone = false;
                    dir.deixis.hovered = None;
                    dir.deixis.cancel_zone_drag();
                    self.director_flycam_input = mycelium_director::FlycamInput::default();
                    self.ui_input_state.mouse_down = false;
                    self.ui_input_state.mouse_pressed = false;
                    self.ui_input_state.mouse_released = false;
                    self.input_mapper.force_resync();
                    #[cfg(feature = "render-3d")]
                    if let Some(b) = bridge {
                        b.clear_director_outline();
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
                if pressed {
                    push_director_ui_key(&mut self.ui_input_state, code, text, repeat);
                }
                if !dir.ui.has_focus() && !repeat {
                    update_director_flycam_key(&mut self.director_flycam_input, code, pressed);
                }
                return;
            }
        }

        if pressed && repeat {
            return;
        }
        self.input_mapper.handle_key(code, pressed);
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
        // Startup must plan against the real surface before the first render.
        // BackgroundWarm runs after rendering and cannot prevent a cold stall.
        if bridge.surface_physical_size().is_some() {
            bridge
                .precompiler
                .request(mycelium_render::PrecompileMode::LoadingGate);
            self.loading_gate_active = true;
            self.loading_gate_frames = 0;
        }
        #[cfg(feature = "dev")]
        {
            let mut dir = mycelium_director::DirectorController::new(&mut bridge.assets_2d);
            dir.chunk_size = self.runtime.world_manager.chunk_size;
            dir.project_root = Some(self.runtime.project_root.clone());
            dir.tick_hz = self.runtime.world.tick_hz();
            self.annotations.refresh(&mut dir, &self.runtime, true);
            dir.tuner = self.runtime.tuner_drawer.clone();
            self.synced_tuner_gen = self.runtime.tuner_sync_generation;
            self.director = Some(dir);
        }
    }

    fn on_window_event(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        event: &WindowEvent,
    ) {
        if let WindowEvent::Focused(false) = event {
            self.input_mapper.clear_transient_inputs();
            #[cfg(feature = "dev")]
            {
                self.director_drag = None;
                self.ctrl_held = false;
                self.director_preview_cursor = None;
                self.lmb_down_pos = None;
                self.lmb_down_hit = None;
                self.lmb_dragging_zone = false;
                self.director_flycam_input = mycelium_director::FlycamInput::default();
                self.ui_input_state = mycelium_director::sgl_2d::ui::UiInput {
                    mouse_pos: glam::Vec2::splat(-1.0),
                    ..Default::default()
                };
                if let Some(ref mut dir) = self.director {
                    dir.deixis.cancel_zone_drag();
                    dir.ui.cancel_interactions();
                }
            }
            return;
        }

        #[cfg(feature = "dev")]
        if let WindowEvent::CursorLeft { .. } = event
            && self.director_drag.is_none()
        {
            self.ui_input_state.mouse_pos = glam::Vec2::splat(-1.0);
            self.director_preview_cursor = None;
            self.director_drag = None;
            self.lmb_down_hit = None;
            return;
        }

        if let WindowEvent::CursorMoved { position, .. } = event {
            let scale = bridge
                .as_deref()
                .map_or(1.0, |b| b.surface_logical_viewport().1)
                .max(0.25);
            let logical = glam::Vec2::new(position.x as f32 / scale, position.y as f32 / scale);
            if !self.is_director_active() {
                self.runtime.world.set_cursor_position(logical);
            }
            #[cfg(feature = "dev")]
            {
                let previous = self.ui_input_state.mouse_pos;
                self.ui_input_state.mouse_pos = logical;
                let viewport = self.logical_viewport(bridge.as_deref());
                if self.is_director_active() {
                    if self.director_drag.is_some() {
                        // Locked motion arrives through DeviceEvent. The runner forwards
                        // absolute movement here only when the platform refused a grab.
                        let delta = (logical - previous) * scale;
                        let y = if self.runtime.manifest.input.invert_y {
                            -delta.y
                        } else {
                            delta.y
                        };
                        self.director_flycam_input.look_delta += glam::Vec2::new(delta.x, y);
                        return;
                    }
                    let ui_captured = self
                        .director
                        .as_ref()
                        .is_some_and(|d| d.ui.pointer_captured());
                    if ui_captured {
                        if self.lmb_dragging_zone
                            && let Some(ref mut dir) = self.director
                        {
                            dir.deixis.cancel_zone_drag();
                        }
                        self.lmb_down_pos = None;
                        self.lmb_down_hit = None;
                        self.lmb_dragging_zone = false;
                    } else if let Some(down_pos) = self.lmb_down_pos
                        && (logical - down_pos).length() >= 6.0
                    {
                        self.director_preview_cursor = None;
                        if !self.director.as_ref().is_some_and(|d| d.area_mode) {
                            self.lmb_down_hit = None;
                            self.lmb_down_pos = None;
                            return;
                        }
                        self.refresh_director_hover(viewport);
                        if let Some(ref mut dir) = self.director {
                            if !self.lmb_dragging_zone {
                                let anchor = Self::cursor_world_pos_or_ray(
                                    dir,
                                    down_pos,
                                    viewport,
                                    self.runtime.viewed_manager(),
                                    10.0,
                                );
                                dir.deixis.begin_zone_drag(anchor);
                                self.lmb_dragging_zone = true;
                            }
                            let curr = dir.deixis.hovered.as_ref().map_or_else(
                                || {
                                    Self::cursor_world_pos_or_ray(
                                        dir,
                                        logical,
                                        viewport,
                                        self.runtime.viewed_manager(),
                                        10.0,
                                    )
                                },
                                |h| h.position,
                            );
                            dir.deixis.update_zone_drag(curr);
                        }
                    }
                }
            }
            return;
        }

        #[cfg(feature = "dev")]
        if let WindowEvent::ModifiersChanged(mods) = event {
            self.ui_input_state.shift = mods.state().shift_key();
            self.ctrl_held = mods.state().control_key() || mods.state().super_key();
            return;
        }

        if let WindowEvent::KeyboardInput { event: key_ev, .. } = event {
            if let PhysicalKey::Code(code) = key_ev.physical_key {
                self.handle_key_code(
                    bridge,
                    code,
                    key_ev.state.is_pressed(),
                    key_ev.text.as_deref(),
                    key_ev.repeat,
                );
            }
            return;
        }

        #[cfg(feature = "dev")]
        if self.is_director_active() {
            match event {
                WindowEvent::MouseInput {
                    state,
                    button: MouseButton::Left,
                    ..
                } => {
                    let viewport = self.logical_viewport(bridge.as_deref());
                    let mouse_pos = self.ui_input_state.mouse_pos;
                    let ui_captured = self.director.as_ref().is_some_and(|d| {
                        Self::pointer_over_director_panels(d, mouse_pos, viewport)
                    });

                    if state.is_pressed() {
                        self.ui_input_state.mouse_pressed = true;
                        self.ui_input_state.mouse_down = true;
                        self.lmb_down_hit = None;
                        if ui_captured {
                            self.lmb_down_pos = None;
                            self.lmb_dragging_zone = false;
                        } else if self.director_drag.is_none() {
                            self.lmb_down_pos = Some(mouse_pos);
                            self.lmb_dragging_zone = false;
                            // Keep the target the user saw on press, even if the next frame
                            // moves the target or the cursor drifts slightly on release.
                            if self
                                .director_preview_cursor
                                .is_some_and(|cursor| cursor.distance(mouse_pos) <= 4.0)
                            {
                                self.lmb_down_hit = self
                                    .director
                                    .as_ref()
                                    .and_then(|dir| dir.deixis.hovered.clone());
                            }
                        }
                    } else {
                        self.ui_input_state.mouse_released = true;
                        self.ui_input_state.mouse_down = false;
                        let hit = self.lmb_down_hit.take();
                        if ui_captured {
                            self.lmb_down_pos = None;
                            self.lmb_dragging_zone = false;
                            if let Some(ref mut dir) = self.director {
                                dir.deixis.cancel_zone_drag();
                            }
                        } else if self.lmb_down_pos.take().is_some() {
                            if self.lmb_dragging_zone {
                                self.lmb_dragging_zone = false;
                                if let Some(dir) = &mut self.director
                                    && let Some(drag) = dir.deixis.active_zone_drag.take()
                                {
                                    let zone = drag.preview_zone(
                                        String::new(),
                                        dir.deixis.zone_shape_cylinder,
                                        dir.chunk_size,
                                    );
                                    dir.editor.select_zone(zone, mouse_pos);
                                    dir.area_mode = false;
                                    dir.paused = true;
                                    self.runtime.paused = true;
                                    dir.rewind.playing = false;
                                    self.director_flycam_input =
                                        mycelium_director::FlycamInput::default();
                                }
                            } else if let Some(hit) = hit {
                                self.select_target(mouse_pos, hit);
                            } else if let Some(dir) = &mut self.director {
                                dir.editor.cancel();
                                dir.deixis.selected_entity = None;
                            }
                            self.sync_and_broadcast_director_focus();
                        }
                    }
                }
                WindowEvent::MouseInput {
                    state,
                    button: MouseButton::Right,
                    ..
                } => {
                    if !state.is_pressed() {
                        self.director_drag = None;
                    } else {
                        let viewport = self.logical_viewport(bridge.as_deref());
                        let cursor = self.ui_input_state.mouse_pos;
                        if let Some(dir) = &mut self.director
                            && !dir.editor.has_draft()
                            && cursor.cmpge(glam::Vec2::ZERO).all()
                            && cursor.cmplt(viewport).all()
                            && (dir.hide_ui
                                || !Self::pointer_over_director_panels(dir, cursor, viewport))
                        {
                            dir.flycam.cancel_glide();
                            dir.deixis.cancel_zone_drag();
                            self.director_drag = Some(cursor);
                            self.director_preview_cursor = None;
                            self.lmb_down_pos = None;
                            self.lmb_down_hit = None;
                            self.lmb_dragging_zone = false;
                        }
                    }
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
                        let ui_captured = self
                            .director
                            .as_ref()
                            .is_some_and(|d| d.ui.pointer_captured());
                        if !ui_captured
                            && let Some(dir) = &mut self.director
                            && !dir.pointer_over_controls(
                                self.ui_input_state.mouse_pos,
                                self.runtime.world.viewport_size(),
                            )
                        {
                            self.director_flycam_input.scroll_steps += dy;
                            dir.flash_speed();
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        if let WindowEvent::MouseInput { state, button, .. } = event {
            self.input_mapper
                .handle_mouse_button(*button, state.is_pressed());
        }
    }

    fn on_device_event(&mut self, event: &DeviceEvent, pointer_locked: bool) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            #[cfg(feature = "dev")]
            if self.is_director_active() {
                if self.director_drag.is_some() && pointer_locked {
                    let dy = if self.runtime.manifest.input.invert_y {
                        -*dy
                    } else {
                        *dy
                    };
                    self.director_flycam_input.look_delta += glam::Vec2::new(*dx as f32, dy as f32);
                }
                return;
            }

            if pointer_locked && !self.runtime.paused && !self.runtime.world.gameplay_paused() {
                self.input_mapper
                    .accumulate_mouse_motion(*dx as f32, *dy as f32);
            }
        }
    }

    #[cfg(feature = "dev")]
    fn director_look_origin(&self) -> Option<glam::Vec2> {
        self.director_drag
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
        let viewport = bridge.surface_logical_viewport().0;
        self.runtime.world.set_viewport_size(viewport);
        if dt_seconds.is_finite() && dt_seconds > 1e-4 {
            let sample_ms = (dt_seconds * 1000.0).clamp(0.1, 250.0);
            let prev = self.runtime.world.frame_time_ms();
            let smoothed = prev * 0.90 + sample_ms * 0.10;
            self.runtime.world.set_frame_time_ms(smoothed);
        }

        #[cfg(feature = "dev")]
        if let Some(ref client) = self.control {
            match self.runtime.poll_control_with_bridge(client, Some(bridge)) {
                control::ControlDirective::Continue => {}
                control::ControlDirective::Restart => {
                    #[cfg(target_arch = "wasm32")]
                    {
                        self.web_annotations.reload_pending = true;
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    return false;
                }
                control::ControlDirective::Shutdown => return false,
            }
        }

        if self.loaded_input_gen != self.runtime.input_config_generation {
            self.input_mapper
                .reconfigure(&self.runtime.manifest.actions, self.runtime.manifest.input);
            self.loaded_input_gen = self.runtime.input_config_generation;
        }

        #[cfg(feature = "render-3d")]
        if self.loading_gate_active {
            if self.runtime.world.role() == mycelium_api::SimRole::Client {
                self.runtime.poll_net_during_loading(dt_seconds);
            }
            if self.runtime.streaming_enabled {
                self.runtime.pump_streaming_without_tick();
            }
            let _ = self.runtime.sync_chunks_to_render_bridge(bridge);

            const MAX_STARTUP_WAIT_FRAMES: u32 = 180;
            let rendered = bridge.render_loading_frame(
                &self.runtime.world,
                self.runtime.world_manager.pending_chunk_count() != 0,
                !self.runtime.world.scene_load_requested()
                    && self.loading_gate_frames >= MAX_STARTUP_WAIT_FRAMES,
            );
            #[cfg(target_arch = "wasm32")]
            if !self.dom_boot_overlay_hidden {
                crate::browser::hide_browser_boot_overlay();
                self.dom_boot_overlay_hidden = true;
            }
            self.loading_gate_frames = self.loading_gate_frames.saturating_add(1);
            if rendered.is_ok() && !bridge.precompiler.is_loading_gate_active() {
                self.loading_gate_active = false;
                bridge.extractor.mark_camera_cut();
            }
            return true;
        }

        #[cfg(all(feature = "dev", target_arch = "wasm32"))]
        {
            self.poll_web_annotations(dt_seconds);
            self.reload_when_saved();
        }
        let director_active = self.is_director_active();

        #[cfg(feature = "dev")]
        if director_active && let Some(ref mut dir) = self.director {
            if dir.agent_status != self.runtime.agent_status {
                dir.agent_status.clone_from(&self.runtime.agent_status);
            }
            dir.flycam.look_sensitivity = self.runtime.manifest.input.mouse_sensitivity;
            dir.flycam
                .step(&self.director_flycam_input, dt_seconds, dir.chunk_size);
            self.director_flycam_input.scroll_steps = 0.0;
            self.director_flycam_input.look_delta = glam::Vec2::ZERO;
            self.annotations.refresh(dir, &self.runtime, false);
            if dir.editor.error.is_none()
                && let Some(error) = self.runtime.delivery_errors.pop_front()
            {
                dir.editor.error = Some(error);
            }
            if dir.review_tick.is_some() && !dir.editor.has_draft() {
                if let Err(err) = self.runtime.advance_review(dt_seconds) {
                    dir.editor.error = Some(err);
                    let _ = self.runtime.inspect_history(None);
                }
                dir.review_tick = self.runtime.history_tick();
            }
            dir.rewind.advance(dt_seconds, dir.tick_hz);
        }

        self.input_mapper
            .poll_gamepads(!director_active && !self.runtime.paused);

        let scale = if self.runtime.time_scale.is_finite() {
            self.runtime.time_scale.clamp(0.05, 20.0)
        } else {
            1.0
        };
        let elapsed = Duration::from_secs_f32(dt_seconds.max(0.0) * scale);
        self.runtime.sim.clock.begin_frame(elapsed);
        while self.runtime.sim.clock.step() {
            if !self.runtime.paused {
                let pid = self.runtime.local_player_id();
                // Sample menu actions, but don't integrate right-stick look behind the menu.
                let fixed_dt = if self.runtime.world.gameplay_paused() {
                    0.
                } else {
                    mycelium_api::WorldHost::fixed_dt(&self.runtime.world)
                };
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

                // Do not run another catch-up tick before presenting the loading HUD.
                #[cfg(feature = "render-3d")]
                if self.runtime.world.scene_load_requested()
                    && bridge.surface_physical_size().is_some()
                {
                    self.loading_gate_active = true;
                    self.loading_gate_frames = 0;
                    bridge.extractor.mark_camera_cut();
                    self.runtime.sim.clock.finish();
                    let _ = bridge.render_surface_frame(&self.runtime.world, 1.0);
                    return true;
                }
            }
        }
        self.runtime.sim.clock.finish();

        #[cfg(feature = "render-3d")]
        let _ = self.runtime.sync_chunks_to_render_bridge(bridge);
        #[cfg(not(feature = "render-3d"))]
        self.runtime.sync_dirty_assets_to_bridge(bridge);

        #[cfg(feature = "dev")]
        {
            if director_active {
                self.refresh_director_hover(viewport);
            }

            if let Some(ref mut dir) = self.director {
                dir.rewind.sync_range(&self.runtime.rewind);
                dir.rewind.sync_events(&self.runtime.world);
                if self.runtime.tuner_sync_generation != self.synced_tuner_gen {
                    dir.tuner = self.runtime.tuner_drawer.clone();
                    self.synced_tuner_gen = self.runtime.tuner_sync_generation;
                }

                if self.runtime.agent_view_updated {
                    self.runtime.agent_view_updated = false;
                    #[cfg(not(target_arch = "wasm32"))]
                    let agent_rgba = bridge.last_agent_rgba.clone().or_else(|| {
                        self.runtime
                            .headless_render
                            .as_ref()
                            .and_then(|hb| hb.last_agent_rgba.clone())
                    });
                    #[cfg(target_arch = "wasm32")]
                    let agent_rgba = bridge.last_agent_rgba.clone();

                    if let Some((w, h, rgba)) = agent_rgba {
                        dir.agent_pip_texture =
                            bridge.update_agent_pip_texture(&rgba, w, h, dir.agent_pip_texture);
                        if dir.agent_pip_texture.is_some() {
                            dir.show_agent_pip = true;
                        }
                    }
                }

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
                    input_locked: self.runtime.agent_input_locked,
                    compile_errors: compile_errors + self.runtime.host_compile_errors,
                };
                let was_paused = self.runtime.paused;
                if !dir.active {
                    dir.paused = was_paused;
                }
                bridge.prepare_director_overlay(|text, list, white, vp| {
                    dir.build_hud(
                        text,
                        list,
                        white,
                        &ui_input,
                        vp,
                        status,
                        &mut self.runtime.world,
                        &self.runtime.rewind,
                    );
                });
                dir.deixis.selected_entity = dir.editor.selected.last().and_then(|hit| hit.entity);
                if self.runtime.tuner_drawer.dirty_tuners != dir.tuner.dirty_tuners
                    && !self.runtime.is_inspecting_history()
                {
                    self.runtime.checkpoint_director_edit();
                }
                self.runtime.tuner_drawer = dir.tuner.clone();
                if let Some(clip) = dir.rewind.take_annotate_clip() {
                    dir.editor.select_clip(clip, viewport * 0.5);
                    dir.paused = true;
                    dir.rewind.playing = false;
                }
                let reconstructed = dir.review_tick.is_none()
                    && (self.runtime.reviewing_tape()
                        || self.runtime.history_tick() != dir.rewind.scrubbed_tick);
                if reconstructed {
                    if let Err(err) = self.runtime.inspect_history(dir.rewind.scrubbed_tick) {
                        dir.editor.error = Some(err);
                        dir.rewind.latest();
                        let _ = self.runtime.inspect_history(None);
                    }
                    #[cfg(feature = "render-3d")]
                    {
                        let _ = self.runtime.sync_chunks_to_render_bridge(bridge);
                        bridge.extractor.mark_camera_cut();
                    }
                }
                if dir.active {
                    self.annotations.bind(dir, &self.runtime, reconstructed);
                }
                self.runtime.paused = dir.paused || self.runtime.history_tick().is_some();
                if was_paused && !self.runtime.paused {
                    self.input_mapper.force_resync();
                }
                if !dir.active
                    || reconstructed
                    || dir.ui.pointer_captured()
                    || Self::pointer_over_director_panels(dir, ui_input.mouse_pos, viewport)
                {
                    dir.deixis.hovered = None;
                }
                self.director_preview_cursor =
                    dir.deixis.hovered.as_ref().map(|_| ui_input.mouse_pos);

                #[cfg(feature = "render-3d")]
                {
                    bridge.director_camera_override = if dir.active {
                        use mycelium_director::DeixisState;
                        use mycelium_schema::EntityId;

                        let hover = dir.deixis.hovered.as_ref().and_then(|hit| hit.entity);
                        let mut pinned = dir
                            .deixis
                            .pins
                            .iter()
                            .filter(|_| dir.show_markers())
                            .filter_map(|pin| pin.entity.and_then(EntityId::from_raw))
                            .chain(dir.editor.selected.iter().filter_map(|hit| hit.entity))
                            .peekable();
                        // SGL outlines one selection per view. The cursor ring identifies the hover.
                        let style = if pinned.peek().is_some() {
                            DeixisState::build_selection_outline
                        } else {
                            DeixisState::build_hover_outline
                        };
                        if dir.hide_ui {
                            bridge.clear_director_outline();
                        } else {
                            bridge.set_director_outline(pinned.chain(hover), style);
                        }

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
                        bridge.clear_director_outline();
                        None
                    };
                }
            }
        }

        #[cfg(feature = "dev")]
        if director_active {
            self.execute_editor_command(bridge);
            self.sync_and_broadcast_director_focus();
        }
        #[cfg(feature = "dev")]
        let show_hud = self
            .director
            .as_ref()
            .is_none_or(|dir| !dir.active || (!dir.hide_ui && dir.show_game_hud));
        #[cfg(not(feature = "dev"))]
        let show_hud = true;
        let paused = self.runtime.paused || self.runtime.world.gameplay_paused();
        bridge.set_presentation_state(paused, show_hud);
        let alpha = if paused {
            1.0
        } else {
            self.runtime.sim.clock.alpha
        };
        #[cfg(feature = "dev")]
        let world = self.runtime.viewed_world();
        #[cfg(not(feature = "dev"))]
        let world = &self.runtime.world;
        let _ = bridge.render_surface_frame(world, alpha);
        #[cfg(target_arch = "wasm32")]
        if !self.dom_boot_overlay_hidden {
            crate::browser::hide_browser_boot_overlay();
            self.dom_boot_overlay_hidden = true;
        }
        true
    }
}

/// Headless / synthetic-event verification harness driving [`ClientWindowApp`]'s exact
/// [`mycelium_render::FrameCallback`] loop (`DIR-1`..`DIR-7`).
#[cfg(feature = "dev")]
pub struct DirectorWindowHarness {
    app: ClientWindowApp,
}

#[cfg(feature = "dev")]
impl DirectorWindowHarness {
    #[must_use]
    pub fn new(runtime: EngineRuntime) -> Self {
        Self {
            app: ClientWindowApp::new(runtime, None),
        }
    }

    #[must_use]
    pub fn new_with_control(
        runtime: EngineRuntime,
        control: Option<control::ControlClient>,
    ) -> Self {
        Self {
            app: ClientWindowApp::new(runtime, control),
        }
    }

    pub fn init(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        mycelium_render::FrameCallback::on_init(&mut self.app, bridge);
    }

    pub fn window_event(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        event: &WindowEvent,
    ) {
        mycelium_render::FrameCallback::on_window_event(&mut self.app, bridge, event);
    }

    pub fn device_event(&mut self, event: &DeviceEvent, pointer_locked: bool) {
        mycelium_render::FrameCallback::on_device_event(&mut self.app, event, pointer_locked);
    }

    pub fn key_event(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        code: KeyCode,
        pressed: bool,
    ) {
        self.app.handle_key_code(bridge, code, pressed, None, false);
    }

    pub fn key_event_with_text(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        code: KeyCode,
        pressed: bool,
        text: Option<&str>,
        repeat: bool,
    ) {
        self.app
            .handle_key_code(bridge, code, pressed, text, repeat);
    }

    pub fn cursor_moved(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        x: f64,
        y: f64,
    ) {
        let ev = WindowEvent::CursorMoved {
            device_id: winit::event::DeviceId::dummy(),
            position: winit::dpi::PhysicalPosition::new(x, y),
        };
        self.window_event(bridge, &ev);
    }

    pub fn mouse_input(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        button: MouseButton,
        pressed: bool,
    ) {
        let state = if pressed {
            winit::event::ElementState::Pressed
        } else {
            winit::event::ElementState::Released
        };
        let ev = WindowEvent::MouseInput {
            device_id: winit::event::DeviceId::dummy(),
            state,
            button,
        };
        self.window_event(bridge, &ev);
    }

    pub fn modifiers_changed(
        &mut self,
        bridge: Option<&mut mycelium_render::RenderBridge>,
        shift: bool,
        ctrl: bool,
    ) {
        let mut state = winit::keyboard::ModifiersState::empty();
        if shift {
            state |= winit::keyboard::ModifiersState::SHIFT;
        }
        if ctrl {
            state |= winit::keyboard::ModifiersState::CONTROL;
        }
        let ev = WindowEvent::ModifiersChanged(winit::event::Modifiers::from(state));
        self.window_event(bridge, &ev);
    }

    pub fn frame(&mut self, bridge: &mut mycelium_render::RenderBridge, dt_seconds: f32) -> bool {
        mycelium_render::FrameCallback::on_frame(&mut self.app, bridge, dt_seconds)
    }

    #[must_use]
    pub fn is_director_active(&self) -> bool {
        mycelium_render::FrameCallback::is_director_active(&self.app)
    }

    #[must_use]
    pub const fn runtime(&self) -> &EngineRuntime {
        &self.app.runtime
    }

    pub const fn runtime_mut(&mut self) -> &mut EngineRuntime {
        &mut self.app.runtime
    }

    #[must_use]
    pub const fn director(&self) -> Option<&mycelium_director::DirectorController> {
        self.app.director.as_ref()
    }

    pub const fn director_mut(&mut self) -> Option<&mut mycelium_director::DirectorController> {
        self.app.director.as_mut()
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
    match code {
        KeyCode::KeyW | KeyCode::ArrowUp => input.forward = pressed,
        KeyCode::KeyS | KeyCode::ArrowDown => input.back = pressed,
        KeyCode::KeyA => input.left = pressed,
        KeyCode::KeyD => input.right = pressed,
        KeyCode::KeyE => input.up = pressed,
        KeyCode::KeyQ => input.down = pressed,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => input.boost = pressed,
        _ => {}
    }
}
