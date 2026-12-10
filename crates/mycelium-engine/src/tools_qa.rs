//! Phase 3 automated QA and autonomous tactical bot tools: `audit_region` and `run_sequence`
//! (`AGT-8`, `AGT-10`).

#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
use glam::Vec3;
use mycelium_api::{Camera3d, Component, Mover3d, WorldHost, WorldPos3d, WorldTransform3d};
use mycelium_ecs::{StepOutcome, World};
use mycelium_protocol::{TacticalStep, TargetRef, ToolOutcome, WatchpointPredicate};
use mycelium_schema::{ChunkCoord, EntityId, SymbolId};
use mycelium_sim::{TacticalCommand, TacticalGoalPos, TacticalStopReason};
use mycelium_world::AuditBounds;
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
use crate::tools::{parse_json_chunk, parse_json_vec3};
use crate::watchpoint::{WatchpointTracker, evaluate_predicate_once};

impl EngineRuntime {
    /// Run deterministic spatial, NavMesh, and lighting/GPU visual-health QA lints (`AGT-8`).
    pub(crate) fn tool_audit_region(
        &mut self,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let is_live = target.is_none() || target == Some("live");
        if !is_live && !self.forks.contains_key(target.expect("checked")) {
            return Err(format!("unknown fork `{}`", target.expect("checked")));
        }
        let cs = self.world_manager.chunk_size;
        let bounds = self.parse_audit_bounds(args, cs)?;

        #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
        let (visual_health, render_status) =
            self.sample_audit_visual_health(target, is_live, &bounds, live_bridge);

        #[cfg(not(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32"))))]
        let (visual_health, render_status): (
            Option<mycelium_world::VisualHealthInput>,
            Option<Json>,
        ) = {
            #[cfg(feature = "client")]
            let _ = live_bridge;
            (None, None)
        };

        let world_ref = if is_live {
            &self.world
        } else {
            self.forks.get(target.expect("checked")).expect("checked")
        };
        self.world_manager.physics.sync_from_world(world_ref);
        self.world_manager.nav.sync_dynamic_blockers(world_ref);
        self.world_manager.hierarchy.update(world_ref, cs);

        let report = self
            .world_manager
            .audit_region(world_ref, &bounds, visual_health.as_ref());
        let findings: Vec<Json> = report
            .findings
            .iter()
            .map(|f| {
                json!({
                    "kind": f.kind,
                    "severity": f.severity,
                    "entity": f.entity,
                    "secondary_entity": f.secondary_entity,
                    "chunk": [f.chunk.x, f.chunk.y, f.chunk.z],
                    "local_pos": [f.local_pos.x, f.local_pos.y, f.local_pos.z],
                    "metric_metres": f.metric_metres,
                    "message": f.message,
                    "lineage": self.resolve_lineage_info(f.lineage),
                })
            })
            .collect();

        if !is_live {
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
            self.world_manager.hierarchy.update(&self.world, cs);
        }

        let mut out = json!({
            "passed": report.passed,
            "entities_checked": report.entities_checked,
            "chunks_checked": report.chunks_checked,
            "nav_islands": report.nav_islands,
            "finding_count": findings.len(),
            "findings": findings,
            "visual_health": visual_health,
            "render_status": render_status,
        });
        if let Some(obj) = out.as_object_mut() {
            if obj.get("visual_health").is_some_and(Json::is_null) {
                obj.remove("visual_health");
            }
            if obj.get("render_status").is_some_and(Json::is_null) {
                obj.remove("render_status");
            }
        }
        Ok(ToolOutcome::json(&out))
    }

