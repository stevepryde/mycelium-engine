//! Lazy offscreen/pip `AgentView`, `observe_view`, and single-pass multi-view bridge (`REN-11`, `CAP-1`..`CAP-3`).

use mycelium_api::SpatialQueryBackend;
use mycelium_ecs::World;

pub use crate::agent_camera::{
    AgentCameraPose, ObserveChannel, ObserveOutput, ObservePinMarker, ObservePreset,
    ObserveZoneMarker, PickedPixel, pick_pixel, pick_pixel_with_world,
};
use crate::bridge::RenderBridge;
use crate::readback::{OffscreenTarget, map_read_buffer};
use crate::staging_ring::TripleStagingRing;

pub(crate) struct AgentViewState {
    pub(crate) view: sgl_3d::View,
    pub(crate) settings: sgl_3d::settings::Settings,
    pub(crate) target: OffscreenTarget,
    pub(crate) staging_ring: TripleStagingRing,
    pub(crate) active: bool,
    pub(crate) include_hud: bool,
    pub(crate) pose: AgentCameraPose,
    pub(crate) frame_counter: u64,
}

impl AgentViewState {
    pub(crate) fn new(
        renderer_3d: &sgl_3d::Renderer,
        device: &crate::device::RenderDevice,
        width: u32,
        height: u32,
        pose: AgentCameraPose,
        active: bool,
    ) -> Result<Self, String> {
        let (w, h) = (width.max(1), height.max(1));
        let settings = sgl_3d::settings::Settings {
            antialiasing: sgl_3d::settings::Antialiasing::Smaa,
            shadow_quality: sgl_3d::settings::ShadowQuality::Low,
            ..Default::default()
        };
        let view = sgl_3d::View::new(
            renderer_3d,
            &device.device,
            &device.queue,
            wgpu::TextureFormat::Rgba8Unorm,
            [w, h],
            1.0,
            &settings,
        )
        .map_err(|err| format!("failed to create AgentView: {err}"))?;
        let target = OffscreenTarget::new(device, w, h);
        let staging_ring = TripleStagingRing::new(&device.device, w, h);
        Ok(Self {
            view,
            settings,
            target,
            staging_ring,
            active,
            include_hud: false,
            pose,
            frame_counter: 0,
        })
    }

    fn ensure_size(
        &mut self,
        device: &crate::device::RenderDevice,
        width: u32,
        height: u32,
        aa: sgl_3d::settings::Antialiasing,
    ) {
        let (w, h) = (width.max(1), height.max(1));
        self.settings.antialiasing = aa;
        if self.target.width != w || self.target.height != h {
            self.target = OffscreenTarget::new(device, w, h);
        }
        if self.active {
            self.staging_ring.resize(&device.device, w, h);
        }
        self.view
            .resize(&device.device, [w, h], 1.0, &self.settings);
    }
}

impl RenderBridge {
    /// Keep annotation captures out of the agent's comparison buffer and leave
    /// any in-flight multiview readbacks at their original dimensions.
    pub fn with_annotation_view<T>(&mut self, capture: impl FnOnce(&mut Self) -> T) -> T {
        let previous = self.last_agent_rgba.take();
        let active = if self.agent_view_active() {
            self.agent_view.take()
        } else {
            None
        };
        let result = capture(self);
        if active.is_some() {
            self.agent_view = active;
        }
        self.last_agent_rgba = previous;
        result
    }

    /// Whether `AgentView` is currently active in windowed/multi-view rendering (`REN-11`).
    #[must_use]
    pub fn agent_view_active(&self) -> bool {
        self.agent_view.as_ref().is_some_and(|av| av.active)
    }

