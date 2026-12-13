//! Phase 3 multimodal visual, pixel-picking, and fixed-`dt` video/audio capture tools:
//! `observe_view`, `pick_pixel`, and `capture_clip` (`AGT-7`, `REN-11`, `REN-12`, `CAP-1`..`CAP-6`).

#[cfg(feature = "render-3d")]
use glam::Vec3;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_api::SystemCtx;
#[cfg(feature = "render-3d")]
use mycelium_api::{WorldPos3d, WorldTransform3d};
#[cfg(any(
    feature = "render-3d",
    all(feature = "client", not(target_arch = "wasm32"))
))]
use mycelium_ecs::World;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_protocol::TacticalStep;
#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
use mycelium_protocol::ToolContent;
use mycelium_protocol::ToolOutcome;
#[cfg(feature = "render-3d")]
use mycelium_schema::{ChunkCoord, EntityId};
use serde_json::Value as Json;
#[cfg(feature = "render-3d")]
use serde_json::json;

use crate::runtime::EngineRuntime;
#[cfg(feature = "render-3d")]
use crate::tools::{parse_json_chunk, parse_json_vec3};

#[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
fn flush_capture_chunks(
    bridge: &mut mycelium_render::RenderBridge,
    camera_chunk: ChunkCoord,
) -> Result<(), String> {
    bridge.chunks.flush_workers_blocking();
    while bridge.chunks.pending_count() > 0 {
        let pending = bridge.chunks.pending_count();
        let stats = bridge.chunks.flush(
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            camera_chunk,
            bridge.origin.render_origin_chunk,
            bridge.origin.chunk_size,
            bridge.chunk_budget,
        )?;
        if stats.remaining_pending >= pending {
            return Err("Chunk upload budget cannot admit the capture scene".into());
        }
    }
    Ok(())
}

impl EngineRuntime {
    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    pub(crate) fn capture_directory(&self, args: &Json) -> std::path::PathBuf {
        let root = self.project_root.join(".mycelium/captures");
        match args.get("target").and_then(Json::as_str) {
            None | Some("live") => root,
            // A fork can share tick and clip numbers with the live world. Its
            // user-provided name must never be interpreted as a filesystem path.
            Some(id) => root
                .join("forks")
                .join(blake3::hash(id.as_bytes()).to_hex().as_str()),
        }
    }

    #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
    fn observation_size(args: &Json) -> (u32, u32) {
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

        (width, height)
    }

    #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
    pub(crate) fn new_observation_bridge(
        &mut self,
        args: &Json,
    ) -> Result<mycelium_render::RenderBridge, String> {
        let (width, height) = Self::observation_size(args);
        let mut bridge = mycelium_render::RenderBridge::new_headless(
            width,
            height,
            self.world_manager.chunk_size,
        )?;
        self.configure_render_bridge(&mut bridge);
        Ok(bridge)
    }