    fn parse_audit_bounds(&self, args: &Json, cs: f32) -> Result<AuditBounds, String> {
        let resolve_zone = |zone_name: &str| -> Result<AuditBounds, String> {
            let zone = self
                .director_focus
                .zones
                .iter()
                .find(|z| {
                    z.name == zone_name
                        || z.name.trim_start_matches('@') == zone_name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @zone `{zone_name}`"))?;
            let center = WorldPos3d::new(zone.center_chunk, zone.center_local);
            Ok(if zone.cylinder {
                AuditBounds::CylinderVolume {
                    center,
                    radius: zone.half_extents.x.max(zone.half_extents.z),
                    half_height: zone.half_extents.y,
                }
            } else {
                AuditBounds::BoxVolume {
                    center,
                    half_extents: zone.half_extents,
                }
            })
        };

        if let Some(zone_name) = args.get("zone").and_then(Json::as_str) {
            return resolve_zone(zone_name);
        }
        if let Some(bounds_val) = args.get("bounds") {
            if let Some(zone_str) = bounds_val.as_str() {
                return resolve_zone(zone_str);
            }
            if let Some(obj) = bounds_val.as_object() {
                if let Some(chunks_arr) = obj.get("chunks").and_then(Json::as_array)
                    && chunks_arr.len() == 2
                {
                    let min = parse_json_chunk(chunks_arr.first())
                        .ok_or_else(|| "invalid `bounds.chunks[0]`".to_string())?;
                    let max = parse_json_chunk(chunks_arr.get(1))
                        .ok_or_else(|| "invalid `bounds.chunks[1]`".to_string())?;
                    return Ok(AuditBounds::ChunkBox { min, max });
                }
                if let (Some(min), Some(max)) = (
                    parse_json_chunk(obj.get("min")),
                    parse_json_chunk(obj.get("max")),
                ) {
                    return Ok(AuditBounds::ChunkBox { min, max });
                }
                if let Some(center_vec) = parse_json_vec3(obj.get("center")) {
                    let chunk = parse_json_chunk(obj.get("chunk")).unwrap_or(ChunkCoord::ZERO);
                    let center =
                        WorldPos3d::from_chunk_and_local_normalized(chunk, center_vec, cs);
                    if let Some(half_extents) = parse_json_vec3(obj.get("half_extents")) {
                        return Ok(AuditBounds::BoxVolume {
                            center,
                            half_extents,
                        });
                    }
                    let radius = obj
                        .get("radius")
                        .and_then(Json::as_f64)
                        .ok_or_else(|| "bounds with `center` requires `radius` or `half_extents`".to_string())?
                        as f32;
                    return Ok(AuditBounds::SphereVolume {
                        center,
                        radius: radius.max(0.1),
                    });
                }
            }
        }

        let center_chunk =
            parse_json_chunk(args.get("center_chunk")).unwrap_or_else(|| self.primary_anchor_chunk());
        let r = args
            .get("radius_chunks")
            .and_then(Json::as_i64)
            .unwrap_or(1)
            .max(0) as i32;
        Ok(AuditBounds::ChunkBox {
            min: ChunkCoord::new(center_chunk.x - r, center_chunk.y, center_chunk.z - r),
            max: ChunkCoord::new(center_chunk.x + r, center_chunk.y, center_chunk.z + r),
        })
    }

    #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
    fn sample_audit_visual_health(
        &mut self,
        target: Option<&str>,
        is_live: bool,
        bounds: &AuditBounds,
        live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> (Option<mycelium_world::VisualHealthInput>, Option<Json>) {
        use mycelium_render::{AgentCameraPose, ObserveChannel, ObservePreset, RenderBridge};

        let cs = self.world_manager.chunk_size;
        let center = audit_bounds_center(bounds, cs);
        let exterior_pose = AgentCameraPose {
            eye: center.add_offset(Vec3::new(8.0, 6.5, 10.0), cs),
            look_at: center,
            up: Vec3::Y,
            fov_y_degrees: 60.0,
            ..AgentCameraPose::default()
        };
        let interior_pose = AgentCameraPose {
            eye: center.add_offset(Vec3::new(0.0, 0.6, -2.5), cs),
            look_at: center,
            up: Vec3::Y,
            fov_y_degrees: 65.0,
            ..AgentCameraPose::default()
        };
        let (w, h) = (256u32, 144u32);

        let sample_with_bridge =
            |bridge: &mut RenderBridge, world_ref: &World, pose: AgentCameraPose| {
                let pixels = if bridge.surface_physical_size().is_some() {
                    let saved = bridge.last_agent_rgba.take();
                    let ok = bridge.observe_view(
                        world_ref,
                        None,
                        &pose,
                        ObservePreset::Single,
                        w,
                        h,
                        &[ObserveChannel::Rgb],
                        &[],
                    );
                    let px = bridge.last_agent_rgba.take().map(|(_, _, buf)| buf);
                    bridge.last_agent_rgba = saved;
                    if ok.is_ok() { px } else { None }
                } else {
                    let saved_cam = bridge.director_camera_override;
                    bridge.director_camera_override = Some(pose);
                    let res = bridge.render_offscreen_rgba8(world_ref, w, h, 1.0).ok();
                    bridge.director_camera_override = saved_cam;
                    res
                };
                let status = bridge.render_status();
                let vh = pixels.map(|px| build_visual_health(&px, &status));
                (vh, status)
            };

        if let Some(bridge) = live_bridge {
            bridge.set_gpu_timing_enabled(true);
            let _ = self.sync_chunks_to_render_bridge(bridge);
            let world_ref = if is_live {
                &self.world
            } else {
                self.forks.get(target.expect("checked")).expect("checked")
            };
            let active_cam = find_active_camera_pose_in_bounds(world_ref, bounds, cs);
            let primary_pose = if matches!(bounds, AuditBounds::ChunkBox { .. }) {
                active_cam.unwrap_or(exterior_pose)
            } else {
                exterior_pose
            };
            let (mut vh, mut status) = sample_with_bridge(bridge, world_ref, primary_pose);
            if vh.as_ref().is_some_and(|v| v.dark_pixel_ratio > 0.98) {
                let fallback = active_cam.unwrap_or(interior_pose);
                let (vh2, st2) = sample_with_bridge(bridge, world_ref, fallback);
                if vh2.as_ref().is_some_and(|v| v.dark_pixel_ratio < 0.98 || v.triangle_count > 0) {
                    vh = vh2;
                    status = st2;
                }
            }
            let status_json = serde_json::to_value(&status).ok();
            return (vh, status_json);
        }

        if self.headless_render.is_none()
            && let Ok(mut bridge) = RenderBridge::new_headless(w, h, cs)
        {
            self.configure_render_bridge(&mut bridge);
            self.headless_render = Some(bridge);
        }
        let Some(mut bridge) = self.headless_render.take() else {
            return (None, None);
        };
        bridge.set_gpu_timing_enabled(true);
        let _ = self.sync_chunks_to_render_bridge(&mut bridge);
        let world_ref = if is_live {
            &self.world
        } else {
            self.forks.get(target.expect("checked")).expect("checked")
        };
        let active_cam = find_active_camera_pose_in_bounds(world_ref, bounds, cs);
        let primary_pose = if matches!(bounds, AuditBounds::ChunkBox { .. }) {
            active_cam.unwrap_or(exterior_pose)
        } else {
            exterior_pose
        };
        let (mut vh, mut status) = sample_with_bridge(&mut bridge, world_ref, primary_pose);
        if vh.as_ref().is_some_and(|v| v.dark_pixel_ratio > 0.98) {
            let fallback = active_cam.unwrap_or(interior_pose);
            let (vh2, st2) = sample_with_bridge(&mut bridge, world_ref, fallback);
            if vh2.as_ref().is_some_and(|v| v.dark_pixel_ratio < 0.98 || v.triangle_count > 0) {
                vh = vh2;
                status = st2;
            }
        }
        let status_json = serde_json::to_value(&status).ok();
        self.headless_render = Some(bridge);
        (vh, status_json)
    }

    /// Execute a zero-compile 60 Hz closed-loop tactical action sequence (`AGT-10`).
    pub(crate) fn tool_run_sequence(
        &mut self,
        args: &Json,
        #[cfg(feature = "client")] mut live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let steps_val = args
            .get("steps")
            .ok_or_else(|| "run_sequence requires `steps` array".to_string())?;
        let steps: Vec<TacticalStep> = serde_json::from_value(steps_val.clone())
            .map_err(|e| format!("invalid tactical `steps`: {e}"))?;
        let watchpoints: Vec<WatchpointPredicate> = match args.get("watchpoints") {
            Some(val) if !val.is_null() => serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid watchpoints: {e}"))?,
            _ => Vec::new(),
        };
        let want_clip = args
            .get("capture_clip")
            .and_then(Json::as_bool)
            .unwrap_or(false);

        let cs = self.world_manager.chunk_size;
        let pins = self.director_focus.pins.clone();
        let is_live = target.is_none() || target == Some("live");

        let default_actor = {
            let w = self.resolve_world(target)?;
            find_default_mover_actor(w)
        };

        let prev_locked = self.agent_input_locked;
        if is_live {
            self.agent_input_locked = true;
        }

        #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
        let mut clip_recorder = if want_clip {
            use mycelium_render::{AssetSource, OfflineAudioMixer, RenderBridge};

            let width = args
                .get("width")
                .and_then(Json::as_u64)
                .unwrap_or(256)
                .clamp(64, 1920) as u32;
            let height = args
                .get("height")
                .and_then(Json::as_u64)
                .unwrap_or(144)
                .clamp(64, 1080) as u32;
            let fps = args.get("fps").and_then(Json::as_u64).unwrap_or(30) as u32;
            let tick_hz = self.world.tick_hz().max(1);
            let frame_stride = (tick_hz / fps.max(1)).max(1) as u64;

            if live_bridge.is_none() {
                if self.headless_render.is_none()
                    && let Ok(mut bridge) = RenderBridge::new_headless(width, height, cs)
                {
                    self.configure_render_bridge(&mut bridge);
                    self.headless_render = Some(bridge);
                }
                if let Some(mut bridge) = self.headless_render.take() {
                    #[cfg(feature = "render-3d")]
                    {
                        bridge.set_gpu_timing_enabled(true);
                        let _ = self.sync_chunks_to_render_bridge(&mut bridge);
                    }
                    #[cfg(not(feature = "render-3d"))]
                    self.sync_dirty_assets_to_bridge(&mut bridge);
                    self.headless_render = Some(bridge);
                }
            } else if let Some(bridge) = live_bridge.as_deref_mut() {
                #[cfg(feature = "render-3d")]
                {
                    bridge.set_gpu_timing_enabled(true);
                    let _ = self.sync_chunks_to_render_bridge(bridge);
                }
                #[cfg(not(feature = "render-3d"))]
                self.sync_dirty_assets_to_bridge(bridge);
            }

            let mut audio_assets = AssetSource::with_project_root(&self.project_root);
            if let Some(ref reader) = self.bundle_reader {
                audio_assets.set_bundle(reader.clone());
            }
            let mut bouncer = OfflineAudioMixer::new();
            bouncer.sync_cursor_to_world(self.resolve_world(target)?);
            Some((
                width,
                height,
                fps,
                tick_hz,
                frame_stride,
                audio_assets,
                bouncer,
                Vec::<Vec<u8>>::new(),
            ))
        } else {
            None
        };

        #[cfg(not(all(feature = "client", not(target_arch = "wasm32"))))]
        let _ = want_clip;
        #[cfg(all(feature = "client", target_arch = "wasm32"))]
        let _ = &mut live_bridge;

        let mut total_ticks = 0u64;
        let mut steps_completed = 0usize;
        let mut failure_json: Option<Json> = None;

        for (step_idx, step) in steps.iter().enumerate() {
            match step {
                TacticalStep::Assert { predicate } => {
                    let w = match self.resolve_world(target) {
                        Ok(w) => w,
                        Err(e) => {
                            self.agent_input_locked = prev_locked;
                            return Err(e);
                        }
                    };
                    if !evaluate_predicate_once(w, predicate) {
                        failure_json = Some(json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": format!("assertion failed on {}.{}", predicate.component, predicate.field),
                        }));
                        break;
                    }
                    steps_completed += 1;
                }
                TacticalStep::WaitUntil {
                    predicate,
                    timeout_ticks,
                } => {
                    let mut matched = false;
                    for _ in 0..(*timeout_ticks).max(1) {
                        let step_res = if is_live {
                            self.step_once()
                        } else {
                            let fork_id = target.expect("checked not live");
                            let Some(fk) = self.forks.get_mut(fork_id) else {
                                self.agent_input_locked = prev_locked;
                                return Err(format!("unknown fork `{fork_id}`"));
                            };
                            self.world_manager.physics.sync_from_world(fk);
                            self.world_manager.nav.sync_dynamic_blockers(fk);
                            self.sim
                                .step_tick(fk, &self.world_manager, &self.world_manager, true)
                        };
                        #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
                        if let Some((
                            width,
                            height,
                            _,
                            tick_hz,
                            stride,
                            ref mut assets,
                            ref mut bouncer,
                            ref mut frames,
                        )) = clip_recorder
                        {
                            let w_ref = if is_live {
                                &self.world
                            } else {
                                self.forks.get(target.expect("checked")).expect("checked")
                            };
                            bouncer.mix_world_tick(w_ref.tick(), tick_hz, w_ref, cs, Some(assets));
                            if total_ticks.is_multiple_of(stride) {
                                let active_bridge = match live_bridge.as_deref_mut() {
                                    Some(b) => Some(b),
                                    None => self.headless_render.as_mut(),
                                };
                                frames.push(crate::tools_media::capture_frame_or_fallback(
                                    active_bridge,
                                    w_ref,
                                    width,
                                    height,
                                    #[cfg(feature = "render-3d")]
                                    None,
                                ));
                            }
                        }
                        total_ticks += 1;
                        if let StepOutcome::Panicked {
                            system_slug,
                            message,
                        } = step_res
                        {
                            failure_json = Some(json!({
                                "completed": false,
                                "steps_completed": steps_completed,
                                "ticks_elapsed": total_ticks,
                                "panicked_system": system_slug,
                                "message": message,
                            }));
                            break;
                        }
                        let w = self.resolve_world(target)?;
                        if evaluate_predicate_once(w, predicate) {
                            matched = true;
                            break;
                        }
                    }
                    if failure_json.is_some() {
                        break;
                    }
                    if !matched {
                        failure_json = Some(json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": "WaitUntil timed out",
                        }));
                        break;
                    }
                    steps_completed += 1;
                }
                other => {
                    let cmd = match translate_tactical_step(other, default_actor, &pins, cs) {
                        Ok(c) => c,
                        Err(e) => {
                            self.agent_input_locked = prev_locked;
                            return Err(e);
                        }
                    };
                    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
                    let mut active_bridge = match live_bridge.as_deref_mut() {
                        Some(b) => Some(b),
                        None => self.headless_render.as_mut(),
                    };
                    let mut step_tick_cursor = total_ticks;
                    let report = if is_live {
                        self.world_manager.physics.sync_from_world(&self.world);
                        self.world_manager.nav.sync_dynamic_blockers(&self.world);
                        let mut wp = WatchpointTracker::new(&self.world, watchpoints.clone());
                        self.sim.run_tactical_commands(
                            &mut self.world,
                            &self.world_manager,
                            &self.world_manager,
                            &[cmd],
                            true,
                            |w| {
                                #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
                                if let Some((
                                    width,
                                    height,
                                    _,
                                    tick_hz,
                                    stride,
                                    ref mut assets,
                                    ref mut bouncer,
                                    ref mut frames,
                                )) = clip_recorder
                                {
                                    bouncer.mix_world_tick(w.tick(), tick_hz, w, cs, Some(assets));
                                    if step_tick_cursor.is_multiple_of(stride) {
                                        frames.push(crate::tools_media::capture_frame_or_fallback(
                                            active_bridge.as_deref_mut(),
                                            w,
                                            width,
                                            height,
                                            #[cfg(feature = "render-3d")]
                                            None,
                                        ));
                                    }
                                }
                                step_tick_cursor += 1;
                                wp.check(w).map(|h| h.to_json().to_string())
                            },
                        )
                    } else {
                        let fork_id = target.expect("checked not live");
                        let Some(fk) = self.forks.get_mut(fork_id) else {
                            self.agent_input_locked = prev_locked;
                            return Err(format!("unknown fork `{fork_id}`"));
                        };
                        self.world_manager.physics.sync_from_world(fk);
                        self.world_manager.nav.sync_dynamic_blockers(fk);
                        let mut wp = WatchpointTracker::new(fk, watchpoints.clone());
                        let rep = self.sim.run_tactical_commands(
                            fk,
                            &self.world_manager,
                            &self.world_manager,
                            &[cmd],
                            true,
                            |w| {
                                #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
                                if let Some((
                                    width,
                                    height,
                                    _,
                                    tick_hz,
                                    stride,
                                    ref mut assets,
                                    ref mut bouncer,
                                    ref mut frames,
                                )) = clip_recorder
                                {
                                    bouncer.mix_world_tick(w.tick(), tick_hz, w, cs, Some(assets));
                                    if step_tick_cursor.is_multiple_of(stride) {
                                        frames.push(crate::tools_media::capture_frame_or_fallback(
                                            active_bridge.as_deref_mut(),
                                            w,
                                            width,
                                            height,
                                            #[cfg(feature = "render-3d")]
                                            None,
                                        ));
                                    }
                                }
                                step_tick_cursor += 1;
                                wp.check(w).map(|h| h.to_json().to_string())
                            },
                        );
                        self.world_manager.physics.sync_from_world(&self.world);
                        self.world_manager.nav.sync_dynamic_blockers(&self.world);
                        rep
                    };
                    total_ticks += report.ticks_elapsed;
                    if !report.completed {
                        let reason = match report.stop_reason {
                            TacticalStopReason::StepFailed { reason, .. } => reason,
                            TacticalStopReason::HaltedByCallback { detail, .. } => {
                                format!("watchpoint triggered: {detail}")
                            }
                            TacticalStopReason::Panicked {
                                system_slug,
                                message,
                            } => format!("system `{system_slug}` panicked: {message}"),
                            TacticalStopReason::Completed => String::new(),
                        };
                        failure_json = Some(json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": reason,
                        }));
                        break;
                    }
                    steps_completed += 1;
                }
            }
        }

        self.agent_input_locked = prev_locked;

        #[cfg_attr(not(all(feature = "client", not(target_arch = "wasm32"))), allow(unused_mut))]
        let mut response = match failure_json {
            Some(fail) => fail,
            None => {
                let final_tick = self.resolve_world(target)?.tick();
                json!({
                    "completed": true,
                    "steps_completed": steps_completed,
                    "ticks_elapsed": total_ticks,
                    "final_tick": final_tick,
                })
            }
        };

        #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
        if let Some((width, height, fps, _, _, _, bouncer, mut frames)) = clip_recorder {
            if frames.is_empty() {
                let active_bridge = match live_bridge.as_deref_mut() {
                    Some(b) => Some(b),
                    None => self.headless_render.as_mut(),
                };
                let w_ref = if is_live {
                    &self.world
                } else {
                    self.forks.get(target.expect("checked")).expect("checked")
                };
                frames.push(crate::tools_media::capture_frame_or_fallback(
                    active_bridge,
                    w_ref,
                    width,
                    height,
                    #[cfg(feature = "render-3d")]
                    None,
                ));
            }
            let clip_id = format!("clip_{}", self.clip_counter);
            self.clip_counter += 1;
            let out_dir = self.project_root.join(".mycelium/captures");
            let mut clip_report = mycelium_render::encode_clip_artifacts(
                &out_dir,
                &clip_id,
                width,
                height,
                fps,
                total_ticks.max(1),
                &frames,
                &bouncer,
            )?;
            #[cfg(feature = "render-3d")]
            {
                let active_bridge = match live_bridge {
                    Some(b) => Some(b),
                    None => self.headless_render.as_mut(),
                };
                if let Some(b) = active_bridge {
                    let status = b.render_status();
                    clip_report.gpu_frame_ms = status.gpu_frame_ms.map(|ms| ms as f32);
                    clip_report.drawn_triangles = status.drawn_triangles;
                }
            }
            if let (Some(obj), Ok(val)) = (
                response.as_object_mut(),
                serde_json::to_value(&clip_report),
            ) {
                obj.insert("clip".into(), val);
            }
        }

        Ok(ToolOutcome::json(&response))
    }
}

