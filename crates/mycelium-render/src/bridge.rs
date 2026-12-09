//! High-level render coordinator bridging `mycelium-ecs`, `sgl-3d`, `sgl-2d`, and `sgl-audio` (`REN-1`..`REN-12`).

use std::sync::Arc;

use glam::Vec3;
use mycelium_ecs::World;
use mycelium_schema::ChunkCoord;
use winit::window::Window;

use crate::audio::AudioBridge;
#[cfg(feature = "render-3d")]
use crate::chunk_gpu::{ChunkSceneTable, ChunkUploadBudget};
use crate::device::RenderDevice;
#[cfg(feature = "render-3d")]
use crate::device::surface_configuration;
#[cfg(feature = "render-3d")]
use crate::extract::SceneExtractor;
use crate::origin::{FloatingOriginTracker, PoseInterpolator};
use crate::readback::populate_2d_draw_list;
#[cfg(feature = "render-3d")]
use crate::readback::{OffscreenTarget, map_read_buffer};
#[cfg(feature = "render-3d")]
use crate::shaders::ShaderRegistry;

struct SurfaceState {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    #[cfg(feature = "render-3d")]
    capabilities: wgpu::SurfaceCapabilities,
    device_scale: f32,
}

/// High-level presentation coordinator owning the shared GPU device, floating origin,
/// spatial audio bridge, 2D canvas renderer, and optional 3D `sgl-3d` pipeline (`REN-1`..`REN-12`).
pub struct RenderBridge {
    pub device: RenderDevice,
    pub origin: FloatingOriginTracker,
    pub interpolator: PoseInterpolator,
    pub audio: AudioBridge,
    pub canvas_2d: sgl_2d::canvas::Renderer,
    pub assets_2d: sgl_2d::assets::Assets<sgl_2d::assets::Texture>,
    pub draw_list_2d: sgl_2d::canvas::DrawList,
    pub white_tex_2d: sgl_2d::assets::Handle<sgl_2d::assets::Texture>,
    pub elapsed_seconds: f64,
    pub frame_time_ms: f32,

    #[cfg(feature = "render-3d")]
    pub scene: sgl_3d::Scene,
    #[cfg(feature = "render-3d")]
    pub renderer_3d: sgl_3d::Renderer,
    #[cfg(feature = "render-3d")]
    pub primary_view: sgl_3d::View,
    #[cfg(feature = "render-3d")]
    pub settings_3d: sgl_3d::settings::Settings,
    #[cfg(feature = "render-3d")]
    pub chunk_budget: ChunkUploadBudget,
    #[cfg(feature = "render-3d")]
    pub chunks: ChunkSceneTable,
    #[cfg(feature = "render-3d")]
    pub extractor: SceneExtractor,
    #[cfg(feature = "render-3d")]
    pub shaders: ShaderRegistry,

    surface_state: Option<SurfaceState>,
    #[cfg(feature = "render-3d")]
    offscreen: Option<OffscreenTarget>,
}