    /// Render the independent offscreen `AgentView` camera (`AGT-7`, `REN-11`, `CAP-2`, `CAP-3`).
    pub(crate) fn tool_observe_view(
        &mut self,
        args: &Json,
        source: Option<&Self>,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
        {
            use base64::Engine as _;
            use mycelium_render::{
                ObserveChannel, ObservePinMarker, ObservePreset, ObserveZoneMarker, RenderBridge,
            };

            let cs = self.world_manager.chunk_size;
            let (width, height) = Self::observation_size(args);

            let pose = {
                let target_world = &self.world;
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

            let observe =
                |rt: &mut Self, bridge: &mut RenderBridge, mode, passes: &[ObserveChannel]| {
                    rt.world_manager.physics.sync_from_world(&rt.world);
                    rt.sync_chunks_to_render_bridge(bridge)?;
                    // An offline capture may be the only frame rendered for a
                    // source. Admit the full scene before sampling any pixels.
                    flush_capture_chunks(bridge, pose.eye.chunk)?;
                    bridge.observe_view_with_hud_and_zones(
                        &rt.world,
                        Some(&rt.world_manager),
                        &pose,
                        mode,
                        width,
                        height,
                        passes,
                        &pins,
                        include_hud,
                        &zones,
                    )
                };

            // Chunk generations and entity IDs are local to a simulation. The
            // fork, its live baseline and a Director preview can all have the
            // same IDs but entirely different geometry. Cross that boundary
            // with pixels only, never a shared scene or upload cache.
            let detached = |rt: &Self, mode, passes: &[ObserveChannel], previous| {
                let mut snapshot = rt.prepare_fork(&Json::Null, false)?()?;
                let mut bridge = RenderBridge::new_headless(width, height, cs)?;
                snapshot.configure_render_bridge(&mut bridge);
                bridge.last_agent_rgba = previous;
                let output = observe(&mut snapshot, &mut bridge, mode, passes)?;
                Ok::<_, String>((output, bridge.last_agent_rgba.take()))
            };
            let render = |rt: &mut Self, bridge: &mut RenderBridge| {
                if rt.is_inspecting_history() {
                    // The window is still drawing the historical frame. Live
                    // observations must not replace its camera, meshes or poses.
                    let previous = if preset == ObservePreset::BeforeAfter {
                        bridge.last_agent_rgba.clone()
                    } else {
                        None
                    };
                    let (output, rgba) = detached(rt, preset, &channels, previous)?;
                    if rgba.is_some() {
                        bridge.last_agent_rgba = rgba;
                    }
                    return Ok(output);
                }
                if let Some(before) = source
                    && preset == ObservePreset::BeforeAfter
                {
                    let (baseline, _) = detached(before, ObservePreset::Single, &channels, None)?;
                    return observe(rt, bridge, ObservePreset::Single, &channels)?
                        .compare_to(&baseline);
                }
                observe(rt, bridge, preset, &channels)
            };
            let output = if let Some(bridge) = live_bridge {
                render(self, bridge)?
            } else {
                let mut bridge = if let Some(bridge) = self.headless_render.take() {
                    bridge
                } else {
                    self.new_observation_bridge(args)?
                };
                let result = render(self, &mut bridge);
                self.headless_render = Some(bridge);
                result?
            };
            let observed_tick = self.world.tick();
            self.agent_view_updated = true;

            let out_dir = self.capture_directory(args);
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
            let _ = (args, source);
            Err("observe_view requires native `client` + `render-3d` features".into())
        }
    }

    /// Resolve exact `(EntityId, WorldPos, normal, material, Lineage)` at pixel `(x, y)` (`REN-12`).
    pub(crate) fn tool_pick_pixel(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        #[cfg(feature = "render-3d")]
        {
            use mycelium_render::{AgentCameraPose, pick_pixel_with_world};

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
                let world_ref = &self.world;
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

            let director = view == "director" && self.is_inspecting_history();
            let (world, manager) = if director {
                self.viewed_parts()
            } else {
                self.world_manager.physics.sync_from_world(&self.world);
                (&self.world, &self.world_manager)
            };
            let picked = pick_pixel_with_world(x, y, width, height, &pose, manager, world);

            let picked_json = picked.map(|hit| {
                json!({
                    "entity": hit.entity.map(EntityId::raw),
                    "chunk": [hit.world_pos.chunk.x, hit.world_pos.chunk.y, hit.world_pos.chunk.z],
                    "local_pos": [hit.world_pos.local.x, hit.world_pos.local.y, hit.world_pos.local.z],
                    "normal": [hit.normal.x, hit.normal.y, hit.normal.z],
                    "material": hit.material,
                    "lineage": if director { self.resolve_viewed_lineage_info(hit.lineage) } else { self.resolve_lineage_info(hit.lineage) },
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
    pub(crate) fn prepare_capture_bridge(
        &mut self,
        live: Option<&mut mycelium_render::RenderBridge>,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let prepare = |rt: &mut Self, bridge: &mut mycelium_render::RenderBridge| {
            #[cfg(feature = "render-3d")]
            {
                bridge.set_gpu_timing_enabled(true);
                rt.sync_chunks_to_render_bridge(bridge)?;
                if bridge.surface_physical_size().is_none() {
                    flush_capture_chunks(bridge, rt.primary_anchor_chunk())?;
                }
            }
            #[cfg(not(feature = "render-3d"))]
            rt.sync_dirty_assets_to_bridge(bridge);
            Ok(())
        };
        if let Some(bridge) = live {
            return prepare(self, bridge);
        }
        let mut bridge = match self.headless_render.take() {
            Some(bridge) => bridge,
            None => {
                let mut bridge = mycelium_render::RenderBridge::new_headless(
                    width,
                    height,
                    self.world_manager.chunk_size,
                )?;
                self.configure_render_bridge(&mut bridge);
                bridge
            }
        };
        let result = prepare(self, &mut bridge);
        self.headless_render = Some(bridge);
        result
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    pub(crate) fn add_clip_telemetry(
        &mut self,
        live: Option<&mut mycelium_render::RenderBridge>,
        report: &mut mycelium_render::ClipCaptureReport,
    ) {
        #[cfg(feature = "render-3d")]
        if let Some(bridge) = live.or(self.headless_render.as_mut()) {
            let status = bridge.render_status();
            report.gpu_frame_ms = status.gpu_frame_ms.map(|ms| ms as f32);
            report.drawn_triangles = status.drawn_triangles;
        }
        #[cfg(not(feature = "render-3d"))]
        let _ = (live, report);
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    pub(crate) fn execute_clip_capture(
        &mut self,
        args: &Json,
        mut live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<mycelium_render::ClipCaptureReport, String> {
        use mycelium_render::{AssetSource, OfflineAudioMixer, encode_clip_artifacts};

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

        #[cfg(feature = "render-3d")]
        let camera_pose = args.get("camera").filter(|v| !v.is_null()).map(|cam_val| {
            build_agent_pose_from_args(cam_val, &self.director_focus, Some(&self.world), cs)
        });

        self.prepare_capture_bridge(live_bridge.as_deref_mut(), width, height)?;

        let mut audio_assets = AssetSource::with_project_root(&self.project_root);
        if let Some(ref reader) = self.bundle_reader {
            audio_assets.set_bundle(reader.clone());
        }

        let mut bouncer = OfflineAudioMixer::new();
        let mut rgba_frames = Vec::new();
        {
            let w_ref = &self.world;
            bouncer.sync_cursor_to_world(w_ref);
        }

        let mut ticks_captured = 0u64;

        // 1. If a tactical `sequence` was provided, step it tick-by-tick while capturing frames & audio.
        if let Some(ref steps) = sequence_steps {
            let pins = self.director_focus.pins.clone();
            let default_actor = {
                let w = &self.world;
                crate::tools_qa::find_default_mover_actor(w)
            };

            'seq_loop: for step in steps {
                if ticks_captured >= duration_ticks {
                    break;
                }
                match step {
                    TacticalStep::Assert { predicate } => {
                        let w = &self.world;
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
                            self.step_target_for_clip(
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
                            let w = &self.world;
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
                        let report = {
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
                        };
                        self.checkpoint_director_edit();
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
            self.step_target_for_clip(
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
        }

        if rgba_frames.is_empty() {
            let active_bridge = match live_bridge.as_deref_mut() {
                Some(b) => Some(b),
                None => self.headless_render.as_mut(),
            };
            let frame = capture_frame_or_fallback(
                active_bridge,
                &self.world,
                width,
                height,
                #[cfg(feature = "render-3d")]
                camera_pose.as_ref(),
            );
            rgba_frames.push(frame);
        }

        let clip_id = format!("clip_{}", self.clip_counter);
        self.clip_counter += 1;
        let out_dir = self.capture_directory(args);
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

        self.add_clip_telemetry(live_bridge, &mut report);
        Ok(report)
    }

    #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
    #[allow(clippy::too_many_arguments)]
    fn step_target_for_clip(
        &mut self,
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
    ) -> Result<(), String> {
        if let mycelium_ecs::StepOutcome::Panicked {
            system_slug,
            message,
        } = self.step_once()
        {
            return Err(format!(
                "clip capture stopped in `{system_slug}`: {message}"
            ));
        }
        if let Some(bot) = probe_fn {
            let t = self.world.tick();
            let mut ctx = SystemCtx::new(&mut self.world);
            let _ = bot(&mut ctx, t);
            self.checkpoint_director_edit();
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
        Ok(())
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