/// Choose the primary player `Mover3d` entity (preferring `Mover3d + Camera3d`, then `"player"` name,
/// then first `Mover3d`) so tactical sequences and `Ctrl+Click` teleport control the player rather than enemies.
pub(crate) fn find_default_mover_actor(world: &World) -> Option<EntityId> {
    let mover_cid = world.components().id_by_slug(Mover3d::SCHEMA.slug)?;
    if let Some(cam_cid) = world.components().id_by_slug(Camera3d::SCHEMA.slug) {
        let mut best_cam_mover: Option<(i32, EntityId)> = None;
        world.for_each_read_pages(&[mover_cid, cam_cid], &[], &mut |ids, cols| {
            let cam_col = cols[1];
            let cam_sz = core::mem::size_of::<Camera3d>();
            for (i, &eid) in ids.iter().enumerate() {
                let cam = Camera3d::read_component_bytes(&cam_col[i * cam_sz..(i + 1) * cam_sz]);
                let prio = if cam.active {
                    cam.priority
                } else {
                    i32::MIN + 1
                };
                if best_cam_mover.is_none_or(|(p, _)| prio > p) {
                    best_cam_mover = Some((prio, eid));
                }
            }
        });
        if let Some((_, eid)) = best_cam_mover {
            return Some(eid);
        }
    }

    let mut named_player = None;
    let mut first_mover = None;
    world.for_each_read_pages(&[mover_cid], &[], &mut |ids, _| {
        for &eid in ids {
            if first_mover.is_none() {
                first_mover = Some(eid);
            }
            if named_player.is_none()
                && let Some(slot) = world.entities().get(eid)
                && slot.name != SymbolId::EMPTY
                && let Some(name) = world.arena().resolve_symbol(slot.name)
                && name.to_ascii_lowercase().contains("player")
            {
                named_player = Some(eid);
            }
        }
    });
    named_player.or(first_mover)
}

