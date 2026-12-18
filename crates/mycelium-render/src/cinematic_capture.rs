//! Offline stills and frame sequences. Only the graphics device is shared with play.
use crate::{
    AssetSource, ChunkSceneTable, ChunkUploadBudget, DecalAtlasRegistry, FloatingOriginTracker,
    GlbModelRegistry, PbrMaterialRegistry, PoseInterpolator, RenderDevice, SceneExtractor,
    ShaderRegistry, chunk_gpu::prepare_chunk_visual_meshes, extract_fx::{entity_flags, visit},
    glb_loader::GlbKey,
};
use mycelium_api::{ChunkVisualMesh, Component, Mesh3d, Ocean3d, SkyLayer3d, WorldHost};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags};
use sgl_3d::{
    Aperture, CaptureRequest, CaptureSession, FrameInput, PreparedModelOptions, Scene,
    settings::Settings,
};
use std::{num::NonZeroU16, time::Duration};

#[derive(Clone, Copy, Debug)]
pub struct CinematicCaptureConfig {
    pub width: u32,
    pub height: u32,
    pub samples: u16,
    pub shutter_seconds: Option<f32>,
    pub aperture_radius: Option<f32>,
    pub focus_distance: Option<f32>,
    pub export_hdr: bool,
}

pub struct CinematicStillResult {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
    pub hdr_rgb: Option<Vec<[f32; 3]>>,
}

pub struct CinematicCapturer<'a> {
    session: CaptureSession,
    config: CinematicCaptureConfig,
    output: wgpu::TextureView,
    state: CaptureState<'a>,
}

struct CaptureState<'a> {
    gpu: &'a RenderDevice,
    settings: Settings,
    assets: AssetSource,
    origin: FloatingOriginTracker,
    chunks: ChunkSceneTable,
    extractor: SceneExtractor,
    decals: DecalAtlasRegistry,
    glbs: GlbModelRegistry,
    materials: PbrMaterialRegistry,
    shaders: ShaderRegistry,
    loaded_shaders: Vec<AssetId>,
    last_seconds: Option<f64>,
}

