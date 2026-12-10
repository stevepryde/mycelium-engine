//! Phase 3 multimodal visual, pixel-picking, and fixed-`dt` video/audio capture tools:
//! `observe_view`, `pick_pixel`, and `capture_clip` (`AGT-7`, `REN-11`, `REN-12`, `CAP-1`..`CAP-6`).

#[cfg(feature = "render-3d")]
use glam::Vec3;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_api::SystemCtx;
use mycelium_api::WorldPos3d;
#[cfg(feature = "render-3d")]
use mycelium_api::WorldTransform3d;
#[cfg(any(feature = "render-3d", all(feature = "client", not(target_arch = "wasm32"))))]
use mycelium_ecs::World;
#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
use mycelium_protocol::ToolContent;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_protocol::TacticalStep;
use mycelium_protocol::ToolOutcome;
#[cfg(feature = "render-3d")]
use mycelium_schema::{ChunkCoord, EntityId};
use serde_json::Value as Json;
#[cfg(feature = "render-3d")]
use serde_json::json;

use crate::runtime::EngineRuntime;
#[cfg(feature = "render-3d")]
use crate::tools::{parse_json_chunk, parse_json_vec3};

impl EngineRuntime {
    /// Auto-capture a `384×384` thumbnail PNG centered on `target_pos` for a newly placed `@pin` (`DIR-4`).
    pub fn capture_pin_thumbnail(
        &mut self,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
        rel_path: &str,
        target_pos: WorldPos3d,
    ) -> Option<String> {
        #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
        {
            use mycelium_render::{AgentCameraPose, ObserveChannel, ObservePreset, RenderBridge};

            let cs = self.world_manager.chunk_size;
            let cam_pos = WorldPos3d::new(
                self.director_focus.camera_chunk,
                self.director_focus.camera_local,
            );
            let to_cam = target_pos.delta_to(cam_pos, cs);
            let offset = if to_cam.length_squared() > 0.25 {
                to_cam.normalize() * to_cam.length().clamp(2.5, 10.0)
            } else {
                Vec3::new(3.0, 2.5, 4.0)
            };
            let pose = AgentCameraPose {
                eye: target_pos.add_offset(offset, cs),
                look_at: target_pos,
                up: Vec3::Y,
                fov_y_degrees: 55.0,
                ..AgentCameraPose::default()
            };

            let output = if let Some(bridge) = live_bridge {
                let _ = self.sync_chunks_to_render_bridge(bridge);
                self.world_manager.physics.sync_from_world(&self.world);
                let saved_rgba = bridge.last_agent_rgba.take();
                let res = bridge.observe_view(
                    &self.world,
                    Some(&self.world_manager),
                    &pose,
                    ObservePreset::Single,
                    384,
                    384,
                    &[ObserveChannel::Rgb],
                    &[],
                );
                bridge.last_agent_rgba = saved_rgba;
                res.ok()?
            } else {
                if self.headless_render.is_none() {
                    let mut bridge = RenderBridge::new_headless(384, 384, cs).ok()?;
                    self.configure_render_bridge(&mut bridge);
                    self.headless_render = Some(bridge);
                }
                let mut bridge = self.headless_render.take()?;
                let _ = self.sync_chunks_to_render_bridge(&mut bridge);
                self.world_manager.physics.sync_from_world(&self.world);
                let saved_rgba = bridge.last_agent_rgba.take();
                let res = bridge.observe_view(
                    &self.world,
                    Some(&self.world_manager),
                    &pose,
                    ObservePreset::Single,
                    384,
                    384,
                    &[ObserveChannel::Rgb],
                    &[],
                );
                bridge.last_agent_rgba = saved_rgba;
                self.headless_render = Some(bridge);
                res.ok()?
            };

            let png_bytes = output.channels.get("rgb")?;
            let out_path = crate::tools_sim::resolve_project_path(&self.project_root, rel_path);
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent).ok()?;
            }
            std::fs::write(&out_path, png_bytes).ok()?;
            Some(out_path.display().to_string())
        }
        #[cfg(not(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32"))))]
        {
            #[cfg(feature = "client")]
            let _ = live_bridge;
            let _ = (rel_path, target_pos);
            None
        }
    }

    /// Render the independent offscreen `AgentView` camera (`AGT-7`, `REN-11`, `CAP-2`, `CAP-3`).
    pub(crate) fn tool_observe_view(
        &mut self,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
        {
            use base64::Engine as _;
            use mycelium_render::{
                ObserveChannel, ObservePinMarker, ObservePreset, ObserveZoneMarker, RenderBridge,
            };

            let target = args.get("target").and_then(Json::as_str);
            let is_live = target.is_none() || target == Some("live");
            if !is_live && !self.forks.contains_key(target.expect("checked")) {
                return Err(format!("unknown fork `{}`", target.expect("checked")));
            }

            let cs = self.world_manager.chunk_size;
            let width = args
                .get("width")
                .and_then(Json::as_u64)
                .unwrap_or(384)
                .clamp(64, 2048) as u32;
            let height = args
                .get("height")
                .and_then(Json::as_u64)
                .unwrap_or(384)
                .clamp(64, 2048) as u32;

            let pose = {
                let target_world = self.resolve_world(target)?;
                build_agent_pose_from_args(args, &self.director_focus, Some(target_world), cs)
            };
            self.last_agent_pose = Some(pose);

            let preset = match args.get("preset").and_then(Json::as_str) {
                Some("turntable_4") => ObservePreset::Turntable4,
                Some("ortho_top_map") => ObservePreset::OrthoTopMap,
                Some("before_after") => ObservePreset::BeforeAfter,
                _ => ObservePreset::Single,
            };
            let annotated_flag = args
                .get("annotated")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let include_hud = args
                .get("include_hud")
                .and_then(Json::as_bool)
                .unwrap_or(false);
            let mut channels: Vec<ObserveChannel> = args
                .get("channels")
                .and_then(Json::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| match v.as_str()? {
                            "rgb" => Some(ObserveChannel::Rgb),
                            "annotated" => Some(ObserveChannel::Annotated),
                            "depth" => Some(ObserveChannel::Depth),
                            "normal" => Some(ObserveChannel::Normal),
                            "segmentation" => Some(ObserveChannel::Segmentation),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            if channels.is_empty() {
                channels.push(if annotated_flag {
                    ObserveChannel::Annotated
                } else {
                    ObserveChannel::Rgb
                });
            } else if annotated_flag && !channels.contains(&ObserveChannel::Annotated) {
                channels.push(ObserveChannel::Annotated);
            }

            let pins: Vec<ObservePinMarker> = self
                .director_focus
                .pins
                .iter()
                .map(|p| ObservePinMarker {
                    label: p.name.clone(),
                    pos: WorldPos3d::new(p.chunk, p.local_pos),
                })
                .collect();
            let zones: Vec<ObserveZoneMarker> = self
                .director_focus
                .zones
                .iter()
                .map(|z| ObserveZoneMarker {
                    label: z.name.clone(),
                    center: WorldPos3d::new(z.center_chunk, z.center_local),
                    half_extents: z.half_extents,
                    cylinder: z.cylinder,
                })
                .collect();

            let (output, observed_tick) = if let Some(bridge) = live_bridge {
                let sync_res = self.sync_chunks_to_render_bridge(bridge);
                if !is_live && preset == ObservePreset::BeforeAfter {
                    self.world_manager.physics.sync_from_world(&self.world);
                    let _ = bridge.observe_view_with_hud_and_zones(
                        &self.world,
                        Some(&self.world_manager),
                        &pose,
                        ObservePreset::Single,
                        width,
                        height,
                        &[ObserveChannel::Rgb],
                        &pins,
                        include_hud,
                        &zones,
                    );
                }
                let target_world = if is_live {
                    &self.world
                } else {
                    self.forks.get(target.expect("checked")).expect("checked")
                };
                let tick = target_world.tick();
                self.world_manager.physics.sync_from_world(target_world);
                let obs_res = sync_res.and_then(|()| {
                    bridge.observe_view_with_hud_and_zones(
                        target_world,
                        Some(&self.world_manager),
                        &pose,
                        preset,
                        width,
                        height,
                        &channels,
                        &pins,
                        include_hud,
                        &zones,
                    )
                });
                if !is_live {
                    self.world_manager.physics.sync_from_world(&self.world);
                }
                (obs_res?, tick)
            } else {
                if self.headless_render.is_none() {
                    let mut bridge = RenderBridge::new_headless(width, height, cs)?;
                    self.configure_render_bridge(&mut bridge);
                    self.headless_render = Some(bridge);
                }
                let mut bridge = self.headless_render.take().expect("initialized");
                let sync_res = self.sync_chunks_to_render_bridge(&mut bridge);
                if !is_live && preset == ObservePreset::BeforeAfter {
                    self.world_manager.physics.sync_from_world(&self.world);
                    let _ = bridge.observe_view_with_hud_and_zones(
                        &self.world,
                        Some(&self.world_manager),
                        &pose,
                        ObservePreset::Single,
                        width,
                        height,
                        &[ObserveChannel::Rgb],
                        &pins,
                        include_hud,
                        &zones,
                    );
                }
                let target_world = if is_live {
                    &self.world
                } else {
                    self.forks.get(target.expect("checked")).expect("checked")
                };
                let tick = target_world.tick();
                self.world_manager.physics.sync_from_world(target_world);
                let obs_res = sync_res.and_then(|()| {
                    bridge.observe_view_with_hud_and_zones(
                        target_world,
                        Some(&self.world_manager),
                        &pose,
                        preset,
                        width,
                        height,
                        &channels,
                        &pins,
                        include_hud,
                        &zones,
                    )
                });
                if !is_live {
                    self.world_manager.physics.sync_from_world(&self.world);
                }
                self.headless_render = Some(bridge);
                (obs_res?, tick)
            };

            self.agent_view_updated = true;

            let out_dir = self.project_root.join(".mycelium/captures");
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| format!("creating {}: {e}", out_dir.display()))?;
            let mut saved_paths = serde_json::Map::new();
            let mut contents = Vec::new();
            let mut inline_b64 = None;

            for (ch_name, png_bytes) in &output.channels {
                let file_path = out_dir.join(format!("observe_t{observed_tick}_{ch_name}.png"));
                std::fs::write(&file_path, png_bytes)
                    .map_err(|e| format!("writing {}: {e}", file_path.display()))?;
                saved_paths.insert(ch_name.clone(), json!(file_path.display().to_string()));
                if inline_b64.is_none() {
                    inline_b64 = Some(base64::engine::general_purpose::STANDARD.encode(png_bytes));
                }
            }

            let summary = json!({
                "width": output.width,
                "height": output.height,
                "tick": observed_tick,
                "visible_entities": output.visible_entities,
                "files": saved_paths,
            });
            contents.push(ToolContent::Text {
                text: serde_json::to_string_pretty(&summary).unwrap_or_default(),
            });
            if let Some(b64) = inline_b64 {
                contents.push(ToolContent::ImagePng { base64: b64 });
            }
            Ok(ToolOutcome::Ok { content: contents })
        }
        #[cfg(not(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32"))))]
        {
            #[cfg(feature = "client")]
            let _ = live_bridge;
            let _ = args;
            Err("observe_view requires native `client` + `render-3d` features".into())
        }
    }

    /// Resolve exact `(EntityId, WorldPos, normal, material, Lineage)` at pixel `(x, y)` (`REN-12`).
    pub(crate) fn tool_pick_pixel(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        #[cfg(feature = "render-3d")]
        {
            use mycelium_render::{AgentCameraPose, pick_pixel_with_world};

            let target = args.get("target").and_then(Json::as_str);
            let is_live = target.is_none() || target == Some("live");
            let x = args
                .get("x")
                .and_then(Json::as_u64)
                .ok_or_else(|| "pick_pixel requires `x`".to_string())? as u32;
            let y = args
                .get("y")
                .and_then(Json::as_u64)
                .ok_or_else(|| "pick_pixel requires `y`".to_string())? as u32;
            let width = args.get("width").and_then(Json::as_u64).unwrap_or(384) as u32;
            let height = args.get("height").and_then(Json::as_u64).unwrap_or(384) as u32;
            let view = args.get("view").and_then(Json::as_str).unwrap_or("agent");

            let cs = self.world_manager.chunk_size;
            let pose = {
                let world_ref = self.resolve_world(target)?;
                if view == "director" {
                    let eye = WorldPos3d::new(
                        self.director_focus.camera_chunk,
                        self.director_focus.camera_local,
                    );
                    let fwd = if self.director_focus.camera_forward.length_squared() > 1e-5 {
                        self.director_focus.camera_forward.normalize()
                    } else {
                        Vec3::NEG_Z
                    };
                    AgentCameraPose {
                        eye,
                        look_at: eye.add_offset(fwd * 10.0, cs),
                        up: Vec3::Y,
                        fov_y_degrees: self.director_focus.fov_y_degrees.max(15.0),
                        orthographic: false,
                        ortho_height: 10.0,
                        near: 0.1,
                        far: 2000.0,
                    }
                } else {
                    self.last_agent_pose.unwrap_or_else(|| {
                        build_agent_pose_from_args(args, &self.director_focus, Some(world_ref), cs)
                    })
                }
            };

            let picked = {
                let world_ref = if is_live {
                    &self.world
                } else {
                    self.forks
                        .get(target.expect("checked"))
                        .ok_or_else(|| format!("unknown fork `{}`", target.expect("checked")))?
                };
                self.world_manager.physics.sync_from_world(world_ref);
                pick_pixel_with_world(x, y, width, height, &pose, &self.world_manager, world_ref)
            };
            if !is_live {
                self.world_manager.physics.sync_from_world(&self.world);
            }

            let picked_json = picked.map(|hit| {
                json!({
                    "entity": hit.entity.map(EntityId::raw),
                    "chunk": [hit.world_pos.chunk.x, hit.world_pos.chunk.y, hit.world_pos.chunk.z],
                    "local_pos": [hit.world_pos.local.x, hit.world_pos.local.y, hit.world_pos.local.z],
                    "normal": [hit.normal.x, hit.normal.y, hit.normal.z],
                    "material": hit.material,
                    "lineage": self.resolve_lineage_info(hit.lineage),
                })
            });
            Ok(ToolOutcome::json(&json!({ "picked": picked_json })))
        }
        #[cfg(not(feature = "render-3d"))]
        {
            let _ = args;
            Err("pick_pixel requires `render-3d` feature".into())
        }
    }

    /// Deterministic fixed-`dt` video + contact sheet + offline spatial PCM audio capture (`CAP-5`, `CAP-6`).
    pub(crate) fn tool_capture_clip(
        &mut self,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
        {
            let report = self.execute_clip_capture(args, live_bridge)?;
            Ok(ToolOutcome::json(
                &serde_json::to_value(&report).map_err(|e| e.to_string())?,
            ))
        }
        #[cfg(not(all(feature = "client", not(target_arch = "wasm32"))))]
        {
            #[cfg(feature = "client")]
            let _ = live_bridge;
            let _ = args;
            Err("capture_clip requires native `client` feature".into())
        }
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    pub(crate) fn execute_clip_capture(
        &mut self,
        args: &Json,
        mut live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<mycelium_render::ClipCaptureReport, String> {
        use mycelium_ecs::StepOutcome;
        use mycelium_render::{
            AssetSource, OfflineAudioMixer, RenderBridge, encode_clip_artifacts,
        };

        let target = args.get("target").and_then(Json::as_str);
        let sequence_steps: Option<Vec<TacticalStep>> = match args.get("sequence") {
            Some(val) if !val.is_null() => Some(
                serde_json::from_value(val.clone())
                    .map_err(|e| format!("invalid capture_clip `sequence`: {e}"))?,
            ),
            _ => None,
        };
        let duration_ticks = match args.get("duration_ticks").and_then(Json::as_u64) {
            Some(t) => t.clamp(1, 3_600),
            None if sequence_steps.is_some() => 600,
            None => return Err("capture_clip requires `duration_ticks` or `sequence`".into()),
        };
        let explicit_duration = args.get("duration_ticks").and_then(Json::as_u64).is_some();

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
        let include_audio = args
            .get("include_audio")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let probe_slug = args.get("probe").and_then(Json::as_str);

        let vtable = self.logic.active_vtable();
        let probe_fn = match probe_slug {
            Some(slug) => Some(
                vtable
                    .probes
                    .iter()
                    .find(|p| p.slug == slug)
                    .ok_or_else(|| format!("unknown probe `{slug}`"))?
                    .step_bot,
            ),
            None => None,
        };

        let tick_hz = self.world.tick_hz().max(1);
        let frame_stride = (tick_hz / fps.max(1)).max(1) as u64;
        let cs = self.world_manager.chunk_size;
        let is_live = target.is_none() || target == Some("live");

        #[cfg(feature = "render-3d")]
        let camera_pose = args
            .get("camera")
            .filter(|v| !v.is_null())
            .and_then(|cam_val| {
                let w = self.resolve_world(target).ok()?;
                Some(build_agent_pose_from_args(
                    cam_val,
                    &self.director_focus,
                    Some(w),
                    cs,
                ))
            });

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
        let mut rgba_frames = Vec::new();
        {
            let w_ref = self.resolve_world(target)?;
            bouncer.sync_cursor_to_world(w_ref);
        }

        let mut ticks_captured = 0u64;

        // 1. If a tactical `sequence` was provided, step it tick-by-tick while capturing frames & audio.
        if let Some(ref steps) = sequence_steps {
            let pins = self.director_focus.pins.clone();
            let default_actor = {
                let w = self.resolve_world(target)?;
                crate::tools_qa::find_default_mover_actor(w)
            };

            'seq_loop: for step in steps {
                if ticks_captured >= duration_ticks {
                    break;
                }
                match step {
                    TacticalStep::Assert { predicate } => {
                        let w = self.resolve_world(target)?;
                        if !crate::watchpoint::evaluate_predicate_once(w, predicate) {
                            break 'seq_loop;
                        }
                    }
                    TacticalStep::WaitUntil {
                        predicate,
                        timeout_ticks,
                    } => {
                        let budget = (*timeout_ticks)
                            .max(1)
                            .min(duration_ticks.saturating_sub(ticks_captured));
                        for _ in 0..budget {
                            let step_ok = self.step_target_for_clip(
                                target,
                                is_live,
                                probe_fn,
                                include_audio,
                                tick_hz,
                                cs,
                                width,
                                height,
                                frame_stride,
                                ticks_captured,
                                #[cfg(feature = "render-3d")]
                                camera_pose.as_ref(),
                                live_bridge.as_deref_mut(),
                                &mut bouncer,
                                &mut audio_assets,
                                &mut rgba_frames,
                            )?;
                            ticks_captured += 1;
                            if !step_ok {
                                break 'seq_loop;
                            }
                            let w = self.resolve_world(target)?;
                            if crate::watchpoint::evaluate_predicate_once(w, predicate) {
                                break;
                            }
                        }
                    }
                    other => {
                        let cmd = crate::tools_qa::translate_tactical_step(
                            other,
                            default_actor,
                            &pins,
                            cs,
                        )?;
                        let mut active_bridge = match live_bridge.as_deref_mut() {
                            Some(b) => Some(b),
                            None => self.headless_render.as_mut(),
                        };
                        let report = if is_live {
                            self.world_manager.physics.sync_from_world(&self.world);
                            self.world_manager.nav.sync_dynamic_blockers(&self.world);
                            self.sim.run_tactical_commands(
                                &mut self.world,
                                &self.world_manager,
                                &self.world_manager,
                                &[cmd],
                                true,
                                |w| {
                                    if include_audio {
                                        bouncer.mix_world_tick(
                                            w.tick(),
                                            tick_hz,
                                            w,
                                            cs,
                                            Some(&mut audio_assets),
                                        );
                                    }
                                    if ticks_captured.is_multiple_of(frame_stride) {
                                        let frame = capture_frame_or_fallback(
                                            active_bridge.as_deref_mut(),
                                            w,
                                            width,
                                            height,
                                            #[cfg(feature = "render-3d")]
                                            camera_pose.as_ref(),
                                        );
                                        rgba_frames.push(frame);
                                    }
                                    ticks_captured += 1;
                                    (ticks_captured >= duration_ticks)
                                        .then(|| "__clip_duration_reached".to_string())
                                },
                            )
                        } else {
                            let fork_id = target.expect("checked not live");
                            let fk = self
                                .forks
                                .get_mut(fork_id)
                                .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                            self.world_manager.physics.sync_from_world(fk);
                            self.world_manager.nav.sync_dynamic_blockers(fk);
                            let rep = self.sim.run_tactical_commands(
                                fk,
                                &self.world_manager,
                                &self.world_manager,
                                &[cmd],
                                true,
                                |w| {
                                    if include_audio {
                                        bouncer.mix_world_tick(
                                            w.tick(),
                                            tick_hz,
                                            w,
                                            cs,
                                            Some(&mut audio_assets),
                                        );
                                    }
                                    if ticks_captured.is_multiple_of(frame_stride) {
                                        let frame = capture_frame_or_fallback(
                                            active_bridge.as_deref_mut(),
                                            w,
                                            width,
                                            height,
                                            #[cfg(feature = "render-3d")]
                                            camera_pose.as_ref(),
                                        );
                                        rgba_frames.push(frame);
                                    }
                                    ticks_captured += 1;
                                    (ticks_captured >= duration_ticks)
                                        .then(|| "__clip_duration_reached".to_string())
                                },
                            );
                            self.world_manager.physics.sync_from_world(&self.world);
                            self.world_manager.nav.sync_dynamic_blockers(&self.world);
                            rep
                        };
                        if !report.completed {
                            break 'seq_loop;
                        }
                    }
                }
            }
        }

        // 2. Step remaining ticks up to `duration_ticks` (when `sequence` wasn't supplied or explicit `duration_ticks` exceeds sequence length).
        let target_total = if sequence_steps.is_some() && !explicit_duration {
            ticks_captured.max(1)
        } else {
            duration_ticks
        };
        while ticks_captured < target_total {
            let ok = self.step_target_for_clip(
                target,
                is_live,
                probe_fn,
                include_audio,
                tick_hz,
                cs,
                width,
                height,
                frame_stride,
                ticks_captured,
                #[cfg(feature = "render-3d")]
                camera_pose.as_ref(),
                live_bridge.as_deref_mut(),
                &mut bouncer,
                &mut audio_assets,
                &mut rgba_frames,
            )?;
            ticks_captured += 1;
            if !ok && matches!(self.step_once_check_only(), Some(StepOutcome::Panicked { .. })) {
                break;
            }
        }

        if rgba_frames.is_empty() {
            let active_bridge = match live_bridge.as_deref_mut() {
                Some(b) => Some(b),
                None => self.headless_render.as_mut(),
            };
            let frame = if is_live {
                capture_frame_or_fallback(
                    active_bridge,
                    &self.world,
                    width,
                    height,
                    #[cfg(feature = "render-3d")]
                    camera_pose.as_ref(),
                )
            } else {
                let fork_id = target.expect("checked not live");
                let fk = self
                    .forks
                    .get(fork_id)
                    .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                capture_frame_or_fallback(
                    active_bridge,
                    fk,
                    width,
                    height,
                    #[cfg(feature = "render-3d")]
                    camera_pose.as_ref(),
                )
            };
            rgba_frames.push(frame);
        }

        let clip_id = format!("clip_{}", self.clip_counter);
        self.clip_counter += 1;
        let out_dir = self.project_root.join(".mycelium/captures");
        let mut report = encode_clip_artifacts(
            &out_dir,
            &clip_id,
            width,
            height,
            fps,
            ticks_captured.max(1),
            &rgba_frames,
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
                report.gpu_frame_ms = status.gpu_frame_ms.map(|ms| ms as f32);
                report.drawn_triangles = status.drawn_triangles;
            }
        }
        Ok(report)
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    const fn step_once_check_only(&self) -> Option<mycelium_ecs::StepOutcome> {
        None
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    #[allow(clippy::too_many_arguments)]
    fn step_target_for_clip(
        &mut self,
        target: Option<&str>,
        is_live: bool,
        probe_fn: Option<fn(&mut SystemCtx<'_>, u64) -> Option<mycelium_api::ProbeOutcome>>,
        include_audio: bool,
        tick_hz: u32,
        cs: f32,
        width: u32,
        height: u32,
        frame_stride: u64,
        step_i: u64,
        #[cfg(feature = "render-3d")] camera_pose: Option<&mycelium_render::AgentCameraPose>,
        live_bridge: Option<&mut mycelium_render::RenderBridge>,
        bouncer: &mut mycelium_render::OfflineAudioMixer,
        audio_assets: &mut mycelium_render::AssetSource,
        rgba_frames: &mut Vec<Vec<u8>>,
    ) -> Result<bool, String> {
        if is_live {
            let outcome = self.step_once();
            if let Some(bot) = probe_fn {
                let t = self.world.tick();
                let mut ctx = SystemCtx::new(&mut self.world);
                let _ = bot(&mut ctx, t);
            }
            if include_audio {
                bouncer.mix_world_tick(
                    self.world.tick(),
                    tick_hz,
                    &self.world,
                    cs,
                    Some(audio_assets),
                );
            }
            if step_i.is_multiple_of(frame_stride) {
                let active_bridge = match live_bridge {
                    Some(b) => Some(b),
                    None => self.headless_render.as_mut(),
                };
                let frame = capture_frame_or_fallback(
                    active_bridge,
                    &self.world,
                    width,
                    height,
                    #[cfg(feature = "render-3d")]
                    camera_pose,
                );
                rgba_frames.push(frame);
            }
            Ok(matches!(outcome, mycelium_ecs::StepOutcome::Ok { .. }))
        } else {
            let fork_id = target.expect("checked not live");
            let outcome = {
                let fk = self
                    .forks
                    .get_mut(fork_id)
                    .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                self.world_manager.physics.sync_from_world(fk);
                self.world_manager.nav.sync_dynamic_blockers(fk);
                let out = self
                    .sim
                    .step_tick(fk, &self.world_manager, &self.world_manager, true);
                if let Some(bot) = probe_fn {
                    let t = fk.tick();
                    let mut ctx = SystemCtx::new(fk);
                    let _ = bot(&mut ctx, t);
                }
                if include_audio {
                    bouncer.mix_world_tick(fk.tick(), tick_hz, fk, cs, Some(audio_assets));
                }
                out
            };
            if step_i.is_multiple_of(frame_stride) {
                let fk = self.forks.get(fork_id).expect("checked");
                let active_bridge = match live_bridge {
                    Some(b) => Some(b),
                    None => self.headless_render.as_mut(),
                };
                let frame = capture_frame_or_fallback(
                    active_bridge,
                    fk,
                    width,
                    height,
                    #[cfg(feature = "render-3d")]
                    camera_pose,
                );
                rgba_frames.push(frame);
            }
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
            Ok(matches!(outcome, mycelium_ecs::StepOutcome::Ok { .. }))
        }
    }
}

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
pub(crate) fn capture_frame_or_fallback(
    bridge: Option<&mut mycelium_render::RenderBridge>,
    world: &World,
    width: u32,
    height: u32,
    #[cfg(feature = "render-3d")] camera_pose: Option<&mycelium_render::AgentCameraPose>,
) -> Vec<u8> {
    let expected = (width as usize) * (height as usize) * 4;
    if let Some(b) = bridge {
        #[cfg(feature = "render-3d")]
        if let Some(pose) = camera_pose {
            let saved = b.last_agent_rgba.take();
            let ok = b.observe_view(
                world,
                None,
                pose,
                mycelium_render::ObservePreset::Single,
                width,
                height,
                &[mycelium_render::ObserveChannel::Rgb],
                &[],
            );
            let captured = b.last_agent_rgba.take();
            b.last_agent_rgba = saved;
            if ok.is_ok()
                && let Some((cw, ch, px)) = captured
                && cw == width
                && ch == height
                && px.len() == expected
            {
                return px;
            }
        }
        if let Ok(px) = b.render_offscreen_rgba8(world, width, height, 1.0)
            && px.len() == expected
        {
            return px;
        }
    }
    vec![24u8; expected]
}

#[cfg(feature = "render-3d")]
pub(crate) fn build_agent_pose_from_args(
    args: &Json,
    focus: &mycelium_protocol::DirectorFocusState,
    world: Option<&World>,
    chunk_size: f32,
) -> mycelium_render::AgentCameraPose {
    let pose_src = args
        .get("pose")
        .or_else(|| args.get("camera"))
        .filter(|v| v.is_object())
        .unwrap_or(args);
    let get_field = |key: &str| pose_src.get(key).or_else(|| args.get(key));

    let fov_y_degrees = get_field("fov_y")
        .or_else(|| get_field("fov_y_degrees"))
        .and_then(Json::as_f64)
        .map_or(60.0, |v| (v as f32).clamp(5.0, 170.0));
    let explicit_ortho_height = get_field("ortho_height")
        .and_then(Json::as_f64)
        .map(|v| (v as f32).max(0.5));
    let ortho_height = explicit_ortho_height.unwrap_or(16.0);

    let find_pin = |pin_name: &str| {
        focus.pins.iter().find(|p| {
            p.name == pin_name || p.name.trim_start_matches('@') == pin_name.trim_start_matches('@')
        })
    };
    let find_zone = |zone_name: &str| {
        focus.zones.iter().find(|z| {
            z.name == zone_name
                || z.name.trim_start_matches('@') == zone_name.trim_start_matches('@')
        })
    };

    if let Some(orbit) = get_field("orbit").and_then(Json::as_object) {
        let look_at = if let Some(pin_name) = orbit.get("pin").and_then(Json::as_str)
            && let Some(pin) = find_pin(pin_name)
        {
            WorldPos3d::new(pin.chunk, pin.local_pos)
        } else if let Some(raw_id) = orbit.get("entity").and_then(Json::as_u64)
            && let Some(eid) = EntityId::from_raw(raw_id)
            && let Some(w) = world
            && let Some(wt) = w.get_component::<WorldTransform3d>(eid)
        {
            WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, chunk_size)
        } else if let Some(center) =
            parse_json_vec3(orbit.get("center").or_else(|| orbit.get("target")))
        {
            let c = parse_json_chunk(orbit.get("chunk")).unwrap_or(ChunkCoord::ZERO);
            WorldPos3d::from_chunk_and_local_normalized(c, center, chunk_size)
        } else {
            WorldPos3d::new(focus.camera_chunk, Vec3::new(16.0, 0.5, 16.0))
        };

        let parse_angle = |val: Option<&Json>, default_rad: f32| -> f32 {
            let Some(raw) = val.and_then(Json::as_f64).map(|f| f as f32) else {
                return default_rad;
            };
            if !raw.is_finite() {
                return default_rad;
            }
            if orbit
                .get("degrees")
                .and_then(Json::as_bool)
                .unwrap_or(false)
                || raw.abs() > core::f32::consts::TAU
            {
                raw.to_radians()
            } else {
                raw
            }
        };
        let yaw = orbit
            .get("yaw_deg")
            .and_then(Json::as_f64)
            .map(|d| (d as f32).to_radians())
            .or_else(|| {
                orbit
                    .get("yaw_rad")
                    .and_then(Json::as_f64)
                    .map(|r| r as f32)
            })
            .unwrap_or_else(|| parse_angle(orbit.get("yaw"), 0.0));
        let pitch = orbit
            .get("pitch_deg")
            .and_then(Json::as_f64)
            .map(|d| (d as f32).to_radians())
            .or_else(|| {
                orbit
                    .get("pitch_rad")
                    .and_then(Json::as_f64)
                    .map(|r| r as f32)
            })
            .unwrap_or_else(|| parse_angle(orbit.get("pitch"), 0.35))
            .clamp(-1.5, 1.5);
        let distance = orbit
            .get("distance")
            .and_then(Json::as_f64)
            .unwrap_or(6.0)
            .max(0.25) as f32;
        let offset = Vec3::new(
            pitch.cos() * yaw.sin(),
            pitch.sin(),
            pitch.cos() * yaw.cos(),
        ) * distance;
        let eye = look_at.add_offset(offset, chunk_size);
        return mycelium_render::AgentCameraPose {
            eye,
            look_at,
            up: Vec3::Y,
            fov_y_degrees,
            orthographic: false,
            ortho_height,
            near: 0.1,
            far: 2000.0,
        };
    }

    if let Some(pin_name) = get_field("pin").and_then(Json::as_str)
        && let Some(pin) = find_pin(pin_name)
    {
        let look_at = WorldPos3d::new(pin.chunk, pin.local_pos);
        let eye = look_at.add_offset(Vec3::new(4.0, 3.5, 6.0), chunk_size);
        return mycelium_render::AgentCameraPose {
            eye,
            look_at,
            up: Vec3::Y,
            fov_y_degrees,
            orthographic: false,
            ortho_height: explicit_ortho_height.unwrap_or(12.0),
            near: 0.1,
            far: 2000.0,
        };
    }

    if let Some(zone_name) = get_field("zone").and_then(Json::as_str)
        && let Some(zone) = find_zone(zone_name)
    {
        let look_at = WorldPos3d::new(zone.center_chunk, zone.center_local);
        let span = (zone.half_extents.x.max(zone.half_extents.z) * 2.5).max(8.0);
        let eye = look_at.add_offset(Vec3::new(span * 0.45, span * 0.45, span * 0.65), chunk_size);
        return mycelium_render::AgentCameraPose {
            eye,
            look_at,
            up: Vec3::Y,
            fov_y_degrees,
            orthographic: false,
            ortho_height: explicit_ortho_height.unwrap_or(span),
            near: 0.1,
            far: 2000.0,
        };
    }

    let eye_chunk = parse_json_chunk(get_field("eye_chunk"))
        .or_else(|| parse_json_chunk(get_field("chunk")))
        .unwrap_or(ChunkCoord::ZERO);
    let look_chunk = parse_json_chunk(get_field("look_at_chunk")).unwrap_or(eye_chunk);

    let parse_pos_val = |val: Option<&Json>, default_chunk: ChunkCoord| -> Option<WorldPos3d> {
        let v = val?;
        if let Some(name) = v.as_str() {
            if let Some(pin) = find_pin(name) {
                return Some(WorldPos3d::new(pin.chunk, pin.local_pos));
            }
            if let Some(zone) = find_zone(name) {
                return Some(WorldPos3d::new(zone.center_chunk, zone.center_local));
            }
        }
        if let Some(vec) = parse_json_vec3(Some(v)) {
            return Some(WorldPos3d::from_chunk_and_local_normalized(
                default_chunk,
                vec,
                chunk_size,
            ));
        }
        let obj = v.as_object()?;
        let c = parse_json_chunk(obj.get("chunk")).unwrap_or(default_chunk);
        let l = parse_json_vec3(obj.get("local").or_else(|| obj.get("pos")))?;
        Some(WorldPos3d::from_chunk_and_local_normalized(
            c, l, chunk_size,
        ))
    };

    let look_at = parse_pos_val(
        get_field("look_at").or_else(|| get_field("look_at_local")),
        look_chunk,
    )
    .unwrap_or_else(|| WorldPos3d::new(eye_chunk, Vec3::new(16.0, 0.5, 16.0)));
    let eye = parse_pos_val(
        get_field("eye").or_else(|| get_field("eye_local")),
        eye_chunk,
    )
    .unwrap_or_else(|| look_at.add_offset(Vec3::new(6.0, 5.0, 8.0), chunk_size));

    mycelium_render::AgentCameraPose {
        eye,
        look_at,
        up: Vec3::Y,
        fov_y_degrees,
        orthographic: false,
        ortho_height,
        near: 0.1,
        far: 2000.0,
    }
}