fn resolve_target_goal(
    target: &TargetRef,
    pins: &[mycelium_protocol::SpatialPin],
    chunk_size: f32,
) -> Result<TacticalGoalPos, String> {
    match target {
        TargetRef::WorldPos { chunk, local } => Ok(TacticalGoalPos::WorldPos(
            WorldPos3d::from_chunk_and_local_normalized(*chunk, *local, chunk_size),
        )),
        TargetRef::Entity { id } => {
            let eid =
                EntityId::from_raw(*id).ok_or_else(|| format!("invalid target EntityId {id}"))?;
            Ok(TacticalGoalPos::Entity(eid))
        }
        TargetRef::Pin { name } => {
            let pin = pins
                .iter()
                .find(|p| {
                    p.name == *name
                        || p.name.trim_start_matches('@') == name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @pin `{name}`"))?;
            Ok(TacticalGoalPos::WorldPos(WorldPos3d::new(
                pin.chunk,
                pin.local_pos,
            )))
        }
    }
}

pub(crate) fn translate_tactical_step(
    step: &TacticalStep,
    default_actor: Option<EntityId>,
    pins: &[mycelium_protocol::SpatialPin],
    chunk_size: f32,
) -> Result<TacticalCommand, String> {
    let require_actor = |explicit: Option<u64>| -> Result<EntityId, String> {
        match explicit {
            Some(raw) => {
                EntityId::from_raw(raw).ok_or_else(|| format!("invalid actor EntityId {raw}"))
            }
            None => default_actor
                .ok_or_else(|| "no actor with `mover3d` found for tactical step".into()),
        }
    };

    match step {
        TacticalStep::Teleport { entity, to } => {
            let actor = require_actor(*entity)?;
            let pos = match resolve_target_goal(to, pins, chunk_size)? {
                TacticalGoalPos::WorldPos(p) => p,
                TacticalGoalPos::Entity(_) => {
                    return Err("Teleport requires a WorldPos or @pin target".into());
                }
            };
            Ok(TacticalCommand::Teleport { actor, to: pos })
        }
        TacticalStep::MoveTo {
            to,
            arrival_radius,
            sprint,
            timeout_ticks,
        } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(to, pins, chunk_size)?;
            Ok(TacticalCommand::MoveTo {
                actor,
                goal,
                arrival_radius: *arrival_radius,
                speed_override: sprint.then_some(9.5),
                timeout_ticks: *timeout_ticks,
            })
        }
        TacticalStep::LookAt { target } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(target, pins, chunk_size)?;
            Ok(TacticalCommand::LookAt {
                actor,
                target: goal,
            })
        }
        TacticalStep::HoldAction {
            action,
            ticks,
            value,
        } => Ok(TacticalCommand::HoldAction {
            player: 0,
            action: action.clone(),
            ticks: *ticks,
            value: *value,
        }),
        TacticalStep::TapAction { action } => Ok(TacticalCommand::TapAction {
            player: 0,
            action: action.clone(),
        }),
        TacticalStep::Interact { target } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(target, pins, chunk_size)?;
            Ok(TacticalCommand::Interact {
                player: 0,
                actor,
                target: goal,
                max_reach: 3.5,
            })
        }
        TacticalStep::WaitTicks { ticks } => Ok(TacticalCommand::WaitTicks { ticks: *ticks }),
        TacticalStep::WaitUntil { .. } | TacticalStep::Assert { .. } => {
            Err("WaitUntil/Assert handled inline".into())
        }
    }
}