impl<'a> CinematicCapturer<'a> {
    /// Supply a private asset source pointing at the project or bundle.
    pub fn new(
        gpu: &'a RenderDevice,
        assets: AssetSource,
        chunk_size: f32,
        settings: Settings,
        mut config: CinematicCaptureConfig,
    ) -> Result<Self, String> {
        config.samples = config.samples.max(1);
        let limit = gpu.device.limits().max_texture_dimension_2d;
        let size = [config.width, config.height];
        if size.iter().any(|v| !(1..=limit).contains(v)) {
            return Err("invalid capture dimensions".into());
        }
        let mut scene = Scene::new(&gpu.device, &gpu.queue);
        let chunks = ChunkSceneTable::new(&mut scene, &gpu.device, &gpu.queue)?;
        let extractor = SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue)?;
        let session = CaptureSession::new(
            &gpu.device,
            &gpu.queue,
            scene,
            wgpu::TextureFormat::Rgba8Unorm,
            size,
            &settings,
        )
        .map_err(|e| e.to_string())?;
        let (_, output) =
            gpu.create_offscreen_rgba8_target(config.width, config.height, "cinematic output");
        Ok(Self {
            session,
            config,
            output,
            state: CaptureState {
                gpu,
                assets,
                settings,
                chunks,
                extractor,
                origin: FloatingOriginTracker::new(ChunkCoord::ZERO, chunk_size),
                decals: DecalAtlasRegistry::new(),
                glbs: GlbModelRegistry::new(),
                materials: PbrMaterialRegistry::new(),
                shaders: ShaderRegistry::new(),
                loaded_shaders: Vec::new(),
                last_seconds: None,
            },
        })
    }

    pub fn upload_procedural_model(
        &mut self,
        path: &str,
        meshes: &[(String, ChunkVisualMesh)],
    ) -> Result<(), String> {
        let state = &mut self.state;
        let id = state.assets.register_path(path);
        state.extractor.upload_procedural_model(
            self.session.scene(),
            state.gpu,
            &mut state.assets,
            &mut state.materials,
            id,
            meshes,
        )
    }

    /// Admit or replace a streamed level chunk's visual geometry in the private capture scene.
    pub fn upload_chunk(
        &mut self,
        coord: ChunkCoord,
        generation: u64,
        meshes: &[ChunkVisualMesh],
    ) -> Result<(), String> {
        let state = &mut self.state;
        let scene = self.session.scene();
        let default_mat = state.chunks.default_material();
        let mut submeshes = Vec::with_capacity(meshes.len());
        for mesh in meshes {
            let mat = state.materials.resolve_for_chunk_mesh(
                &mut state.assets,
                scene,
                &state.gpu.device,
                &state.gpu.queue,
                mesh,
                default_mat,
            )?;
            submeshes.push((mesh.clone(), mat));
        }
        let prepared = prepare_chunk_visual_meshes(
            coord,
            generation,
            &submeshes,
            PreparedModelOptions {
                ray_data: scene.ray_data(),
            },
        )?;
        state.chunks.queue(prepared);
        state.chunks.flush(
            scene,
            &state.gpu.device,
            &state.gpu.queue,
            coord,
            state.origin.render_origin_chunk,
            state.origin.chunk_size,
            ChunkUploadBudget {
                max_chunks_per_frame: usize::MAX,
                max_bytes_per_frame: usize::MAX,
                max_static_edits_per_frame: usize::MAX,
            },
        )?;
        Ok(())
    }

    /// Evict a chunk from the private capture scene.
    pub fn remove_chunk(&mut self, coord: ChunkCoord) -> Result<bool, String> {
        self.state
            .chunks
            .evict_chunk(self.session.scene(), coord)
    }

    /// Settle dynamic GI and persistent GPU simulations at a preview resolution before capturing.
    /// Wraps `sgl_3d::CaptureSession::warmup` (`f0d34df0`).
    pub async fn warmup_async<'w>(
        &mut self,
        times: &[f64],
        preview_size: [u32; 2],
        mut world_at: impl FnMut(f64) -> Result<&'w World, String>,
    ) -> Result<(), String> {
        if times.is_empty() {
            return Ok(());
        }
        let mut worlds = Vec::with_capacity(times.len());
        for &t in times {
            worlds.push(world_at(t)?);
        }
        let state = &mut self.state;
        state.prepare(self.session.scene(), &worlds).await?;
        let mut step_index = 0usize;
        let mut prev_time: Option<f64> = None;
        let result = self
            .session
            .warmup(times, preview_size, |scene, sample| -> Result<FrameInput, String> {
                let world = worlds[step_index.min(worlds.len() - 1)];
                step_index += 1;
                let dt = prev_time
                    .map(|p| (sample.seconds - p).max(0.) as f32)
                    .unwrap_or(0.);
                prev_time = Some(sample.seconds);
                let sim_dt = if sample.is_first() && dt.is_finite() && dt > 0. {
                    dt
                } else {
                    0.
                };
                state.extract(
                    scene,
                    world,
                    preview_size,
                    sample.seconds,
                    sample.is_first(),
                    sim_dt,
                )
            })
            .await;
        result.map_err(|e| e.to_string())?;
        let scene = self.session.scene();
        state.extractor.particles.finish();
        state
            .extractor
            .water
            .finish(scene)
            .map_err(|e| e.to_string())?;
        state
            .extractor
            .emission
            .retire_unused(scene)
            .map_err(|e| e.to_string())?;
        state.last_seconds = times.last().copied();
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn warmup<'w>(
        &mut self,
        times: &[f64],
        preview_size: [u32; 2],
        world_at: impl FnMut(f64) -> Result<&'w World, String>,
    ) -> Result<(), String> {
        pollster::block_on(self.warmup_async(times, preview_size, world_at))
    }

    /// A fixed world, including when the lens or material clock is sampled over a shutter.
    pub async fn capture_still_async(
        &mut self,
        world: &World,
        seconds: f64,
    ) -> Result<CinematicStillResult, String> {
        self.state.extractor.reset_capture_history();
        self.state.last_seconds = None;
        self.capture_frame(0, seconds, |_| Ok(world), self.config.export_hdr, 0.)
            .await
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture_still(
        &mut self,
        world: &World,
        seconds: f64,
    ) -> Result<CinematicStillResult, String> {
        pollster::block_on(self.capture_still_async(world, seconds))
    }

    /// Request snapshots at the centre of each shutter stratum, in increasing time order.
    /// With the shutter closed the callback and extraction run just once.
    pub async fn capture_sampled_async<'w>(
        &mut self,
        frame: u64,
        seconds: f64,
        world_at: impl FnMut(f64) -> Result<&'w World, String>,
    ) -> Result<CinematicStillResult, String> {
        let step_dt = self
            .state
            .last_seconds
            .map(|prev| (seconds - prev).max(0.) as f32)
            .unwrap_or(0.);
        self.capture_frame(frame, seconds, world_at, self.config.export_hdr, step_dt)
            .await
    }

    async fn capture_frame<'w>(
        &mut self,
        frame: u64,
        seconds: f64,
        mut world_at: impl FnMut(f64) -> Result<&'w World, String>,
        export_hdr: bool,
        frame_dt: f32,
    ) -> Result<CinematicStillResult, String> {
        let c = self.config;
        if !seconds.is_finite() {
            return Err("non-finite capture time".into());
        }
        if self.state.last_seconds.is_some_and(|prev| seconds < prev) {
            self.state.extractor.reset_capture_history();
        }
        let mut request =
            CaptureRequest::still(frame, seconds, NonZeroU16::new(c.samples).unwrap());
        request.shutter = c
            .shutter_seconds
            .map(Duration::try_from_secs_f32)
            .transpose()
            .map_err(|e| e.to_string())?
            .filter(|d| !d.is_zero());
        request.aperture = match (c.aperture_radius, c.focus_distance) {
            (None, _) => None,
            (Some(radius), Some(focus_distance))
                if radius.is_finite()
                    && radius >= 0.
                    && focus_distance.is_finite()
                    && focus_distance > 0. =>
            {
                Some(Aperture {
                    radius,
                    focus_distance,
                })
            }
            _ => {
                return Err(
                    "a lens requires a nonnegative radius and positive focus distance".into(),
                );
            }
        };
        // SGL evaluates synchronously. Resolve the shot's GLB variants first so even
        // a browser's first shutter sample sees the fully decoded scene.
        let mut worlds = Vec::new();
        if let Some(duration) = request.shutter {
            for i in 0..c.samples {
                let fraction = (f64::from(i) + 0.5) / f64::from(c.samples);
                worlds.push(world_at(seconds + duration.as_secs_f64() * fraction)?);
            }
        } else {
            worlds.push(world_at(seconds)?);
        }
        let state = &mut self.state;
        state.prepare(self.session.scene(), &worlds).await?;
        let mut first = None;
        let capture_result = self
            .session
            .capture(
                request,
                &self.output,
                None,
                |scene, sample| -> Result<FrameInput, String> {
                    // Per SGL CaptureSample contract: step per-frame simulations once on `is_first()`,
                    // while SGL commits persistent GPU state after `is_last()`.
                    let sim_dt = if sample.is_first() && frame_dt.is_finite() && frame_dt > 0. {
                        frame_dt
                    } else {
                        0.
                    };
                    if request.shutter.is_none()
                        && let Some(input) = first
                    {
                        return Ok(input);
                    }
                    let world = worlds[sample.index as usize];
                    let mut input = state.extract(
                        scene,
                        world,
                        [c.width, c.height],
                        sample.seconds,
                        sample.is_first(),
                        sim_dt,
                    )?;
                    let projection = input.camera.projection;
                    if request.aperture.is_some()
                        && (projection.w_axis.w != 0. || projection.z_axis.w != -1.)
                    {
                        return Err("aperture requires a perspective camera".into());
                    }
                    if let Some(look) = first {
                        input.exposure = look.exposure;
                        input.local_exposure = look.local_exposure;
                        input.bloom = look.bloom;
                        input.color_grading = look.color_grading;
                    } else {
                        first = Some(input);
                    }
                    Ok(input)
                },
            )
            .await;
        let captured = match capture_result {
            Ok(captured) => captured,
            Err(err) => {
                state.extractor.reset_capture_history();
                state.last_seconds = None;
                return Err(err.to_string());
            }
        };
        let hdr_rgb = if export_hdr {
            Some(
                captured
                    .read_hdr_async()
                    .await
                    .map_err(|e| e.to_string())?
                    .rgb,
            )
        } else {
            None
        };
        let scene = self.session.scene();
        state.extractor.particles.finish();
        state
            .extractor
            .water
            .finish(scene)
            .map_err(|e| e.to_string())?;
        state
            .extractor
            .emission
            .retire_unused(scene)
            .map_err(|e| e.to_string())?;
        state.extractor.mark_primary_frame_finished();
        state.decals.retire_bootstrap_and_stale(scene);
        state.last_seconds = Some(seconds);
        let output = sgl_3d::read_output_texture_async(
            &state.gpu.device,
            &state.gpu.queue,
            self.output.texture(),
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(CinematicStillResult {
            width: output.width,
            height: output.height,
            rgba8: output.rgba8,
            hdr_rgb,
        })
    }

    pub async fn capture_clip_frames<'w>(
        &mut self,
        start_seconds: f64,
        fps: u32,
        frames: u32,
        mut world_at: impl FnMut(f64) -> Result<&'w World, String>,
    ) -> Result<Vec<Vec<u8>>, String> {
        if fps == 0 {
            return Err("capture fps must be positive".into());
        }
        let frame_dt = 1. / fps as f32;
        let mut output = Vec::new();
        for frame in 0..frames {
            let seconds = start_seconds + f64::from(frame) / f64::from(fps);
            output.push(
                self.capture_frame(u64::from(frame), seconds, &mut world_at, false, frame_dt)
                    .await?
                    .rgba8,
            );
        }
        Ok(output)
    }
}