    /// Lazily allocate or update `AgentView` state and its active flag for multi-view frames (`REN-11`).
    pub fn set_agent_view_active(
        &mut self,
        active: bool,
        pose: AgentCameraPose,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let (w, h) = (width.max(1), height.max(1));
        if self.agent_view.is_none() {
            if !active {
                return Ok(());
            }
            self.agent_view = Some(AgentViewState::new(
                &self.renderer_3d,
                &self.device,
                w,
                h,
                pose,
                true,
            )?);
            return Ok(());
        }
        let av = self.agent_view.as_mut().expect("checked");
        av.active = active;
        av.pose = pose;
        av.ensure_size(&self.device, w, h, sgl_3d::settings::Antialiasing::Smaa);
        Ok(())
    }

    /// Update `AgentView` pose if lazily created.
    pub fn set_agent_view_pose(&mut self, pose: AgentCameraPose) {
        if let Some(av) = &mut self.agent_view {
            av.pose = pose;
        }
    }

    /// Toggle whether `AgentView` composites game HUD (`Sprite2d`/`Text2d`, never Director UI) (`REN-11`).
    pub fn set_agent_view_include_hud(&mut self, include_hud: bool) {
        if let Some(av) = &mut self.agent_view {
            av.include_hud = include_hud;
        }
    }

    /// Whether `AgentView` currently composites game HUD overlays (`REN-11`).
    #[must_use]
    pub fn agent_view_include_hud(&self) -> bool {
        self.agent_view.as_ref().is_some_and(|av| av.include_hud)
    }

    /// Release `AgentView` GPU targets and staging ring when idle (`REN-11`).
    pub fn release_agent_view(&mut self) {
        self.agent_view = None;
    }

    /// Poll any completed non-blocking frames from `AgentView`'s [`TripleStagingRing`] (`CAP-1`).
    pub fn poll_agent_view_captures(&mut self) -> Vec<(u64, Vec<u8>)> {
        let Some(av) = &mut self.agent_view else {
            return Vec::new();
        };
        av.staging_ring.poll_completed(&self.device.device)
    }

    /// Total `wgpu::Buffer` allocations performed by `AgentView`'s staging ring (`CAP-1`).
    #[must_use]
    pub fn agent_view_staging_allocations(&self) -> Option<u64> {
        self.agent_view
            .as_ref()
            .map(|av| av.staging_ring.allocations())
    }