#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
fn audit_bounds_center(bounds: &AuditBounds, cs: f32) -> WorldPos3d {
    match *bounds {
        AuditBounds::ChunkBox { min, max } => {
            let min_p = WorldPos3d::new(min, Vec3::ZERO);
            let max_p = WorldPos3d::new(max, Vec3::new(cs, 0.0, cs));
            let delta = min_p.delta_to(max_p, cs);
            min_p.add_offset(Vec3::new(delta.x * 0.5, 1.0, delta.z * 0.5), cs)
        }
        AuditBounds::BoxVolume { center, .. }
        | AuditBounds::CylinderVolume { center, .. }
        | AuditBounds::SphereVolume { center, .. } => center,
    }
}

#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
fn find_active_camera_pose_in_bounds(
    world: &World,
    bounds: &AuditBounds,
    cs: f32,
) -> Option<mycelium_render::AgentCameraPose> {
    let cam_cid = world.component_id_by_slug(Camera3d::SCHEMA.slug)?;
    let wt_cid = world.component_id_by_slug(WorldTransform3d::SCHEMA.slug)?;
    let required = [cam_cid, wt_cid];
    let mut best: Option<(i32, EntityId, Camera3d, WorldTransform3d)> = None;
    world.for_each_read_pages(&required, &[], &mut |entities, cols| {
        let cam_sz = Camera3d::SCHEMA.size;
        let wt_sz = WorldTransform3d::SCHEMA.size;
        for (row, &eid) in entities.iter().enumerate() {
            let cam = Camera3d::read_component_bytes(&cols[0][row * cam_sz..(row + 1) * cam_sz]);
            if !cam.active {
                continue;
            }
            let wt =
                WorldTransform3d::read_component_bytes(&cols[1][row * wt_sz..(row + 1) * wt_sz]);
            let pos = WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, cs);
            let in_bounds = match *bounds {
                AuditBounds::ChunkBox { min, max } => {
                    pos.chunk.x >= min.x
                        && pos.chunk.x <= max.x
                        && pos.chunk.y >= min.y
                        && pos.chunk.y <= max.y
                        && pos.chunk.z >= min.z
                        && pos.chunk.z <= max.z
                }
                AuditBounds::BoxVolume {
                    center,
                    half_extents,
                } => {
                    let d = center.delta_to(pos, cs).abs();
                    d.x <= half_extents.x && d.y <= half_extents.y && d.z <= half_extents.z
                }
                AuditBounds::CylinderVolume {
                    center,
                    radius,
                    half_height,
                } => {
                    let d = center.delta_to(pos, cs);
                    (d.x * d.x + d.z * d.z) <= radius * radius && d.y.abs() <= half_height
                }
                AuditBounds::SphereVolume { center, radius } => {
                    center.delta_to(pos, cs).length_squared() <= radius * radius
                }
            };
            if !in_bounds {
                continue;
            }
            let better = match best {
                None => true,
                Some((bp, be, _, _)) => cam.priority > bp || (cam.priority == bp && eid < be),
            };
            if better {
                best = Some((cam.priority, eid, cam, wt));
            }
        }
    });
    let (_, _, cam, wt) = best?;
    let eye = WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, cs);
    let rot = if wt.rotation.is_finite() && wt.rotation.length_squared() > 1e-6 {
        wt.rotation.normalize()
    } else {
        glam::Quat::IDENTITY
    };
    let forward = rot * Vec3::NEG_Z;
    let look_at = eye.add_offset(forward * 5.0, cs);
    Some(mycelium_render::AgentCameraPose {
        eye,
        look_at,
        up: rot * Vec3::Y,
        fov_y_degrees: cam.fov_y_degrees.clamp(5.0, 170.0),
        orthographic: cam.orthographic,
        ortho_height: cam.ortho_height,
        near: cam.near.max(0.01),
        far: cam.far.max(10.0),
    })
}

