//! Phase 3 multimodal visual, pixel-picking, and fixed-`dt` video/audio capture tools:
//! `observe_view`, `pick_pixel`, and `capture_clip` (`AGT-7`, `REN-11`, `REN-12`, `CAP-1`..`CAP-6`).

#[cfg(feature = "render-3d")]
use glam::Vec3;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_api::SystemCtx;
#[cfg(feature = "render-3d")]
use mycelium_api::WorldPos3d;
#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
use mycelium_ecs::World;
#[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
use mycelium_protocol::ToolContent;
use mycelium_protocol::ToolOutcome;
#[cfg(feature = "render-3d")]
use mycelium_schema::ChunkCoord;
#[cfg(feature = "render-3d")]
use mycelium_schema::EntityId;
use serde_json::Value as Json;
#[cfg(any(
    feature = "render-3d",
    all(feature = "client", not(target_arch = "wasm32"))
))]
use serde_json::json;

use crate::runtime::EngineRuntime;

impl EngineRuntime {
    /// Render the independent offscreen `AgentView` camera (`AGT-7`, `REN-11`, `CAP-2`, `CAP-3`).
    pub(crate) fn tool_observe_view(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        #[cfg(all(feature = "client", feature = "render-3d", not(target_arch = "wasm32")))]
        {
            use base64::Engine as _;
            use mycelium_render::{ObserveChannel, ObservePinMarker, ObservePreset, RenderBridge};

            let cs = self.world_manager.chunk_size;
            let pose = build_agent_pose_from_args(args, &self.director_focus, cs);
            self.last_agent_pose = Some(pose);

            let preset = match args.get("preset").and_then(Json::as_str) {
                Some("turntable_4") => ObservePreset::Turntable4,
                Some("ortho_top_map") => ObservePreset::OrthoTopMap,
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

            if self.headless_render.is_none() {
                let mut bridge = RenderBridge::new_headless(384, 384, cs)?;
                self.configure_render_bridge(&mut bridge);
                self.headless_render = Some(bridge);
            }
            let mut bridge = self.headless_render.take().expect("initialized");
            let sync_res = self.sync_chunks_to_render_bridge(&mut bridge);
            self.world_manager.physics.sync_from_world(&self.world);
            let obs_res = sync_res.and_then(|()| {
                bridge.observe_view_with_hud(
                    &self.world,
                    Some(&self.world_manager),
                    &pose,
                    preset,
                    384,
                    384,
                    &channels,
                    &pins,
                    include_hud,
                )
            });
            self.headless_render = Some(bridge);
            let output = obs_res?;

            let out_dir = self.project_root.join(".mycelium/captures");
            std::fs::create_dir_all(&out_dir)
                .map_err(|e| format!("creating {}: {e}", out_dir.display()))?;
            let mut saved_paths = serde_json::Map::new();
            let mut contents = Vec::new();
            let mut inline_b64 = None;

            for (ch_name, png_bytes) in &output.channels {
                let file_path =
                    out_dir.join(format!("observe_t{}_{ch_name}.png", self.world.tick()));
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
                "tick": self.world.tick(),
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
            let _ = args;
            Err("observe_view requires native `client` + `render-3d` features".into())
        }
    }

    /// Resolve exact `(EntityId, WorldPos, normal, material, Lineage)` at pixel `(x, y)` (`REN-12`).
    pub(crate) fn tool_pick_pixel(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        #[cfg(feature = "render-3d")]
        {
            use mycelium_render::{AgentCameraPose, pick_pixel};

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
            let pose = if view == "director" {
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
                self.last_agent_pose
                    .unwrap_or_else(|| build_agent_pose_from_args(args, &self.director_focus, cs))
            };

            self.world_manager.physics.sync_from_world(&self.world);
            let picked = pick_pixel(x, y, width, height, &pose, &self.world_manager).map(|hit| {
                json!({
                    "entity": hit.entity.map(EntityId::raw),
                    "chunk": [hit.world_pos.chunk.x, hit.world_pos.chunk.y, hit.world_pos.chunk.z],
                    "local_pos": [hit.world_pos.local.x, hit.world_pos.local.y, hit.world_pos.local.z],
                    "normal": [hit.normal.x, hit.normal.y, hit.normal.z],
                    "material": hit.material,
                    "lineage": self.resolve_lineage_info(hit.lineage),
                })
            });
            Ok(ToolOutcome::json(&json!({ "picked": picked })))
        }
        #[cfg(not(feature = "render-3d"))]
        {
            let _ = args;
            Err("pick_pixel requires `render-3d` feature".into())
        }
    }

    /// Deterministic fixed-`dt` video + contact sheet + offline spatial PCM audio capture (`CAP-5`, `CAP-6`).
    pub(crate) fn tool_capture_clip(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        #[cfg(all(feature = "client", not(target_arch = "wasm32")))]
        {
            use mycelium_render::{
                AssetSource, OfflineAudioMixer, RenderBridge, encode_clip_artifacts,
            };

            let target = args.get("target").and_then(Json::as_str);
            let duration_ticks = args
                .get("duration_ticks")
                .and_then(Json::as_u64)
                .ok_or_else(|| "capture_clip requires `duration_ticks`".to_string())?
                .clamp(1, 3_600);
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
            let (width, height) = (256u32, 144u32);

            if self.headless_render.is_none()
                && let Ok(mut bridge) = RenderBridge::new_headless(width, height, cs)
            {
                self.configure_render_bridge(&mut bridge);
                self.headless_render = Some(bridge);
            }
            if let Some(mut bridge) = self.headless_render.take() {
                #[cfg(feature = "render-3d")]
                let _ = self.sync_chunks_to_render_bridge(&mut bridge);
                self.headless_render = Some(bridge);
            }

            // Build a dedicated AssetSource for offline audio bouncing so audio clips load
            // from project disk or `game.bundle` even in CI environments with no GPU adapter.
            let mut audio_assets = AssetSource::with_project_root(&self.project_root);
            if let Some(ref reader) = self.bundle_reader {
                audio_assets.set_bundle(reader.clone());
            }
            register_project_audio_files(&self.project_root, &mut audio_assets);

            let mut bouncer = OfflineAudioMixer::new();
            let mut rgba_frames = Vec::new();
            let is_live = target.is_none() || target == Some("live");

            if is_live {
                bouncer.sync_cursor_to_world(&self.world);
            } else {
                let fork_id = target.expect("checked not live");
                let fk = self
                    .forks
                    .get(fork_id)
                    .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                bouncer.sync_cursor_to_world(fk);
            }

            for step_i in 0..duration_ticks {
                if is_live {
                    let _ = self.step_once();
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
                            Some(&mut audio_assets),
                        );
                    }
                    if step_i % frame_stride == 0 {
                        let frame = capture_frame_or_fallback(
                            self.headless_render.as_mut(),
                            &self.world,
                            width,
                            height,
                        );
                        rgba_frames.push(frame);
                    }
                } else {
                    let fork_id = target.expect("checked not live");
                    let fk = self
                        .forks
                        .get_mut(fork_id)
                        .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                    let _ = self
                        .sim
                        .step_tick(fk, &self.world_manager, &self.world_manager, true);
                    if let Some(bot) = probe_fn {
                        let t = fk.tick();
                        let mut ctx = SystemCtx::new(fk);
                        let _ = bot(&mut ctx, t);
                    }
                    if include_audio {
                        bouncer.mix_world_tick(fk.tick(), tick_hz, fk, cs, Some(&mut audio_assets));
                    }
                    if step_i % frame_stride == 0 {
                        let frame = capture_frame_or_fallback(
                            self.headless_render.as_mut(),
                            fk,
                            width,
                            height,
                        );
                        rgba_frames.push(frame);
                    }
                }
            }

            if rgba_frames.is_empty() {
                let frame = if is_live {
                    capture_frame_or_fallback(
                        self.headless_render.as_mut(),
                        &self.world,
                        width,
                        height,
                    )
                } else {
                    let fork_id = target.expect("checked not live");
                    let fk = self
                        .forks
                        .get(fork_id)
                        .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                    capture_frame_or_fallback(self.headless_render.as_mut(), fk, width, height)
                };
                rgba_frames.push(frame);
            }

            let clip_id = format!("clip_{}", self.clip_counter);
            self.clip_counter += 1;
            let out_dir = self.project_root.join(".mycelium/captures");
            let report = encode_clip_artifacts(
                &out_dir,
                &clip_id,
                width,
                height,
                fps,
                duration_ticks,
                &rgba_frames,
                &bouncer,
            )?;
            Ok(ToolOutcome::json(
                &serde_json::to_value(&report).map_err(|e| e.to_string())?,
            ))
        }
        #[cfg(not(all(feature = "client", not(target_arch = "wasm32"))))]
        {
            let _ = args;
            Err("capture_clip requires native `client` feature".into())
        }
    }
}

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
fn register_project_audio_files(
    project_root: &std::path::Path,
    assets: &mut mycelium_render::AssetSource,
) {
    let assets_dir = project_root.join("assets");
    if !assets_dir.is_dir() {
        return;
    }
    let mut stack = vec![assets_dir];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if matches!(
                ext.to_ascii_lowercase().as_str(),
                "wav" | "mp3" | "ogg" | "flac"
            ) && let Ok(rel) = path.strip_prefix(project_root)
                && let Some(rel_str) = rel.to_str()
            {
                let _ = assets.register_path(rel_str);
            }
        }
    }
}

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
fn capture_frame_or_fallback(
    bridge: Option<&mut mycelium_render::RenderBridge>,
    world: &World,
    width: u32,
    height: u32,
) -> Vec<u8> {
    if let Some(b) = bridge
        && let Ok(px) = b.render_offscreen_rgba8(world, width, height, 1.0)
    {
        return px;
    }
    vec![24u8; (width as usize) * (height as usize) * 4]
}