impl RenderBridge {
    /// Initialize a headless [`RenderBridge`] (no window surface) for offscreen tests,
    /// `AgentView`, and `myce audit` (`REN-1`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_headless(width: u32, height: u32, chunk_size: f32) -> Result<Self, String> {
        pollster::block_on(Self::new_headless_async(width, height, chunk_size))
    }

    /// Async headless initializer portable across native and `wasm32`.
    pub async fn new_headless_async(
        width: u32,
        height: u32,
        chunk_size: f32,
    ) -> Result<Self, String> {
        let device = RenderDevice::new_headless_async().await?;
        Self::build(device, None, width.max(1), height.max(1), 1.0, chunk_size)
    }

    /// Initialize a windowed [`RenderBridge`] bound to `window` with non-sRGB surface format (`REN-1`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_windowed(window: Arc<Window>, vsync: bool, chunk_size: f32) -> Result<Self, String> {
        pollster::block_on(Self::new_windowed_async(window, vsync, chunk_size))
    }

    /// Async windowed initializer portable across native and `wasm32`.
    pub async fn new_windowed_async(
        window: Arc<Window>,
        vsync: bool,
        chunk_size: f32,
    ) -> Result<Self, String> {
        let device_scale = window.scale_factor() as f32;
        let (device, surface, config, capabilities) =
            RenderDevice::new_for_surface_async(window, vsync).await?;
        let width = config.width;
        let height = config.height;
        let surface_state = SurfaceState {
            surface,
            config,
            #[cfg(feature = "render-3d")]
            capabilities,
            device_scale,
        };
        #[cfg(not(feature = "render-3d"))]
        let _ = capabilities;
        Self::build(
            device,
            Some(surface_state),
            width,
            height,
            device_scale,
            chunk_size,
        )
    }

    fn build(
        device: RenderDevice,
        surface_state: Option<SurfaceState>,
        width: u32,
        height: u32,
        device_scale: f32,
        chunk_size: f32,
    ) -> Result<Self, String> {
        let gpu_2d = device.to_sgl_2d_gpu();
        let mut canvas_2d = sgl_2d::canvas::Renderer::headless(
            &gpu_2d,
            width.max(1),
            height.max(1),
            [0.05, 0.05, 0.08],
            sgl_2d::canvas::LightingSpace::Gamma,
        );
        let mut assets_2d = sgl_2d::assets::Assets::new();
        let white_tex_2d = canvas_2d.white_texture(&gpu_2d, &mut assets_2d);
        let audio = AudioBridge::new_live().unwrap_or_else(|_| AudioBridge::new_headless());

        #[cfg(feature = "render-3d")]
        {
            let mut scene = sgl_3d::Scene::new(&device.device, &device.queue);
            let renderer_3d = sgl_3d::Renderer::new(&device.device);
            let settings_3d = sgl_3d::settings::Settings {
                antialiasing: sgl_3d::settings::Antialiasing::Smaa,
                ..Default::default()
            };

            let primary_view = if let Some(ss) = &surface_state {
                sgl_3d::View::new_surface(
                    &renderer_3d,
                    &device.device,
                    &device.queue,
                    &ss.config,
                    &ss.capabilities,
                    device_scale,
                    &settings_3d,
                )
                .map_err(|err| format!("failed to create primary surface view: {err}"))?
            } else {
                sgl_3d::View::new(
                    &renderer_3d,
                    &device.device,
                    &device.queue,
                    wgpu::TextureFormat::Rgba8Unorm,
                    [width.max(1), height.max(1)],
                    device_scale,
                    &settings_3d,
                )
                .map_err(|err| format!("failed to create primary offscreen view: {err}"))?
            };

            let chunks = ChunkSceneTable::new(&mut scene, &device.device, &device.queue)?;
            let extractor = SceneExtractor::new(&mut scene, &device.device, &device.queue)?;

            Ok(Self {
                device,
                origin: FloatingOriginTracker::new(ChunkCoord::ZERO, chunk_size),
                interpolator: PoseInterpolator::default(),
                audio,
                canvas_2d,
                assets_2d,
                draw_list_2d: sgl_2d::canvas::DrawList::new(),
                white_tex_2d,
                elapsed_seconds: 0.0,
                frame_time_ms: 1000.0 / 60.0,
                scene,
                renderer_3d,
                primary_view,
                settings_3d,
                chunk_budget: ChunkUploadBudget::default(),
                chunks,
                extractor,
                shaders: ShaderRegistry::new(),
                surface_state,
                offscreen: None,
            })
        }

        #[cfg(not(feature = "render-3d"))]
        {
            let _ = device_scale;
            Ok(Self {
                device,
                origin: FloatingOriginTracker::new(ChunkCoord::ZERO, chunk_size),
                interpolator: PoseInterpolator::default(),
                audio,
                canvas_2d,
                assets_2d,
                draw_list_2d: sgl_2d::canvas::DrawList::new(),
                white_tex_2d,
                elapsed_seconds: 0.0,
                frame_time_ms: 1000.0 / 60.0,
                surface_state,
            })
        }
    }

    /// Whether the primary view expects sRGB-encoded values when compositing 2D HUD overlays (`REN-1`).
    #[must_use]
    pub fn output_encodes_srgb(&self) -> bool {
        #[cfg(feature = "render-3d")]
        {
            self.primary_view.output_encodes_srgb()
        }
        #[cfg(not(feature = "render-3d"))]
        {
            true
        }
    }

    /// Resize the window surface and primary render views.
    pub fn resize(&mut self, width: u32, height: u32, device_scale: f32) {
        if width == 0 || height == 0 {
            return;
        }
        let max_dim = self.device.device.limits().max_texture_dimension_2d.max(1);
        let w = width.min(max_dim);
        let h = height.min(max_dim);
        if let Some(ss) = &mut self.surface_state {
            ss.config.width = w;
            ss.config.height = h;
            ss.device_scale = device_scale;
            ss.surface.configure(&self.device.device, &ss.config);
        }
        let gpu_2d = self.device.to_sgl_2d_gpu();
        self.canvas_2d.set_target_size(&gpu_2d, w, h);
        #[cfg(feature = "render-3d")]
        self.primary_view
            .resize(&self.device.device, [w, h], device_scale, &self.settings_3d);
    }

    /// Reconfigure surface vsync mode.
    pub fn set_vsync(&mut self, vsync: bool) -> Result<(), String> {
        #[cfg(feature = "render-3d")]
        if let Some(ss) = &mut self.surface_state {
            ss.config = surface_configuration(
                &ss.capabilities,
                ss.config.width,
                ss.config.height,
                vsync,
                self.device.device.limits().max_texture_dimension_2d,
            )?;
            ss.surface.configure(&self.device.device, &ss.config);
        }
        #[cfg(not(feature = "render-3d"))]
        if let Some(ss) = &mut self.surface_state {
            ss.config.present_mode = if vsync {
                wgpu::PresentMode::AutoVsync
            } else {
                wgpu::PresentMode::AutoNoVsync
            };
            ss.surface.configure(&self.device.device, &ss.config);
        }
        Ok(())
    }

    /// Render one offscreen `width x height` `Rgba8` frame and read back tight `RGBA8` pixels (`REN-1`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_offscreen_rgba8(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        alpha: f32,
    ) -> Result<Vec<u8>, String> {
        pollster::block_on(self.render_offscreen_rgba8_async(world, width, height, alpha))
    }

    /// Async offscreen `Rgba8` render and readback portable across native and `wasm32`.
    pub async fn render_offscreen_rgba8_async(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        alpha: f32,
    ) -> Result<Vec<u8>, String> {
        let w = width.max(1);
        let h = height.max(1);
        self.audio.sync_from_world(world, &self.origin);

        #[cfg(feature = "render-3d")]
        {
            self.sync_3d_world(world)?;
            let needs_alloc = self
                .offscreen
                .as_ref()
                .is_none_or(|o| o.width != w || o.height != h);
            if needs_alloc {
                self.offscreen = Some(OffscreenTarget::new(&self.device, w, h));
            }
            let input = self.extractor.extract(
                world,
                &mut self.scene,
                &self.device.device,
                &self.device.queue,
                &self.origin,
                &self.interpolator,
                alpha,
                [w, h],
                self.elapsed_seconds,
                self.frame_time_ms,
            )?;

            self.primary_view
                .resize(&self.device.device, [w, h], 1.0, &self.settings_3d);

            let target = self.offscreen.as_ref().expect("allocated above");
            let mut encoder =
                self.device
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mycelium offscreen 3d"),
                    });
            self.renderer_3d.render(
                &self.device.device,
                &self.device.queue,
                &mut encoder,
                &mut self.scene,
                &mut [sgl_3d::ViewFrame {
                    view: &mut self.primary_view,
                    input: &input,
                    settings: &self.settings_3d,
                    output: sgl_3d::ViewOutput::Texture(&target.view),
                    timing: None,
                }],
            );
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
            self.renderer_3d.finish_frame(&mut self.scene);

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
            Ok(pixels)
        }

        #[cfg(not(feature = "render-3d"))]
        {
            let _ = alpha;
            let gpu_2d = self.device.to_sgl_2d_gpu();
            self.canvas_2d.set_target_size(&gpu_2d, w, h);
            self.extract_2d_sprites(world);
            let cam_2d = sgl_2d::canvas::Camera::new(w, h);
            self.canvas_2d.render_scene(
                &gpu_2d,
                &mut self.draw_list_2d,
                &cam_2d,
                &sgl_2d::canvas::LightFrame::default(),
            );
            self.canvas_2d
                .read_scene_async(&gpu_2d)
                .await
                .map_err(|err| format!("2d scene readback failed: {err}"))
        }
    }

    /// Render one frame to the configured window surface (`REN-1`, `REN-2`, `REN-11`).
    pub fn render_surface_frame(&mut self, world: &World, alpha: f32) -> Result<(), String> {
        let Some(ss) = self.surface_state.as_mut() else {
            return Err("render_surface_frame called on a headless RenderBridge".into());
        };
        let (width, height, device_scale) = (ss.config.width, ss.config.height, ss.device_scale);

        let surface_tex = match ss.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                ss.surface.configure(&self.device.device, &ss.config);
                match ss.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(tex)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
                    _ => return Ok(()),
                }
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => return Ok(()),
        };

        let frame_view = surface_tex
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        self.audio.sync_from_world(world, &self.origin);

        #[cfg(feature = "render-3d")]
        {
            self.sync_3d_world(world)?;
            let input = self.extractor.extract(
                world,
                &mut self.scene,
                &self.device.device,
                &self.device.queue,
                &self.origin,
                &self.interpolator,
                alpha,
                [width, height],
                self.elapsed_seconds,
                self.frame_time_ms,
            )?;
            self.primary_view.resize(
                &self.device.device,
                [width, height],
                device_scale,
                &self.settings_3d,
            );
            let mut encoder =
                self.device
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mycelium surface frame"),
                    });
            self.renderer_3d.render(
                &self.device.device,
                &self.device.queue,
                &mut encoder,
                &mut self.scene,
                &mut [sgl_3d::ViewFrame {
                    view: &mut self.primary_view,
                    input: &input,
                    settings: &self.settings_3d,
                    output: sgl_3d::ViewOutput::Texture(&frame_view),
                    timing: None,
                }],
            );
            self.device.queue.submit(Some(encoder.finish()));
            self.renderer_3d.finish_frame(&mut self.scene);
        }

        #[cfg(not(feature = "render-3d"))]
        {
            let _ = (alpha, device_scale);
            let gpu_2d = self.device.to_sgl_2d_gpu();
            self.canvas_2d.set_target_size(&gpu_2d, width, height);
            self.extract_2d_sprites(world);
            let cam_2d = sgl_2d::canvas::Camera::new(width, height);
            self.canvas_2d.render_scene(
                &gpu_2d,
                &mut self.draw_list_2d,
                &cam_2d,
                &sgl_2d::canvas::LightFrame::default(),
            );
            let _ = &frame_view;
        }

        self.device.queue.present(surface_tex);
        Ok(())
    }

    #[cfg(feature = "render-3d")]
    fn sync_3d_world(&mut self, world: &World) -> Result<(), String> {
        let cam_chunk = self.extractor.find_primary_camera_chunk(world);
        if let Some(delta) = self.origin.update(cam_chunk) {
            self.scene
                .move_origin(&self.device.device, &self.device.queue, delta)
                .map_err(|err| format!("Scene::move_origin failed: {err}"))?;
        }
        self.chunks.flush(
            &mut self.scene,
            &self.device.device,
            &self.device.queue,
            cam_chunk,
            self.origin.render_origin_chunk,
            self.origin.chunk_size,
            self.chunk_budget,
        )?;
        Ok(())
    }

    /// Populate `draw_list_2d` from `Sprite2d` + `Transform2d` entities in `world`.
    pub fn extract_2d_sprites(&mut self, world: &World) {
        populate_2d_draw_list(world, self.white_tex_2d, &mut self.draw_list_2d);
    }

    /// Translate render-origin-relative world coordinates by `delta_metres` directly (`REN-2`).
    #[cfg(feature = "render-3d")]
    pub fn move_origin(&mut self, delta_metres: Vec3) -> Result<(), String> {
        self.scene
            .move_origin(&self.device.device, &self.device.queue, delta_metres)
            .map_err(|err| format!("Scene::move_origin failed: {err}"))
    }

    /// No-op origin shift when `render-3d` is disabled.
    #[cfg(not(feature = "render-3d"))]
    pub fn move_origin(&mut self, _delta_metres: Vec3) -> Result<(), String> {
        Ok(())
    }
}