    /// Render `PrimaryView` to offscreen AND, if `agent_view_active()`, render `AgentView` in the
    /// exact same single `Renderer::render` pass and enqueue a staging-ring copy (`REN-11`, `CAP-1`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_primary_and_agent_offscreen(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        alpha: f32,
    ) -> Result<(Vec<u8>, Option<u64>), String> {
        pollster::block_on(
            self.render_primary_and_agent_offscreen_async(world, width, height, alpha),
        )
    }

    /// Async counterpart to [`Self::render_primary_and_agent_offscreen`].
    pub async fn render_primary_and_agent_offscreen_async(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        alpha: f32,
    ) -> Result<(Vec<u8>, Option<u64>), String> {
        let (w, h) = (width.max(1), height.max(1));
        self.sync_assets_and_dirty(world);
        let _ = self.sync_origin_from_world(world)?;
        self.audio
            .sync_from_world_with_assets(world, &self.origin, Some(&mut self.assets));
        if self
            .offscreen
            .as_ref()
            .is_none_or(|o| o.width != w || o.height != h)
        {
            self.offscreen = Some(OffscreenTarget::new(&self.device, w, h));
        }

        let target_tex = self.offscreen.as_ref().expect("allocated").texture.clone();
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let agent_frame_id = render_3d_multiview_pass(
            self,
            world,
            alpha,
            w,
            h,
            1.0,
            &target_view,
            FrameTarget::Offscreen,
        )?;

        let target = self.offscreen.as_ref().expect("allocated");
        map_read_buffer(&self.device.device, &target.readback_buf).await?;
        let mapped = target
            .readback_buf
            .slice(..)
            .get_mapped_range()
            .map_err(|err| format!("failed to map offscreen buffer: {err}"))?;
        let row_bytes = (w * 4) as usize;
        let mut pixels = Vec::with_capacity(row_bytes * h as usize);
        for row in 0..h as usize {
            let start = row * target.padded_bytes_per_row as usize;
            pixels.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        drop(mapped);
        target.readback_buf.unmap();
        Ok((pixels, agent_frame_id))
    }

    /// Render an offscreen `AgentView` observation returning PNG-encoded channels (`AGT-7`, `REN-11`, `CAP-2`, `CAP-3`).
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub fn observe_view(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
    ) -> Result<ObserveOutput, String> {
        self.observe_view_with_hud(
            world, spatial, pose, preset, width, height, channels, pins, false,
        )
    }

    /// Render an offscreen `AgentView` observation with optional Game HUD overlay (`REN-11`, `CAP-2`).
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub fn observe_view_with_hud(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
        include_hud: bool,
    ) -> Result<ObserveOutput, String> {
        self.observe_view_with_hud_and_zones(
            world,
            spatial,
            pose,
            preset,
            width,
            height,
            channels,
            pins,
            include_hud,
            &[],
        )
    }

    /// Render an offscreen `AgentView` observation with optional Game HUD overlay and `@zone`
    /// volume wireframes (`REN-11`, `CAP-2`).
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub fn observe_view_with_hud_and_zones(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
        include_hud: bool,
        zones: &[ObserveZoneMarker],
    ) -> Result<ObserveOutput, String> {
        pollster::block_on(self.observe_view_with_hud_and_zones_async(
            world,
            spatial,
            pose,
            preset,
            width,
            height,
            channels,
            pins,
            include_hud,
            zones,
        ))
    }

    /// Async counterpart to [`Self::observe_view`], portable across native and `wasm32`.
    #[allow(clippy::too_many_arguments)]
    pub async fn observe_view_async(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
    ) -> Result<ObserveOutput, String> {
        self.observe_view_with_hud_and_zones_async(
            world,
            spatial,
            pose,
            preset,
            width,
            height,
            channels,
            pins,
            false,
            &[],
        )
        .await
    }

    /// Async counterpart to [`Self::observe_view_with_hud`], portable across native and `wasm32`.
    #[allow(clippy::too_many_arguments)]
    pub async fn observe_view_with_hud_async(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
        include_hud: bool,
    ) -> Result<ObserveOutput, String> {
        self.observe_view_with_hud_and_zones_async(
            world,
            spatial,
            pose,
            preset,
            width,
            height,
            channels,
            pins,
            include_hud,
            &[],
        )
        .await
    }

    /// Async counterpart to [`Self::observe_view_with_hud_and_zones`], portable across native and `wasm32`.
    #[allow(clippy::too_many_arguments)]
    pub async fn observe_view_with_hud_and_zones_async(
        &mut self,
        world: &World,
        spatial: Option<&dyn SpatialQueryBackend>,
        pose: &AgentCameraPose,
        preset: ObservePreset,
        width: u32,
        height: u32,
        channels: &[ObserveChannel],
        pins: &[ObservePinMarker],
        include_hud: bool,
        zones: &[ObserveZoneMarker],
    ) -> Result<ObserveOutput, String> {
        crate::agent_observe::run_observe_view(
            self,
            world,
            spatial,
            pose,
            preset,
            width,
            height,
            channels,
            pins,
            zones,
            include_hud,
        )
        .await
    }

    pub(crate) async fn render_single_agent_rgba8_async(
        &mut self,
        world: &World,
        pose: &AgentCameraPose,
        width: u32,
        height: u32,
        aa: sgl_3d::settings::Antialiasing,
        include_hud: bool,
    ) -> Result<Vec<u8>, String> {
        let (w, h) = (width.max(1), height.max(1));
        self.sync_assets_and_dirty(world);
        let cam = pose.to_sgl_camera(
            self.origin.render_origin_chunk,
            self.origin.chunk_size,
            w as f32 / h as f32,
        );
        let director_eye = self.director_camera_override.map(|pose| {
            pose.eye
                .relative_to(self.origin.render_origin_chunk, self.origin.chunk_size)
        });
        let av = self.agent_view.as_mut().expect("agent_view initialized");
        let env_dynamic_gi = self.extractor.read_environment(world).dynamic_gi;
        let mut settings = self.extractor.read_graphics_settings(world).map_or_else(
            || {
                let mut s = self.settings_3d;
                s.dynamic_gi = self.base_dynamic_gi;
                s
            },
            |gs| crate::lighting::graphics_settings_to_sgl(&gs),
        );
        if !env_dynamic_gi {
            settings.dynamic_gi = sgl_3d::settings::DynamicGiQuality::Off;
        }
        av.settings.dynamic_gi = settings.dynamic_gi;
        av.settings.ocean = settings.ocean;
        av.settings.water_caustics = settings.water_caustics;
        av.settings.fog_fields = settings.fog_fields;
        let mut input = self.extractor.extract_for_secondary_camera(
            world,
            &mut self.scene,
            &self.device.device,
            &self.device.queue,
            &self.origin,
            &self.interpolator,
            &mut self.decal_atlas,
            &mut self.glb_models,
            &mut self.assets,
            &av.settings,
            director_eye,
            1.0,
            cam,
            self.elapsed_seconds,
            self.frame_time_ms,
        )?;
        self.glb_models.bind_pending_shaders(
            &mut self.shaders,
            &mut self.scene,
            &self.device.queue,
        )?;
        self.sync_water(world, settings.ocean, 0.)?;
        self.sync_scene_fx(world, 0.)?;
        self.extractor
            .emission
            .retire_unused(&mut self.scene)
            .map_err(|e| e.to_string())?;
        // Free detached water/ocean fields that no unfinished frame holds so
        // inspection-only sessions do not accumulate GPU memory.
        let _ = self.extractor.water.retire_unused(&mut self.scene);
        self.shaders
            .apply_sky_layer(world, &self.scene, &mut input, false);
        let av = self.agent_view.as_mut().expect("agent_view initialized");
        if include_hud {
            input.hdr_effect = self.shaders.frame_effect(world, &self.scene, false);
            self.hud_2d.extract_game_hud_for_agent(
                world,
                &mut self.assets,
                &mut self.assets_2d,
                self.white_tex_2d,
                &self.device.device,
                &self.device.queue,
            );
        }
        av.ensure_size(&self.device, w, h, aa);
        let mut encoder =
            self.device
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("mycelium agent_view observe"),
                });
        // Omit `finish_frame` so `primary_view` keeps its `scene.last_finished()` match and TAA history.
        self.renderer_3d.render(
            &self.device.device,
            &self.device.queue,
            &mut encoder,
            &mut self.scene,
            &mut [sgl_3d::ViewFrame {
                view: &mut av.view,
                input: &input,
                settings: &av.settings,
                output: sgl_3d::ViewOutput::Texture(&av.target.view),
                timing: None,
            }],
        );
        if include_hud {
            self.hud_2d.encode_agent_overlay(
                &self.device.device,
                &self.device.queue,
                &self.assets_2d,
                &mut encoder,
                &av.target.view,
                av.view.output_encodes_srgb(),
                (w, h),
            );
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &av.target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &av.target.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(av.target.padded_bytes_per_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.device.queue.submit(Some(encoder.finish()));

        map_read_buffer(&self.device.device, &av.target.readback_buf).await?;
        let mapped = av
            .target
            .readback_buf
            .slice(..)
            .get_mapped_range()
            .map_err(|err| format!("failed to map AgentView buffer: {err}"))?;
        let row_bytes = (w * 4) as usize;
        let mut pixels = Vec::with_capacity(row_bytes * h as usize);
        for row in 0..h as usize {
            let start = row * av.target.padded_bytes_per_row as usize;
            pixels.extend_from_slice(&mapped[start..start + row_bytes]);
        }
        drop(mapped);
        av.target.readback_buf.unmap();
        Ok(pixels)
    }
}

