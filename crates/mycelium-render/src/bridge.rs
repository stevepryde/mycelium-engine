//! High-level render coordinator bridging `mycelium-ecs`, `sgl-3d`, `sgl-2d`, and `sgl-audio` (`REN-1`..`REN-12`).

use std::sync::Arc;

use glam::Vec3;
use mycelium_ecs::World;
#[cfg(feature = "render-3d")]
use mycelium_schema::EntityId;
use mycelium_schema::{AssetId, ChunkCoord};
use winit::window::Window;

#[cfg(feature = "render-3d")]
use crate::agent_view::FrameTarget;
use crate::asset_source::AssetSource;
use crate::audio::AudioBridge;
#[cfg(feature = "render-3d")]
use crate::chunk_gpu::{ChunkSceneTable, ChunkUploadBudget};
#[cfg(feature = "render-3d")]
use crate::decal_atlas::DecalAtlasRegistry;
use crate::device::RenderDevice;
#[cfg(feature = "render-3d")]
use crate::device::surface_configuration;
#[cfg(feature = "render-3d")]
use crate::extract::SceneExtractor;
#[cfg(feature = "render-3d")]
use crate::glb_loader::GlbModelRegistry;
use crate::hud_2d::Hud2dCompositor;
#[cfg(feature = "render-3d")]
use crate::lighting::{graphics_settings_to_sgl, sizing_changed};
#[cfg(feature = "render-3d")]
use crate::materials::PbrMaterialRegistry;
use crate::origin::{FloatingOriginTracker, PoseInterpolator};
use crate::readback::{OffscreenTarget, map_read_buffer, populate_2d_draw_list};
#[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
use crate::shaders::CompileStats;
#[cfg(feature = "render-3d")]
use crate::shaders::{PipelinePrecompiler, PrecompileMode, ShaderRegistry};

/// Fixed `AgentView` Picture-in-Picture thumbnail width in pixels (`DIR-7`).
pub const AGENT_PIP_WIDTH: u32 = 240;

/// Fixed `AgentView` Picture-in-Picture thumbnail height in pixels (`DIR-7`).
pub const AGENT_PIP_HEIGHT: u32 = 135;

const AGENT_PIP_ASSET_PATH: &str = "mycelium://agent_pip";

/// Runtime renderer telemetry snapshot surfaced to Director HUD and MCP tools (`REN-8`).
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct RenderStatus {
    pub loading_pipelines: bool,
    pub pending_pipelines: usize,
    pub compile_errors: Vec<String>,
    pub chunk_error: Option<String>,
    pub render_size: [u32; 2],
    pub scene_size: [u32; 2],
    pub binding_tier: String,
    pub antialiasing_in_effect: String,
    pub fsr_error: Option<String>,
    pub dynamic_gi_in_effect: String,
    pub occlusion_culling_in_effect: bool,
    pub ray_tracing_in_effect: bool,
    pub ray_tracing_error: Option<String>,
    pub drawn_triangles: Option<u64>,
    pub drawn_sections: Option<u32>,
    pub shadowed_local_lights: u32,
    pub unshadowed_local_lights: u32,
    pub gpu_frame_ms: Option<f64>,
    pub gpu_passes: Vec<(String, f64)>,
}

struct SurfaceState {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    #[cfg(feature = "render-3d")]
    capabilities: wgpu::SurfaceCapabilities,
    device_scale: f32,
}

/// High-level presentation coordinator owning the shared GPU device, floating origin,
/// shared [`AssetSource`], spatial audio bridge, 2D canvas renderer, and optional 3D `sgl-3d`
/// pipeline (`REN-1`..`REN-12`).
pub struct RenderBridge {
    pub device: RenderDevice,
    pub assets: AssetSource,
    pub origin: FloatingOriginTracker,
    pub interpolator: PoseInterpolator,
    pub audio: AudioBridge,
    pub canvas_2d: sgl_2d::canvas::Renderer,
    pub assets_2d: sgl_2d::assets::Assets<sgl_2d::assets::Texture>,
    pub draw_list_2d: sgl_2d::canvas::DrawList,
    pub white_tex_2d: sgl_2d::assets::Handle<sgl_2d::assets::Texture>,
    pub hud_2d: Hud2dCompositor,
    pub(crate) presentation_paused: bool,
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
    pub(crate) base_dynamic_gi: sgl_3d::settings::DynamicGiQuality,
    #[cfg(feature = "render-3d")]
    pub chunk_budget: ChunkUploadBudget,
    #[cfg(feature = "render-3d")]
    pub chunks: ChunkSceneTable,
    #[cfg(feature = "render-3d")]
    pub materials: PbrMaterialRegistry,
    #[cfg(feature = "render-3d")]
    chunk_error: Option<String>,
    #[cfg(feature = "render-3d")]
    pub extractor: SceneExtractor,
    #[cfg(feature = "render-3d")]
    procedural_model_generation: Option<u64>,
    #[cfg(feature = "render-3d")]
    procedural_models_dirty: bool,
    #[cfg(feature = "render-3d")]
    procedural_model_assets: Vec<AssetId>,
    #[cfg(feature = "render-3d")]
    retired_procedural_models: Vec<sgl_3d::ModelId>,
    #[cfg(feature = "render-3d")]
    pub shaders: ShaderRegistry,
    #[cfg(feature = "render-3d")]
    pub decal_atlas: DecalAtlasRegistry,
    #[cfg(feature = "render-3d")]
    pub glb_models: GlbModelRegistry,
    #[cfg(feature = "render-3d")]
    pub(crate) preloads: crate::preload::PreloadState,
    #[cfg(feature = "render-3d")]
    pub precompiler: PipelinePrecompiler,
    #[cfg(feature = "render-3d")]
    pub gate_on_compile: bool,
    #[cfg(feature = "render-3d")]
    pub gpu_timing: Option<sgl_3d::timing::GpuTiming>,
    #[cfg(feature = "render-3d")]
    pub gpu_timing_enabled: bool,