impl CaptureState<'_> {
    async fn prepare(&mut self, scene: &mut Scene, worlds: &[&World]) -> Result<(), String> {
        let mut keys = Vec::new();
        let mut shaders = Vec::new();
        for &world in worlds {
            self.assets.sync_arena_symbols(world.arena());
            // Match SceneExtractor mesh eligibility: preload any GLB variant that extraction can
            // request (including entities with VISIBLE set and ENABLED cleared).
            if let Some(mesh_cid) = world.component_id_by_slug(Mesh3d::SCHEMA.slug) {
                world.for_each_read_pages(&[mesh_cid], &[], &mut |entities, cols| {
                    let sz = Mesh3d::SCHEMA.size;
                    for (i, &entity) in entities.iter().enumerate() {
                        let flags = entity_flags(world, entity);
                        let m = Mesh3d::read_component_bytes(&cols[0][i * sz..(i + 1) * sz]);
                        if m.primitive_kind == 3
                            && (flags.contains(EntityFlags::VISIBLE) || m.shadow_only)
                            && self.extractor.registered_asset_model(m.asset).is_none()
                        {
                            let key = GlbKey::from(&m);
                            if self.glbs.get_variant(key).is_none() && !keys.contains(&key) {
                                keys.push(key);
                                shaders.push(key.shader);
                            }
                        }
                    }
                });
            }
            visit(world, true, |_, o: Ocean3d, _, _| {
                if o.active {
                    shaders.push(o.shader);
                }
            });
            if let Some(cid) = world.component_id_by_slug(SkyLayer3d::SCHEMA.slug) {
                world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
                    let sz = SkyLayer3d::SCHEMA.size;
                    for i in 0..entities.len() {
                        let sl = SkyLayer3d::read_component_bytes(&cols[0][i * sz..(i + 1) * sz]);
                        if sl.enabled && !sl.shader.is_none() {
                            shaders.push(sl.shader);
                        }
                    }
                });
            }
        }
        for id in shaders {
            if id.is_none() || self.loaded_shaders.contains(&id) {
                continue;
            }
            let source = self.assets.load_utf8(id).map_err(|e| e.to_string())?;
            let label = self.assets.resolve_path(id).unwrap_or("capture");
            if source.contains("fn sky_layer") {
                self.shaders
                    .register_or_reload_sky_layer(scene, id, label, &source)
                    .map_err(|e| e.to_string())?;
            } else {
                self.shaders
                    .register_or_reload_surface_shader(scene, &self.gpu.queue, id, label, &source)
                    .map_err(|e| e.to_string())?;
            }
            self.loaded_shaders.push(id);
        }
        for key in keys {
            self.glbs
                .load_variant_async(
                    scene,
                    &self.gpu.device,
                    &self.gpu.queue,
                    &mut self.assets,
                    key,
                )
                .await?;
        }
        self.glbs
            .bind_pending_shaders(&mut self.shaders, scene, &self.gpu.queue)?;
        let camera = self.extractor.find_primary_camera_chunk(worlds[0]);
        if let Some(delta) = self.origin.update(camera) {
            scene
                .move_origin(&self.gpu.device, &self.gpu.queue, delta)
                .map_err(|e| e.to_string())?;
            self.extractor.on_origin_moved(delta);
        }
        Ok(())
    }

    fn sync_fx(&mut self, scene: &mut Scene, world: &World, sim_dt: f32) -> Result<(), String> {
        let interp = PoseInterpolator::default();
        self.extractor
            .water
            .sync(
                world,
                &self.origin,
                &interp,
                1.,
                scene,
                self.gpu,
                &self.glbs,
                &mut self.materials,
                &mut self.shaders,
                self.settings.ocean,
                sim_dt,
            )
            .map_err(|e| e.to_string())?;
        self.extractor.sync_scene_fx(
            world,
            &self.origin,
            scene,
            self.gpu,
            &self.glbs,
            &mut self.materials,
            &mut self.assets,
            sim_dt,
        )
    }

    fn extract(
        &mut self,
        scene: &mut Scene,
        world: &World,
        size: [u32; 2],
        seconds: f64,
        first_sample: bool,
        sim_dt: f32,
    ) -> Result<FrameInput, String> {
        let interp = PoseInterpolator::default();
        let mut input = self.extractor.extract_primary_frame(
            world,
            scene,
            &self.gpu.device,
            &self.gpu.queue,
            &self.origin,
            &interp,
            &mut self.decals,
            Some(&mut self.glbs),
            &mut self.assets,
            &self.settings,
            1.,
            size,
            None,
            seconds,
            0.,
            first_sample,
        )?;
        self.sync_fx(scene, world, sim_dt)?;
        self.shaders.apply_sky_layer(world, scene, &mut input, false);
        Ok(input)
    }
}