#[cfg(feature = "render-3d")]
fn build_agent_pose_from_args(
    args: &Json,
    focus: &mycelium_protocol::DirectorFocusState,
    chunk_size: f32,
) -> mycelium_render::AgentCameraPose {
    let parse_vec3 = |val: Option<&Json>| -> Option<Vec3> {
        let arr = val?.as_array()?;
        if arr.len() != 3 {
            return None;
        }
        Some(Vec3::new(
            arr[0].as_f64()? as f32,
            arr[1].as_f64()? as f32,
            arr[2].as_f64()? as f32,
        ))
    };

    if let Some(pin_name) = args.get("pin").and_then(Json::as_str)
        && let Some(pin) = focus.pins.iter().find(|p| {
            p.name == pin_name || p.name.trim_start_matches('@') == pin_name.trim_start_matches('@')
        })
    {
        let look_at = WorldPos3d::new(pin.chunk, pin.local_pos);
        let eye = look_at.add_offset(Vec3::new(4.0, 3.5, 6.0), chunk_size);
        return mycelium_render::AgentCameraPose {
            eye,
            look_at,
            up: Vec3::Y,
            fov_y_degrees: 60.0,
            orthographic: false,
            ortho_height: 12.0,
            near: 0.1,
            far: 2000.0,
        };
    }

    let look_at = parse_vec3(args.get("look_at"))
        .map(|v| WorldPos3d::from_chunk_and_local_normalized(ChunkCoord::ZERO, v, chunk_size))
        .unwrap_or_else(|| WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(16.0, 0.5, 16.0)));
    let eye = parse_vec3(args.get("eye"))
        .map(|v| WorldPos3d::from_chunk_and_local_normalized(ChunkCoord::ZERO, v, chunk_size))
        .unwrap_or_else(|| look_at.add_offset(Vec3::new(6.0, 5.0, 8.0), chunk_size));

    mycelium_render::AgentCameraPose {
        eye,
        look_at,
        up: Vec3::Y,
        fov_y_degrees: 60.0,
        orthographic: false,
        ortho_height: 16.0,
        near: 0.1,
        far: 2000.0,
    }
}