    surface_state: Option<SurfaceState>,
    pub(crate) offscreen: Option<OffscreenTarget>,
    #[cfg(feature = "render-3d")]
    pub(crate) agent_view: Option<crate::agent_view::AgentViewState>,
    /// Optional primary camera override used by Director Mode God-Mode flycam (`DIR-2`).
    #[cfg(feature = "render-3d")]
    pub director_camera_override: Option<crate::agent_camera::AgentCameraPose>,
    #[cfg(feature = "render-3d")]
    director_selection_id: Option<sgl_3d::SelectionId>,
    #[cfg(feature = "render-3d")]
    director_outline_entities: Vec<EntityId>,
    #[cfg(feature = "render-3d")]
    director_outline_instances: Vec<sgl_3d::InstanceId>,
    #[cfg(feature = "render-3d")]
    director_outline_scratch: Vec<sgl_3d::InstanceId>,
    #[cfg(feature = "render-3d")]
    director_outline_style: Option<fn(sgl_3d::SelectionId) -> sgl_3d::Outline>,
    /// Latest raw `(width, height, rgba8)` frame rendered by `AgentView` `observe_view` (`DIR-7`, `CAP-3`).
    pub last_agent_rgba: Option<(u32, u32, Vec<u8>)>,
    dirty_assets_scratch: Vec<AssetId>,
    #[cfg(feature = "render-3d")]
    invalidated_materials_scratch: rustc_hash::FxHashSet<AssetId>,
    #[cfg(feature = "render-3d")]
    last_primary_size: [u32; 2],
    #[cfg(feature = "render-3d")]
    last_primary_scale: f32,
}

impl RenderBridge {
    /// Also surface errors to windowed clients whose frame loop continues
    /// while individual chunks retry. Log once per distinct failure.
    #[cfg(feature = "render-3d")]
    pub fn report_chunk_error(&mut self, error: Option<&str>) {
        if self.chunk_error.as_deref() != error {
            if let Some(message) = error {
                #[cfg(not(target_arch = "wasm32"))]
                eprintln!("mycelium-render: {message}");
                #[cfg(target_arch = "wasm32")]
                web_sys::console::error_1(&message.into());
            }
            self.chunk_error = error.map(str::to_owned);
        }
    }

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
        let (_, _, device_scale) =
            crate::device::resolve_window_physical_size(&window, (1280, 720));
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
        let primary_format = surface_state
            .as_ref()
            .map_or(wgpu::TextureFormat::Rgba8Unorm, |ss| ss.config.format);
        let hud_2d = Hud2dCompositor::new(
            &device.device,
            &device.queue,
            primary_format,
            &assets_2d,
            white_tex_2d,
        );
        let audio = if surface_state.is_some() {
            AudioBridge::for_window()
        } else {
            AudioBridge::new_headless()
        };
        let assets = AssetSource::new();