/// Shared single-pass `[PrimaryView]` or `[PrimaryView, AgentView]` renderer used by both
/// `render_surface_frame` and `render_primary_and_agent_offscreen_async` (`REN-11`).
pub(crate) enum FrameTarget {
    Offscreen,
    Surface,
    Loading { streaming: bool, timed_out: bool },
}

fn draw_loading_screen(
    bridge: &mut RenderBridge,
    world: &World,
    width: u32,
    height: u32,
    device_scale: f32,
    primary_output_view: &wgpu::TextureView,
) {
    let mut encoder =
        bridge
            .device
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mycelium loading gate"),
            });
    let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("mycelium loading gate clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: primary_output_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 0.0392,
                    g: 0.0510,
                    b: 0.0784,
                    a: 1.0,
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    drop(_pass);
    if world.scene_load_requested() {
        bridge.hud_2d.extract_game_hud(
            world,
            &mut bridge.assets,
            &mut bridge.assets_2d,
            bridge.white_tex_2d,
            &bridge.device.device,
            &bridge.device.queue,
            device_scale,
            &mut bridge.draw_list_2d,
        );
        bridge.hud_2d.encode_primary_overlay(
            &bridge.device.device,
            &bridge.device.queue,
            &mut encoder,
            primary_output_view,
            bridge.primary_view.output_encodes_srgb(),
            (width, height),
            device_scale,
            &mut bridge.draw_list_2d,
        );
    } else {
        let progress = bridge.precompiler.progress();
        let completed = progress.completed_jobs();
        let total = progress.total_jobs_seen;
        let last_label = progress.last_label.as_deref();
        bridge.hud_2d.encode_loading_overlay(
            &bridge.device.device,
            &bridge.device.queue,
            &mut bridge.assets_2d,
            bridge.white_tex_2d,
            &mut encoder,
            primary_output_view,
            bridge.primary_view.output_encodes_srgb(),
            (width, height),
            device_scale,
            completed,
            total,
            last_label,
            &mut bridge.draw_list_2d,
        );
    }
    bridge.device.queue.submit(Some(encoder.finish()));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_3d_multiview_pass(
    bridge: &mut RenderBridge,
    world: &World,
    alpha: f32,
    width: u32,
    height: u32,
    device_scale: f32,
    primary_output_view: &wgpu::TextureView,
    target: FrameTarget,
) -> Result<Option<u64>, String> {
    // Display the game HUD before synchronous model extraction or chunk uploads.
    if matches!(target, FrameTarget::Surface) && world.scene_load_requested() {
        draw_loading_screen(
            bridge,
            world,
            width,
            height,
            device_scale,
            primary_output_view,
        );
        return Ok(None);
    }
    let copy_offscreen_primary = matches!(target, FrameTarget::Offscreen);
    let interactive = !copy_offscreen_primary;
    let advance_sim = !matches!(target, FrameTarget::Loading { .. });
    let loading_gate = matches!(target, FrameTarget::Loading { .. })
        || (interactive && bridge.precompiler.is_loading_gate_active());
    let primary_input = bridge.prepare_3d_frame_inner(
        world,
        width,
        height,
        device_scale,
        alpha,
        interactive,
        advance_sim,
        loading_gate,
        false,
    )?;

    if interactive && bridge.precompiler.is_loading_gate_active() {
        let mut planning = primary_input;
        planning.hdr_effect = bridge.shaders.frame_effect(world, &bridge.scene, true);
        bridge
            .shaders
            .apply_sky_layer(world, &bridge.scene, &mut planning, true);
        let ready = bridge.plan_with_glows(|bridge| {
            bridge.precompiler.step_loading_gate(
                &mut bridge.renderer_3d,
                &bridge.device.device,
                &bridge.device.queue,
                &mut bridge.scene,
                &mut bridge.primary_view,
                &planning,
                &bridge.settings_3d,
                sgl_3d::ViewOutput::Texture(primary_output_view),
            )
        })?;
        // Extraction can start model loads, preload audio/decals/models, and drain chunk uploads.
        // Decide after preparation so every late arrival gets its own planning pass.
        let waiting = match target {
            FrameTarget::Loading {
                streaming,
                timed_out,
            } => {
                bridge.chunks.pending_upload_count() != 0
                    || bridge.preloads.has_pending_work()
                    || (!timed_out && (streaming || bridge.glb_models.pending_async_count() != 0))
            }
            _ => false,
        };
        if ready && !waiting {
            bridge
                .preloads
                .retire_bootstraps(&mut bridge.scene, &mut bridge.extractor.particles);
            bridge
                .decal_atlas
                .retire_bootstrap_and_stale(&mut bridge.scene);
        } else {
            bridge.preloads.clear_added_bootstrap();
            if ready {
                bridge
                    .precompiler
                    .request(crate::PrecompileMode::LoadingGate);
            }
            draw_loading_screen(
                bridge,
                world,
                width,
                height,
                device_scale,
                primary_output_view,
            );
            return Ok(None);
        }
    }

    let agent_input = if bridge.agent_view_active() {
        let av = bridge.agent_view.as_mut().expect("active");
        av.settings.dynamic_gi = bridge.settings_3d.dynamic_gi;
        av.settings.ocean = bridge.settings_3d.ocean;
        av.settings.water_caustics = bridge.settings_3d.water_caustics;
        av.settings.fog_fields = bridge.settings_3d.fog_fields;
        let aspect = (av.target.width.max(1) as f32) / (av.target.height.max(1) as f32);
        let cam = av.pose.to_sgl_camera(
            bridge.origin.render_origin_chunk,
            bridge.origin.chunk_size,
            aspect,
        );
        av.view.resize(
            &bridge.device.device,
            [av.target.width, av.target.height],
            1.0,
            &av.settings,
        );
        let mut input = bridge.extractor.build_secondary_frame_input(
            world,
            &bridge.origin,
            cam,
            bridge.elapsed_seconds,
            bridge.frame_time_ms,
        );
        if av.include_hud {
            input.hdr_effect = bridge.shaders.frame_effect(world, &bridge.scene, false);
        }
        bridge
            .shaders
            .apply_sky_layer(world, &bridge.scene, &mut input, false);
        Some(input)
    } else {
        None
    };

    if bridge.gpu_timing_enabled
        && let Some(timing) = &mut bridge.gpu_timing
    {
        let _ = timing.begin_frame(&bridge.device.device, &bridge.device.queue);
    }
    let timing_ref = if bridge.gpu_timing_enabled {
        bridge.gpu_timing.as_ref()
    } else {
        None
    };

    let mut encoder =
        bridge
            .device
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mycelium multiview frame"),
            });
    let mut agent_frame_id = None;
    let rendered_agent = if let (Some(av), Some(a_input)) = (&mut bridge.agent_view, &agent_input) {
        bridge.renderer_3d.render(
            &bridge.device.device,
            &bridge.device.queue,
            &mut encoder,
            &mut bridge.scene,
            &mut [
                sgl_3d::ViewFrame {
                    view: &mut bridge.primary_view,
                    input: &primary_input,
                    settings: &bridge.settings_3d,
                    output: sgl_3d::ViewOutput::Texture(primary_output_view),
                    timing: timing_ref,
                },
                sgl_3d::ViewFrame {
                    view: &mut av.view,
                    input: a_input,
                    settings: &av.settings,
                    output: sgl_3d::ViewOutput::Texture(&av.target.view),
                    timing: None,
                },
            ],
        );
        true
    } else {
        bridge.renderer_3d.render(
            &bridge.device.device,
            &bridge.device.queue,
            &mut encoder,
            &mut bridge.scene,
            &mut [sgl_3d::ViewFrame {
                view: &mut bridge.primary_view,
                input: &primary_input,
                settings: &bridge.settings_3d,
                output: sgl_3d::ViewOutput::Texture(primary_output_view),
                timing: timing_ref,
            }],
        );
        false
    };

    // Composite Game HUD + Director Mode UI onto `PrimaryView` (`LoadOp::Load` on same encoder).
    bridge.hud_2d.extract_game_hud(
        world,
        &mut bridge.assets,
        &mut bridge.assets_2d,
        bridge.white_tex_2d,
        &bridge.device.device,
        &bridge.device.queue,
        device_scale,
        &mut bridge.draw_list_2d,
    );
    bridge
        .hud_2d
        .append_director_overlay_into(&mut bridge.draw_list_2d);
    if copy_offscreen_primary && bridge.hud_2d.primary_format() != wgpu::TextureFormat::Rgba8Unorm {
        bridge.hud_2d.encode_offscreen_rgba8_overlay(
            &bridge.device.device,
            &bridge.device.queue,
            &bridge.assets_2d,
            &mut encoder,
            primary_output_view,
            bridge.primary_view.output_encodes_srgb(),
            (width, height),
            device_scale,
            &mut bridge.draw_list_2d,
        );
    } else {
        bridge.hud_2d.encode_primary_overlay(
            &bridge.device.device,
            &bridge.device.queue,
            &mut encoder,
            primary_output_view,
            bridge.primary_view.output_encodes_srgb(),
            (width, height),
            device_scale,
            &mut bridge.draw_list_2d,
        );
    }

    // Optionally composite Game HUD ONLY (never Director UI) onto `AgentView` before staging copy.
    if rendered_agent {
        let agent_include_hud = bridge.agent_view.as_ref().is_some_and(|av| av.include_hud);
        if agent_include_hud {
            bridge.hud_2d.extract_game_hud_for_agent(
                world,
                &mut bridge.assets,
                &mut bridge.assets_2d,
                bridge.white_tex_2d,
                &bridge.device.device,
                &bridge.device.queue,
            );
            if let Some(av) = &bridge.agent_view {
                bridge.hud_2d.encode_agent_overlay(
                    &bridge.device.device,
                    &bridge.device.queue,
                    &bridge.assets_2d,
                    &mut encoder,
                    &av.target.view,
                    av.view.output_encodes_srgb(),
                    (av.target.width, av.target.height),
                );
            }
        }
        if let Some(av) = &mut bridge.agent_view {
            av.frame_counter += 1;
            if av
                .staging_ring
                .encode_frame_copy(&mut encoder, &av.target.texture, av.frame_counter)
                .is_some()
            {
                agent_frame_id = Some(av.frame_counter);
            }
        }
    }

    if copy_offscreen_primary && let Some(target) = &bridge.offscreen {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    bridge.device.queue.submit(Some(encoder.finish()));
    if bridge.gpu_timing_enabled
        && let Some(timing) = &mut bridge.gpu_timing
    {
        timing.submitted(&bridge.device.queue);
    }
    bridge.renderer_3d.finish_frame(&mut bridge.scene);
    bridge.post_finish_frame_3d(&primary_input)?;
    if interactive && bridge.precompiler.is_background_warm_active() {
        let _ = bridge.precompiler.step_background_warm(
            &mut bridge.renderer_3d,
            &bridge.device.device,
            &bridge.device.queue,
            &mut bridge.scene,
            &primary_input,
            &bridge.settings_3d,
        );
    }
    if let Some(av) = &mut bridge.agent_view {
        av.staging_ring.kick_async_maps();
    }
    Ok(agent_frame_id)
}