#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
fn build_visual_health(
    rgba: &[u8],
    status: &mycelium_render::RenderStatus,
) -> mycelium_world::VisualHealthInput {
    let px_slice = rgba.as_chunks::<4>().0;
    if px_slice.is_empty() {
        return mycelium_world::VisualHealthInput {
            triangle_count: status.drawn_triangles.unwrap_or(0),
            draw_calls: status.drawn_sections.unwrap_or(0),
            gpu_frame_ms: status.gpu_frame_ms.map(|ms| ms as f32),
            ..mycelium_world::VisualHealthInput::default()
        };
    }
    let mut sum_lum = 0.0_f64;
    let mut dark_count = 0usize;
    let mut clipped_count = 0usize;
    for &[r, g, b, _] in px_slice {
        let rf = f32::from(r) / 255.0;
        let gf = f32::from(g) / 255.0;
        let bf = f32::from(b) / 255.0;
        let lum = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        sum_lum += f64::from(lum);
        if lum < 0.015 {
            dark_count += 1;
        }
        if lum > 0.99 {
            clipped_count += 1;
        }
    }
    let inv = 1.0 / (px_slice.len() as f32);
    mycelium_world::VisualHealthInput {
        mean_luminance: (sum_lum / (px_slice.len() as f64)) as f32,
        dark_pixel_ratio: (dark_count as f32) * inv,
        clipped_pixel_ratio: (clipped_count as f32) * inv,
        triangle_count: status.drawn_triangles.unwrap_or(0),
        draw_calls: status.drawn_sections.unwrap_or(0),
        gpu_frame_ms: status.gpu_frame_ms.map(|ms| ms as f32),
    }
}