        #[cfg(feature = "render-3d")]
        {
            let mut scene = sgl_3d::Scene::new(&device.device, &device.queue);
            let renderer_3d = sgl_3d::Renderer::new(&device.device);
            let settings_3d = sgl_3d::settings::Settings {
                antialiasing: sgl_3d::settings::Antialiasing::Smaa,
                hardware_ray_tracing: true,
                dynamic_gi: sgl_3d::settings::DynamicGiQuality::Preset,
                ..Default::default()
            };

            let w = width.max(1);
            let h = height.max(1);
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
                    [w, h],
                    device_scale,
                    &settings_3d,
                )
                .map_err(|err| format!("failed to create primary offscreen view: {err}"))?
            };

            let chunks = ChunkSceneTable::new(&mut scene, &device.device, &device.queue)?;
            let extractor = SceneExtractor::new(&mut scene, &device.device, &device.queue)?;

            Ok(Self {
                device,
                assets,
                origin: FloatingOriginTracker::new(ChunkCoord::ZERO, chunk_size),
                interpolator: PoseInterpolator::default(),
                audio,
                canvas_2d,
                assets_2d,
                draw_list_2d: sgl_2d::canvas::DrawList::new(),
                white_tex_2d,
                hud_2d,
                presentation_paused: false,
                elapsed_seconds: 0.0,
                frame_time_ms: 1000.0 / 60.0,
                scene,
                renderer_3d,
                primary_view,
                settings_3d,
                base_dynamic_gi: settings_3d.dynamic_gi,
                chunk_budget: ChunkUploadBudget::default(),
                chunks,
                materials: PbrMaterialRegistry::new(),
                chunk_error: None,
                extractor,
                procedural_model_generation: None,
                procedural_models_dirty: false,
                procedural_model_assets: Vec::new(),
                retired_procedural_models: Vec::new(),
                shaders: ShaderRegistry::new(),
                decal_atlas: DecalAtlasRegistry::new(),
                glb_models: GlbModelRegistry::new(),
                preloads: crate::preload::PreloadState::default(),
                precompiler: PipelinePrecompiler::new(),
                gate_on_compile: cfg!(target_arch = "wasm32"),
                gpu_timing: None,
                gpu_timing_enabled: false,
                surface_state,
                offscreen: None,
                agent_view: None,
                director_camera_override: None,
                director_selection_id: None,
                director_outline_entities: Vec::new(),
                director_outline_instances: Vec::new(),
                director_outline_scratch: Vec::new(),
                director_outline_style: None,
                last_agent_rgba: None,
                dirty_assets_scratch: Vec::new(),
                invalidated_materials_scratch: rustc_hash::FxHashSet::default(),
                last_primary_size: [w, h],
                last_primary_scale: device_scale,
            })
        }

        #[cfg(not(feature = "render-3d"))]
        {
            let _ = device_scale;
            Ok(Self {
                device,
                assets,
                origin: FloatingOriginTracker::new(ChunkCoord::ZERO, chunk_size),
                interpolator: PoseInterpolator::default(),
                audio,
                canvas_2d,
                assets_2d,
                draw_list_2d: sgl_2d::canvas::DrawList::new(),
                white_tex_2d,
                hud_2d,
                presentation_paused: false,
                elapsed_seconds: 0.0,
                frame_time_ms: 1000.0 / 60.0,
                surface_state,
                offscreen: None,
                last_agent_rgba: None,
                dirty_assets_scratch: Vec::new(),
            })
        }
    }

    /// Enable or disable optional GPU pass timestamp queries (`GpuTiming`, `REN-8`).
    #[cfg(feature = "render-3d")]
    pub fn set_gpu_timing_enabled(&mut self, enabled: bool) {
        self.gpu_timing_enabled = enabled;
        if enabled && self.gpu_timing.is_none() {
            self.gpu_timing =
                sgl_3d::timing::GpuTiming::new(&self.device.device, &self.device.queue);
        }
    }

    /// Outline the rendered instances of these Director Mode targets on `PrimaryView` (`DIR-3`).
    #[cfg(feature = "render-3d")]
    pub fn set_director_outline(
        &mut self,
        entities: impl IntoIterator<Item = EntityId>,
        style: fn(sgl_3d::SelectionId) -> sgl_3d::Outline,
    ) {
        let targets = &mut self.director_outline_entities;
        targets.clear();
        targets.extend(entities);
        targets.sort_unstable();
        targets.dedup();
        self.director_outline_style = Some(style);
    }

    /// Clear any active Director Mode selection/hover outline (`DIR-3`).
    #[cfg(feature = "render-3d")]
    pub fn clear_director_outline(&mut self) {
        self.director_outline_entities.clear();
        self.director_outline_style = None;
        self.release_director_selection();
    }

    /// Current Director Mode targets requested for outlining (`DIR-3`).
    #[cfg(feature = "render-3d")]
    #[must_use]
    pub fn director_outline_entities(&self) -> &[EntityId] {
        &self.director_outline_entities
    }

    #[cfg(feature = "render-3d")]
    fn release_director_selection(&mut self) {
        if let Some(sel_id) = self.director_selection_id.take() {
            let _ = self.scene.remove_selection(sel_id);
        }
        self.director_outline_instances.clear();
    }

    #[cfg(feature = "render-3d")]
    fn prepare_director_outline(&mut self) -> Option<sgl_3d::Outline> {
        let style = self.director_outline_style?;
        self.director_outline_scratch.clear();
        self.director_outline_scratch.extend(
            self.director_outline_entities
                .iter()
                .filter_map(|&entity| self.extractor.instance_for_entity(entity)),
        );
        if self.director_outline_scratch.is_empty() {
            self.release_director_selection();
            return None;
        }
        if self.director_outline_instances != self.director_outline_scratch {
            if let Some(selection) = self.director_selection_id {
                if self
                    .scene
                    .set_selection(selection, &self.director_outline_scratch)
                    .is_err()
                {
                    self.release_director_selection();
                    return None;
                }
            } else {
                self.director_selection_id = self
                    .scene
                    .add_selection(&self.director_outline_scratch)
                    .ok();
            }
            self.director_selection_id?;
            std::mem::swap(
                &mut self.director_outline_instances,
                &mut self.director_outline_scratch,
            );
        }
        self.director_selection_id.map(style)
    }

    /// Downsample/resample `src_rgba` (`src_w × src_h` tight RGBA8) into a `240 × 135` `sgl-2d`
    /// texture slot and upload it to the HUD compositor in place without leaking texture handles (`DIR-7`).
    pub fn update_agent_pip_texture(
        &mut self,
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        existing: Option<sgl_2d::assets::Handle<sgl_2d::assets::Texture>>,
    ) -> Option<sgl_2d::assets::Handle<sgl_2d::assets::Texture>> {
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|px| px.checked_mul(4))?;
        if src_rgba.len() != expected {
            return None;
        }
        let pip_bytes = (AGENT_PIP_WIDTH as usize) * (AGENT_PIP_HEIGHT as usize) * 4;
        let target_handle = existing
            .filter(|&h| self.assets_2d.get(h).is_some())
            .or_else(|| {
                self.assets_2d
                    .handle_for(std::path::Path::new(AGENT_PIP_ASSET_PATH))
            });

        let handle = if let Some(h) = target_handle
            && let Some(tex) = self.assets_2d.get_mut(h)
        {
            tex.width = AGENT_PIP_WIDTH;
            tex.height = AGENT_PIP_HEIGHT;
            tex.rgba.resize(pip_bytes, 0);
            resample_rgba8_box_bilinear(
                src_rgba,
                src_w,
                src_h,
                AGENT_PIP_WIDTH,
                AGENT_PIP_HEIGHT,
                &mut tex.rgba,
            );
            h
        } else {
            let mut rgba = vec![0_u8; pip_bytes];
            resample_rgba8_box_bilinear(
                src_rgba,
                src_w,
                src_h,
                AGENT_PIP_WIDTH,
                AGENT_PIP_HEIGHT,
                &mut rgba,
            );
            self.assets_2d.insert(
                std::path::PathBuf::from(AGENT_PIP_ASSET_PATH),
                sgl_2d::assets::Texture {
                    width: AGENT_PIP_WIDTH,
                    height: AGENT_PIP_HEIGHT,
                    rgba,
                },
            )
        };

        self.hud_2d.upload_handle(
            handle,
            &self.assets_2d,
            &self.device.device,
            &self.device.queue,
        );
        Some(handle)
    }

    /// Return a live snapshot of SGL renderer telemetry (`REN-8`).
    #[cfg(feature = "render-3d")]
    pub fn render_status(&mut self) -> RenderStatus {
        let progress = self.precompiler.progress();
        let geom = self.primary_view.geometry_stats(&self.device.device);
        let local_shadows = self.primary_view.local_shadow_stats();
        let latest_timing = self.gpu_timing.as_ref().and_then(|t| t.latest());

        RenderStatus {
            loading_pipelines: progress.active,
            pending_pipelines: progress.pending,
            chunk_error: self.chunk_error.clone(),
            compile_errors: progress.errors.iter().map(ToString::to_string).collect(),
            render_size: self.primary_view.render_size(),
            scene_size: self.primary_view.scene_size(),
            binding_tier: format!("{:?}", self.renderer_3d.binding_tier()),
            antialiasing_in_effect: format!(
                "{:?}",
                self.primary_view.antialiasing_in_effect(&self.settings_3d)
            ),
            fsr_error: self.primary_view.fsr_error().map(str::to_owned),
            dynamic_gi_in_effect: format!(
                "{:?}",
                self.renderer_3d
                    .dynamic_gi_in_effect(&self.settings_3d, &self.scene)
            ),
            occlusion_culling_in_effect: self
                .primary_view
                .occlusion_culling_in_effect(&self.settings_3d),
            ray_tracing_in_effect: self
                .renderer_3d
                .ray_tracing_in_effect(&self.settings_3d, &self.scene),
            ray_tracing_error: self.renderer_3d.ray_tracing_error().map(str::to_owned),
            drawn_triangles: geom.map(|g| g.total().1),
            drawn_sections: geom.map(|g| g.total().0 as u32),
            shadowed_local_lights: local_shadows.shadowed as u32,
            unshadowed_local_lights: local_shadows.unshadowed as u32,
            gpu_frame_ms: latest_timing.map(|f| f.total_ms),
            gpu_passes: latest_timing
                .map(|f| {
                    f.passes
                        .iter()
                        .map(|p| (p.name.to_string(), p.ms))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// SGL plans additive pipelines only when the scene has glow vertices.
    /// Reserve a quad for an inactive effect during planning only. Never
    /// replace active effects or present the temporary geometry.
    #[cfg(feature = "render-3d")]
    pub(crate) fn plan_with_glows<T>(
        &mut self,
        plan: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        if !self.extractor.needs_glow_warmup() {
            return Ok(plan(self));
        }
        self.scene
            .update_effects(
                &self.device.device,
                &self.device.queue,
                &[sgl_3d::effects::GlowBatch::new(
                    &[sgl_3d::effects::Glow::default(); 6],
                )],
            )
            .map_err(|e| format!("preparing glow pipeline: {e}"))?;
        let result = plan(self);
        self.scene
            .update_effects(&self.device.device, &self.device.queue, &[])
            .map_err(|e| format!("clearing glow warmup: {e}"))?;
        Ok(result)
    }

    /// Synchronously extract `world` and precompile all pipelines required by `primary_view` (`REN-8`).
    #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
    pub fn precompile_blocking(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
    ) -> Result<CompileStats, String> {
        let w = width.max(1);
        let h = height.max(1);
        let mut input =
            self.prepare_3d_frame_inner(world, w, h, 1.0, 1.0, false, false, true, true)?;
        input.hdr_effect = self.shaders.frame_effect(world, &self.scene, true);
        self.shaders
            .apply_sky_layer(world, &self.scene, &mut input, true);
        let needs_alloc = self
            .offscreen
            .as_ref()
            .is_none_or(|o| o.width != w || o.height != h);
        if needs_alloc {
            self.offscreen = Some(OffscreenTarget::new(&self.device, w, h));
        }
        let stats = self.plan_with_glows(|bridge| {
            let target = bridge.offscreen.as_ref().expect("allocated above");
            bridge.precompiler.compile_blocking(
                &mut bridge.renderer_3d,
                &bridge.device.device,
                &bridge.device.queue,
                &mut bridge.scene,
                &mut [sgl_3d::ViewFrame {
                    view: &mut bridge.primary_view,
                    input: &input,
                    settings: &bridge.settings_3d,
                    output: sgl_3d::ViewOutput::Texture(&target.view),
                    timing: None,
                }],
            )
        })?;
        self.preloads
            .retire_bootstraps(&mut self.scene, &mut self.extractor.particles);
        self.decal_atlas.retire_bootstrap_and_stale(&mut self.scene);
        Ok(stats)
    }

    /// Switch the presentation clock and animation cursors without moving the live clock.
    #[cfg(feature = "render-3d")]
    pub fn set_history_tick(&mut self, tick: Option<u64>, live_tick: u64, tick_hz: u32) {
        self.extractor.set_history_tick(tick, live_tick, tick_hz);
    }

    /// Freeze gameplay presentation while the editor still receives real-time frames.
    pub fn set_presentation_state(&mut self, paused: bool, show_game_hud: bool) {
        self.hud_2d.show_game_hud = show_game_hud;
        if self.presentation_paused != paused {
            self.presentation_paused = paused;
            self.audio.engine_mut().set_paused(paused);
        }
    }

    // A historical view has its own cues and emitters. It must never consume
    // audio events or move the live listener when the playhead moves.
    fn sync_live_audio(&mut self, world: &World) {
        #[cfg(not(target_arch = "wasm32"))]
        self.audio.poll_output(self.presentation_paused);
        if !self.presentation_paused {
            self.audio
                .sync_from_world_with_assets(world, &self.origin, Some(&mut self.assets));
        }
    }

    /// Attempt to unlock browser Web Audio on the first user gesture (`CAP-4`, `ARCH-10`).
    pub fn unlock_web_audio(&mut self) {
        self.audio.unlock_web_audio();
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

    /// Current configured surface physical `(width, height)`, or `None` when headless.
    #[must_use]
    pub fn surface_physical_size(&self) -> Option<(u32, u32)> {
        self.surface_state
            .as_ref()
            .map(|ss| (ss.config.width, ss.config.height))
    }

    /// Logical viewport size `(width, height)` in UI points and `device_scale` for the primary view.
    #[must_use]
    pub fn surface_logical_viewport(&self) -> (glam::Vec2, f32) {
        if let Some(ss) = &self.surface_state {
            let scale = ss.device_scale.max(0.25);
            (
                glam::Vec2::new(ss.config.width as f32, ss.config.height as f32) / scale,
                scale,
            )
        } else {
            #[cfg(feature = "render-3d")]
            {
                let [w, h] = self.last_primary_size;
                let scale = self.last_primary_scale.max(0.25);
                (glam::Vec2::new(w as f32, h as f32) / scale, scale)
            }
            #[cfg(not(feature = "render-3d"))]
            {
                (glam::Vec2::new(960.0, 540.0), 1.0)
            }
        }
    }

    /// Build Director Mode UI overlay draw commands using the compositor's default TTF font renderer,
    /// flushing any dirty glyph pages immediately before [`Self::render_surface_frame`].
    pub fn prepare_director_overlay(
        &mut self,
        build: impl FnOnce(
            &mut sgl_2d::canvas::text::TextRenderer,
            &mut sgl_2d::canvas::DrawList,
            sgl_2d::assets::Handle<sgl_2d::assets::Texture>,
            glam::Vec2,
        ),
    ) {
        let (viewport, device_scale) = self.surface_logical_viewport();
        self.hud_2d.prepare_director_overlay(
            device_scale,
            &mut self.assets_2d,
            self.white_tex_2d,
            &self.device.device,
            &self.device.queue,
            |text, list, white| build(text, list, white, viewport),
        );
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
        {
            self.primary_view
                .resize(&self.device.device, [w, h], device_scale, &self.settings_3d);
            self.last_primary_size = [w, h];
            self.last_primary_scale = device_scale;
        }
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
        self.sync_assets_and_dirty(world);
        #[cfg(feature = "render-3d")]
        let _ = self.sync_origin_from_world(world)?;
        self.sync_live_audio(world);

        #[cfg(feature = "render-3d")]
        {
            let needs_alloc = self
                .offscreen
                .as_ref()
                .is_none_or(|o| o.width != w || o.height != h);
            if needs_alloc {
                self.offscreen = Some(OffscreenTarget::new(&self.device, w, h));
            }
            let input = self.prepare_3d_frame(world, w, h, 1.0, alpha, false)?;

            if self.gpu_timing_enabled
                && let Some(timing) = &mut self.gpu_timing
            {
                let _ = timing.begin_frame(&self.device.device, &self.device.queue);
            }
            let timing_ref = if self.gpu_timing_enabled {
                self.gpu_timing.as_ref()
            } else {
                None
            };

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
                    timing: timing_ref,
                }],
            );
            self.hud_2d.extract_game_hud(
                world,
                &mut self.assets,
                &mut self.assets_2d,
                self.white_tex_2d,
                &self.device.device,
                &self.device.queue,
                1.0,
                &mut self.draw_list_2d,
            );
            self.hud_2d
                .append_director_overlay_into(&mut self.draw_list_2d);
            self.hud_2d.encode_offscreen_rgba8_overlay(
                &self.device.device,
                &self.device.queue,
                &self.assets_2d,
                &mut encoder,
                &target.view,
                self.primary_view.output_encodes_srgb(),
                (w, h),
                1.0,
                &mut self.draw_list_2d,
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
            if self.gpu_timing_enabled
                && let Some(timing) = &mut self.gpu_timing
            {
                timing.submitted(&self.device.queue);
            }
            self.renderer_3d.finish_frame(&mut self.scene);
            self.post_finish_frame_3d(&input)?;

            let target = self.offscreen.as_ref().expect("allocated above");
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
            let needs_alloc = self
                .offscreen
                .as_ref()
                .is_none_or(|o| o.width != w || o.height != h);
            if needs_alloc {
                self.offscreen = Some(OffscreenTarget::new(&self.device, w, h));
            }
            self.hud_2d.extract_game_2d_surface(
                world,
                &mut self.assets,
                &mut self.assets_2d,
                self.white_tex_2d,
                &self.device.device,
                &self.device.queue,
                1.0,
                &mut self.draw_list_2d,
            );
            self.hud_2d
                .append_director_overlay_into(&mut self.draw_list_2d);
            let target = self.offscreen.as_ref().expect("allocated above");
            let mut encoder =
                self.device
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mycelium offscreen 2d"),
                    });
            {
                let _clear_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mycelium offscreen 2d clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.05,
                                g: 0.05,
                                b: 0.08,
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
            }
            self.hud_2d.encode_offscreen_rgba8_overlay(
                &self.device.device,
                &self.device.queue,
                &self.assets_2d,
                &mut encoder,
                &target.view,
                true,
                (w, h),
                1.0,
                &mut self.draw_list_2d,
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

            map_read_buffer(&self.device.device, &target.readback_buf).await?;
            let mapped = target
                .readback_buf
                .slice(..)
                .get_mapped_range()
                .map_err(|err| format!("failed to map offscreen 2d buffer: {err}"))?;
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
    }

    /// Render one frame to the configured window surface (`REN-1`, `REN-2`, `REN-11`).
    pub fn render_surface_frame(&mut self, world: &World, alpha: f32) -> Result<(), String> {
        self.render_surface(
            world,
            alpha,
            #[cfg(feature = "render-3d")]
            FrameTarget::Surface,
        )
    }

    /// Keep presenting the loading overlay until scene streaming and
    /// compilation have both caught up with the extracted scene.
    #[cfg(feature = "render-3d")]
    pub fn render_loading_frame(
        &mut self,
        world: &World,
        streaming: bool,
        timed_out: bool,
    ) -> Result<(), String> {
        self.precompiler.request(PrecompileMode::LoadingGate);
        self.render_surface(
            world,
            1.0,
            FrameTarget::Loading {
                streaming,
                timed_out,
            },
        )
    }

    fn render_surface(
        &mut self,
        world: &World,
        alpha: f32,
        #[cfg(feature = "render-3d")] target: FrameTarget,
    ) -> Result<(), String> {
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

        self.sync_assets_and_dirty(world);
        #[cfg(feature = "render-3d")]
        let _ = self.sync_origin_from_world(world)?;
        self.sync_live_audio(world);

        #[cfg(feature = "render-3d")]
        crate::agent_view::render_3d_multiview_pass(
            self,
            world,
            alpha,
            width,
            height,
            device_scale,
            &frame_view,
            target,
        )?;

        #[cfg(not(feature = "render-3d"))]
        {
            let _ = alpha;
            self.hud_2d.extract_game_2d_surface(
                world,
                &mut self.assets,
                &mut self.assets_2d,
                self.white_tex_2d,
                &self.device.device,
                &self.device.queue,
                device_scale,
                &mut self.draw_list_2d,
            );
            self.hud_2d
                .append_director_overlay_into(&mut self.draw_list_2d);
            let mut encoder =
                self.device
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("mycelium 2d surface frame"),
                    });
            {
                let _clear_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mycelium 2d surface clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &frame_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.05,
                                g: 0.05,
                                b: 0.08,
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
            }
            self.hud_2d.encode_primary_overlay(
                &self.device.device,
                &self.device.queue,
                &mut encoder,
                &frame_view,
                !self.hud_2d.primary_format().is_srgb(),
                (width, height),
                device_scale,
                &mut self.draw_list_2d,
            );
            self.device.queue.submit(Some(encoder.finish()));
        }

        self.device.queue.present(surface_tex);
        Ok(())
    }

    #[cfg(feature = "render-3d")]
    pub fn sync_procedural_models(
        &mut self,
        generation: u64,
        models: Option<mycelium_api::ProceduralModels>,
    ) {
        if self.procedural_model_generation == Some(generation) && !self.procedural_models_dirty {
            return;
        }
        let mut active_assets = Vec::new();
        if let Some(models) = models {
            models(&mut |path, meshes| {
                let asset = self.assets.register_path(path);
                active_assets.push(asset);
                if let Err(err) = self.extractor.upload_procedural_model(
                    &mut self.scene,
                    &self.device,
                    &mut self.assets,
                    &mut self.materials,
                    asset,
                    meshes,
                ) {
                    log::error!("procedural model {path}: {err}");
                }
            });
        }
        let previous = std::mem::replace(&mut self.procedural_model_assets, active_assets);
        for asset in previous {
            if !self.procedural_model_assets.contains(&asset)
                && let Some(model) = self.extractor.unregister_asset_model(asset)
            {
                self.retired_procedural_models.push(model);
            }
        }
        self.procedural_model_generation = Some(generation);
        self.procedural_models_dirty = false;
    }

    #[cfg(feature = "render-3d")]
    pub fn set_instance_ray_positions(
        &mut self,
        entity: EntityId,
        positions: Option<Arc<[[f32; 3]]>>,
    ) -> Result<(), String> {
        let id = self
            .extractor
            .instance_for_entity(entity)
            .ok_or_else(|| format!("no rendered instance for {entity:?}"))?;
        self.scene
            .set_instance_ray_positions(id, positions)
            .map_err(|e| e.to_string())
    }

    #[cfg(feature = "render-3d")]
    pub fn use_material_ray_displacement(&mut self, entity: EntityId) -> Result<(), String> {
        let id = self
            .extractor
            .instance_for_entity(entity)
            .ok_or_else(|| format!("no rendered instance for {entity:?}"))?;
        self.scene
            .use_material_ray_displacement(id)
            .map_err(|e| e.to_string())
    }

    #[cfg(feature = "render-3d")]
    #[must_use]
    pub fn particle_pool_id(&self, entity: EntityId) -> Option<sgl_3d::ParticlePoolId> {
        self.extractor.particles.pool_id_for_entity(entity)
    }

    #[cfg(feature = "render-3d")]
    #[must_use]
    pub fn first_particle_pool_id(&self) -> Option<sgl_3d::ParticlePoolId> {
        self.extractor.particles.first_pool_id()
    }

    #[cfg(feature = "render-3d")]
    pub fn invalidate_ray_emission_shader(&mut self, asset: AssetId) {
        self.extractor.emission.invalidate_shader(asset);
    }

    #[cfg(feature = "render-3d")]
    pub fn instance_ray_displacement(
        &self,
        entity: EntityId,
    ) -> Result<sgl_3d::RayDisplacement, String> {
        let id = self
            .extractor
            .instance_for_entity(entity)
            .ok_or_else(|| format!("no rendered instance for {entity:?}"))?;
        self.scene.ray_displacement(id).map_err(|e| e.to_string())
    }

    pub fn sync_assets_and_dirty(&mut self, world: &World) {
        #[cfg(feature = "render-3d")]
        self.retired_procedural_models
            .retain(|&model| match self.scene.remove_model(model) {
                Ok(()) => false,
                Err(sgl_3d::SceneError::ModelInUse) => true,
                Err(err) => {
                    log::warn!("retiring procedural model: {err}");
                    false
                }
            });
        self.assets.sync_arena_symbols(world.arena());
        #[cfg(all(feature = "render-3d", target_arch = "wasm32"))]
        {
            self.glb_models.flush_async_loads(
                &mut self.scene,
                &self.device.device,
                &self.device.queue,
                |scene, device, queue, event| {
                    self.extractor
                        .handle_glb_reload_event(scene, device, queue, event);
                },
            );
        }
        if self.assets.has_dirty() {
            self.dirty_assets_scratch.clear();
            self.dirty_assets_scratch.extend(self.assets.drain_dirty());
            self.audio.invalidate_dirty(&self.dirty_assets_scratch);
            #[cfg(feature = "render-3d")]
            {
                self.preloads.invalidate_assets(&self.dirty_assets_scratch);
                self.decal_atlas.reload_dirty(
                    &mut self.scene,
                    &mut self.assets,
                    &self.dirty_assets_scratch,
                );
                self.glb_models.reload_dirty(
                    &mut self.scene,
                    &self.device.device,
                    &self.device.queue,
                    &mut self.assets,
                    &self.dirty_assets_scratch,
                    |scene, device, queue, event| {
                        if let crate::glb_loader::GlbReloadEvent::Reloaded { model_id, .. } = event {
                            self.preloads.invalidate_model(model_id);
                        }
                        self.extractor
                            .handle_glb_reload_event(scene, device, queue, event);
                    },
                );
                self.invalidated_materials_scratch.clear();
                self.materials.invalidate_dirty_assets(
                    &self.assets,
                    &self.dirty_assets_scratch,
                    &mut self.invalidated_materials_scratch,
                );
                self.procedural_models_dirty |= !self.invalidated_materials_scratch.is_empty();
                if !self.invalidated_materials_scratch.is_empty()
                    && let Err(err) = self.chunks.rebuild_chunks_for_materials(
                        &self.invalidated_materials_scratch,
                        &mut self.materials,
                        &mut self.assets,
                        &mut self.scene,
                        &self.device.device,
                        &self.device.queue,
                    )
                {
                    log::warn!("chunk material hot-reload rebuild failed: {err}");
                }
            }
            self.hud_2d.mark_dirty(&self.dirty_assets_scratch);
        }
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn prepare_3d_frame(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        device_scale: f32,
        alpha: f32,
        interactive: bool,
    ) -> Result<sgl_3d::FrameInput, String> {
        self.prepare_3d_frame_inner(
            world,
            width,
            height,
            device_scale,
            alpha,
            interactive,
            true,
            false,
            false,
        )
    }

    #[cfg(feature = "render-3d")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_3d_frame_inner(
        &mut self,
        world: &World,
        width: u32,
        height: u32,
        device_scale: f32,
        alpha: f32,
        interactive: bool,
        advance_sim: bool,
        loading_gate: bool,
        drain_all_audio: bool,
    ) -> Result<sgl_3d::FrameInput, String> {
        self.sync_assets_and_dirty(world);

        self.sync_3d_world(world)?;

        let mut need_resize = self.last_primary_size != [width, height]
            || (self.last_primary_scale - device_scale).abs() > 1e-4;
        let env_dynamic_gi = self.extractor.read_environment(world).dynamic_gi;
        let mut new_settings = if let Some(gs) = self.extractor.read_graphics_settings(world) {
            let s = graphics_settings_to_sgl(&gs);
            self.base_dynamic_gi = s.dynamic_gi;
            s
        } else {
            let mut s = self.settings_3d;
            s.dynamic_gi = self.base_dynamic_gi;
            s
        };
        if !env_dynamic_gi {
            new_settings.dynamic_gi = sgl_3d::settings::DynamicGiQuality::Off;
        }
        if new_settings != self.settings_3d {
            if sizing_changed(&self.settings_3d, &new_settings) {
                need_resize = true;
            }
            self.settings_3d = new_settings;
            if interactive {
                let mode = if self.gate_on_compile {
                    PrecompileMode::LoadingGate
                } else {
                    PrecompileMode::BackgroundWarm
                };
                self.precompiler.request(mode);
            }
        }
        if need_resize {
            self.primary_view.resize(
                &self.device.device,
                [width, height],
                device_scale,
                &self.settings_3d,
            );
            self.last_primary_size = [width, height];
            self.last_primary_scale = device_scale;
        }

        let camera_override = self.director_camera_override.map(|pose| {
            let aspect = width.max(1) as f32 / height.max(1) as f32;
            pose.to_sgl_camera(
                self.origin.render_origin_chunk,
                self.origin.chunk_size,
                aspect,
            )
        });
        let mut input = self.extractor.extract_primary_frame(
            world,
            &mut self.scene,
            &self.device.device,
            &self.device.queue,
            &self.origin,
            &self.interpolator,
            &mut self.decal_atlas,
            Some(&mut self.glb_models),
            &mut self.assets,
            &self.settings_3d,
            alpha,
            [width, height],
            camera_override,
            self.elapsed_seconds,
            self.frame_time_ms,
            true,
        )?;
        self.glb_models.bind_pending_shaders(
            &mut self.shaders,
            &mut self.scene,
            &self.device.queue,
        )?;
        let sim_dt = if advance_sim
            && !self.presentation_paused
            && !self.precompiler.is_loading_gate_active()
        {
            self.frame_time_ms * 0.001
        } else {
            0.0
        };
        self.sync_water_with_alpha(world, self.settings_3d.ocean, sim_dt, alpha)?;
        self.sync_scene_fx(world, sim_dt)?;
        let default_mat = self.chunks.default_material();
        self.preloads.sync_and_warm(
            world,
            &input.camera,
            loading_gate || self.precompiler.is_loading_gate_active(),
            drain_all_audio,
            &mut self.scene,
            &self.device.device,
            &self.device.queue,
            &mut self.assets,
            &mut self.glb_models,
            &mut self.shaders,
            &mut self.decal_atlas,
            &mut self.materials,
            default_mat,
            &mut self.audio,
            &self.extractor.particles,
        )?;
        if self.director_camera_override.is_none() {
            input.hdr_effect = self.shaders.frame_effect(world, &self.scene, false);
        }
        self.shaders
            .apply_sky_layer(world, &self.scene, &mut input, false);
        input.outline = self.prepare_director_outline();
        Ok(input)
    }

    #[cfg(feature = "render-3d")]
    /// Extract fields and emissions for custom views. Only primary frames supply elapsed time.
    pub fn sync_scene_fx(&mut self, world: &World, sim_dt: f32) -> Result<(), String> {
        let dt = if self.presentation_paused || self.precompiler.is_loading_gate_active() {
            0.
        } else {
            sim_dt
        };
        self.extractor.sync_scene_fx(
            world,
            &self.origin,
            &mut self.scene,
            &self.device,
            &self.glb_models,
            &mut self.materials,
            &mut self.assets,
            dt,
        )
    }

    #[cfg(feature = "render-3d")]
    /// Synchronize scene-wide water before drawing custom views. Pass zero seconds
    /// for inspection. Repeated calls share the next primary frame's wave step.
    pub fn sync_water(
        &mut self,
        world: &World,
        quality: sgl_3d::settings::OceanQuality,
        dt: f32,
    ) -> Result<(), String> {
        self.sync_water_with_alpha(world, quality, dt, 1.0)
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn sync_water_with_alpha(
        &mut self,
        world: &World,
        quality: sgl_3d::settings::OceanQuality,
        dt: f32,
        alpha: f32,
    ) -> Result<(), String> {
        self.extractor
            .water
            .sync(
                world,
                &self.origin,
                &self.interpolator,
                alpha,
                &mut self.scene,
                &self.device,
                &self.glb_models,
                &mut self.materials,
                &mut self.shaders,
                quality,
                dt,
            )
            .map_err(|e| format!("water extraction: {e}"))
    }

    #[cfg(feature = "render-3d")]
    /// Finish a custom-view frame driven via [`Self::sync_water`] / [`Self::sync_scene_fx`]
    /// so pending water/particle steps reset and detached GPU resources retire.
    pub fn finish_custom_frame(&mut self) -> Result<(), String> {
        self.renderer_3d.finish_frame(&mut self.scene);
        self.extractor.particles.finish();
        self.extractor
            .emission
            .retire_unused(&mut self.scene)
            .map_err(|e| e.to_string())?;
        self.extractor
            .water
            .finish(&mut self.scene)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    #[cfg(feature = "render-3d")]
    /// Reclaim unused PBR material variants after chunk evictions, detaching any
    /// obsolete ray-emission bindings so evicted variants are never pinned.
    pub fn release_unused_materials(&mut self) {
        let queue = &self.device.queue;
        let emission = &mut self.extractor.emission;
        self.materials
            .release_unused_with(&mut self.scene, &self.chunks, |scene, id| {
                emission.retiring_material(scene, queue, id);
            });
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn post_finish_frame_3d(
        &mut self,
        input: &sgl_3d::FrameInput,
    ) -> Result<(), String> {
        self.extractor.particles.finish();
        self.extractor
            .emission
            .retire_unused(&mut self.scene)
            .map_err(|e| e.to_string())?;
        self.extractor
            .water
            .finish(&mut self.scene)
            .map_err(|e| e.to_string())?;
        self.extractor.mark_primary_frame_finished();
        self.decal_atlas.retire_bootstrap_and_stale(&mut self.scene);
        self.materials.collect_retired_if(&mut self.scene, |id| {
            self.chunks.is_material_pending_or_in_flight(id)
        });
        let timing_ref = if self.gpu_timing_enabled {
            self.gpu_timing.as_ref()
        } else {
            None
        };
        self.extractor.step_live_probe_refreshes(
            &mut self.renderer_3d,
            &self.device.device,
            &self.device.queue,
            &mut self.scene,
            &mut self.primary_view,
            input,
            &self.settings_3d,
            timing_ref,
        );
        Ok(())
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn sync_origin_from_world(&mut self, world: &World) -> Result<ChunkCoord, String> {
        let cam_chunk = self
            .director_camera_override
            .map(|pose| pose.eye.chunk)
            .unwrap_or_else(|| self.extractor.find_primary_camera_chunk(world));
        if let Some(delta) = self.origin.update(cam_chunk) {
            self.scene
                .move_origin(&self.device.device, &self.device.queue, delta)
                .map_err(|err| format!("Scene::move_origin failed: {err}"))?;
            self.extractor.on_origin_moved(delta);
        }
        Ok(cam_chunk)
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn sync_3d_world(&mut self, world: &World) -> Result<(), String> {
        let cam_chunk = self.sync_origin_from_world(world)?;
        self.chunks.flush(
            &mut self.scene,
            &self.device.device,
            &self.device.queue,
            cam_chunk,
            self.origin.render_origin_chunk,
            self.origin.chunk_size,
            self.chunk_budget,
        )?;
        self.materials.collect_retired_if(&mut self.scene, |id| {
            self.chunks.is_material_pending_or_in_flight(id)
        });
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
            .map_err(|err| format!("Scene::move_origin failed: {err}"))?;
        self.extractor.on_origin_moved(delta_metres);
        Ok(())
    }

    /// No-op origin shift when `render-3d` is disabled.
    #[cfg(not(feature = "render-3d"))]
    pub fn move_origin(&mut self, _delta_metres: Vec3) -> Result<(), String> {
        Ok(())
    }
}

fn resample_rgba8_box_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    dst: &mut [u8],
) {
    if src_w == dst_w && src_h == dst_h {
        dst.copy_from_slice(src);
        return;
    }
    let scale_x = (src_w as f32) / (dst_w as f32);
    let scale_y = (src_h as f32) / (dst_h as f32);
    if src_w >= dst_w && src_h >= dst_h {
        for dy in 0..dst_h {
            let fy0 = (dy as f32) * scale_y;
            let fy1 = ((dy + 1) as f32) * scale_y;
            let sy_start = (fy0.floor() as u32).min(src_h - 1);
            let sy_end = (fy1.ceil() as u32).clamp(sy_start + 1, src_h);
            for dx in 0..dst_w {
                let fx0 = (dx as f32) * scale_x;
                let fx1 = ((dx + 1) as f32) * scale_x;
                let sx_start = (fx0.floor() as u32).min(src_w - 1);
                let sx_end = (fx1.ceil() as u32).clamp(sx_start + 1, src_w);
                let mut acc = [0.0_f32; 4];
                let mut weight_sum = 0.0_f32;
                for sy in sy_start..sy_end {
                    let wy = ((sy + 1) as f32).min(fy1) - (sy as f32).max(fy0);
                    if wy <= 0.0 {
                        continue;
                    }
                    let row_off = (sy as usize) * (src_w as usize) * 4;
                    for sx in sx_start..sx_end {
                        let wx = ((sx + 1) as f32).min(fx1) - (sx as f32).max(fx0);
                        if wx <= 0.0 {
                            continue;
                        }
                        let w = wx * wy;
                        let off = row_off + (sx as usize) * 4;
                        acc[0] += f32::from(src[off]) * w;
                        acc[1] += f32::from(src[off + 1]) * w;
                        acc[2] += f32::from(src[off + 2]) * w;
                        acc[3] += f32::from(src[off + 3]) * w;
                        weight_sum += w;
                    }
                }
                let out_off = ((dy * dst_w + dx) as usize) * 4;
                if weight_sum > 0.0 {
                    let inv = 1.0 / weight_sum;
                    dst[out_off] = (acc[0] * inv).round().clamp(0.0, 255.0) as u8;
                    dst[out_off + 1] = (acc[1] * inv).round().clamp(0.0, 255.0) as u8;
                    dst[out_off + 2] = (acc[2] * inv).round().clamp(0.0, 255.0) as u8;
                    dst[out_off + 3] = (acc[3] * inv).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    } else {
        let max_x = (src_w - 1) as f32;
        let max_y = (src_h - 1) as f32;
        for dy in 0..dst_h {
            let v = (((dy as f32) + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
            let y0 = v.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let ty = v - (y0 as f32);
            for dx in 0..dst_w {
                let u = (((dx as f32) + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
                let x0 = u.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let tx = u - (x0 as f32);
                let o00 = ((y0 * src_w + x0) as usize) * 4;
                let o10 = ((y0 * src_w + x1) as usize) * 4;
                let o01 = ((y1 * src_w + x0) as usize) * 4;
                let o11 = ((y1 * src_w + x1) as usize) * 4;
                let out_off = ((dy * dst_w + dx) as usize) * 4;
                for c in 0..4 {
                    let top = f32::from(src[o00 + c]) * (1.0 - tx) + f32::from(src[o10 + c]) * tx;
                    let bot = f32::from(src[o01 + c]) * (1.0 - tx) + f32::from(src[o11 + c]) * tx;
                    let val = top * (1.0 - ty) + bot * ty;
                    dst[out_off + c] = val.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

#[cfg(all(test, feature = "render-3d", not(target_arch = "wasm32")))]
mod tests {
    use glam::Vec3;
    use mycelium_api::{Camera3d, Environment3d, SimRole, WorldHost, WorldPos3d, WorldTransform3d};
    use mycelium_ecs::World;
    use mycelium_schema::{ChunkCoord, EntityFlags, SymbolId};

    use super::RenderBridge;
    use crate::AgentCameraPose;

    #[test]
    fn camera_following_probes_move_with_the_director_view() {
        let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
            eprintln!("skipping Director lighting test: no GPU adapter");
            return;
        };

        let mut world = World::new(99, 60, SimRole::Standalone);
        world.set_tuner(Environment3d::indoor());
        let player_eye = Vec3::new(2.0, 2.0, 2.0);
        let director_eye = Vec3::new(24.0, 2.0, 2.0);
        let cam_e = world.reserve_entity();
        world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        world.flush_commands();
        world.insert_component(cam_e, Camera3d::default()).unwrap();
        world
            .insert_component(
                cam_e,
                WorldTransform3d {
                    local_position: player_eye,
                    ..Default::default()
                },
            )
            .unwrap();

        let mut observe = |pose, eye: Vec3| {
            bridge.director_camera_override = pose;
            let input = bridge
                .prepare_3d_frame(&world, 64, 64, 1.0, 1.0, false)
                .unwrap();
            assert!((input.camera.eye - eye).length() < 1e-4);
            let gi = bridge
                .renderer_3d
                .dynamic_gi_in_effect(&bridge.settings_3d, &bridge.scene);
            if bridge.scene.ray_data() != sgl_3d::RayData::Disabled {
                assert_ne!(gi, sgl_3d::settings::DynamicGiQuality::Off);
            }
        };
        observe(None, player_eye);
        observe(
            Some(AgentCameraPose {
                eye: WorldPos3d::new(ChunkCoord::ZERO, director_eye),
                look_at: WorldPos3d::new(ChunkCoord::ZERO, director_eye + Vec3::NEG_Z),
                ..AgentCameraPose::default()
            }),
            director_eye,
        );
        observe(None, player_eye);
    }
}
