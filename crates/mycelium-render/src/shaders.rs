//! Validated WGSL shader hot-swapping (`REN-9`) and hitch-free pipeline precompilation (`REN-8`).

#[cfg(target_arch = "wasm32")]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar, Mutex, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use mycelium_api::{Component, HdrEffect3d, WorldHost};
use mycelium_ecs::World;
use mycelium_schema::AssetId;
use rustc_hash::FxHashMap;
use sgl_3d::settings::Settings;
use sgl_3d::{
    CompileError, CompileJob, FrameInput, HdrEffectId, MaterialId, MaterialShader, Renderer, Scene,
    SceneError, ShaderId, ShaderSource, View, ViewFrame, ViewOutput, shader::ShaderError,
};

/// Structured WGSL validation / compile diagnostic surfaced to `mycelium-dev` MCP tools (`REN-9`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderCompileDiagnostic {
    pub label: String,
    pub kind: String,
    pub message: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

impl std::fmt::Display for ShaderCompileDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.line, self.column) {
            (Some(l), Some(c)) => write!(
                f,
                "{} ({}:{}:{}): {}",
                self.label, self.kind, l, c, self.message
            ),
            _ => write!(f, "{} ({}): {}", self.label, self.kind, self.message),
        }
    }
}

impl std::error::Error for ShaderCompileDiagnostic {}

impl ShaderCompileDiagnostic {
    fn from_scene_error(label: String, err: SceneError) -> Self {
        match err {
            SceneError::Shader(shader_err) => Self::from_shader_error(label, shader_err),
            other => Self {
                label,
                kind: "SceneError".into(),
                message: other.to_string(),
                line: None,
                column: None,
            },
        }
    }

    fn from_shader_error(label: String, err: ShaderError) -> Self {
        let message = err.to_string();
        match err {
            ShaderError::Parse {
                message,
                line,
                column,
            } => Self {
                label,
                kind: "Parse".into(),
                message,
                line: (line > 0).then_some(line),
                column: (column > 0).then_some(column),
            },
            ShaderError::Validate { message } => Self {
                label,
                kind: "Validate".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::MissingFunction { .. } => Self::simple(label, "MissingFunction", message),
            ShaderError::Signature { .. } => Self::simple(label, "Signature", message),
            ShaderError::Forbidden { .. } => Self::simple(label, "Forbidden", message),
            ShaderError::Discard { .. } => Self::simple(label, "Discard", message),
            ShaderError::UnboundedLoop { .. } => Self::simple(label, "UnboundedLoop", message),
            ShaderError::LoopBudget { .. } => Self::simple(label, "LoopBudget", message),
            ShaderError::SceneDepthInVertex { .. } => {
                Self::simple(label, "SceneDepthInVertex", message)
            }
            ShaderError::NonUniformDerivative { .. } => {
                Self::simple(label, "NonUniformDerivative", message)
            }
            ShaderError::NameTaken { .. } => Self::simple(label, "NameTaken", message),
            ShaderError::ParamsTooLarge { .. } => Self::simple(label, "ParamsTooLarge", message),
        }
    }

    fn simple(label: String, kind: &str, message: String) -> Self {
        Self {
            label,
            kind: kind.into(),
            message,
            line: None,
            column: None,
        }
    }
}

#[derive(Clone, Copy, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SurfaceOptions {
    displacement_bound: f32,
    reflective_blend: bool,
}

impl SurfaceOptions {
    fn parse(wgsl: &str, label: &str) -> Result<Option<Self>, ShaderCompileDiagnostic> {
        const PREFIX: &str = "// mycelium:";
        let Some(header) = wgsl
            .lines()
            .next()
            .and_then(|line| line.strip_prefix(PREFIX))
        else {
            return Ok(None);
        };
        let options: Self = ron::from_str(header).map_err(|err| ShaderCompileDiagnostic {
            label: label.to_owned(),
            kind: "SurfaceOptions".into(),
            message: err.code.to_string(),
            line: Some(1),
            column: Some((PREFIX.len() + err.span.start.col) as u32),
        })?;
        if !options.displacement_bound.is_finite() || options.displacement_bound < 0.0 {
            return Err(ShaderCompileDiagnostic::simple(
                label.to_owned(),
                "SurfaceOptions",
                "displacement_bound must be finite and nonnegative".into(),
            ));
        }
        Ok(Some(options))
    }
}

#[derive(Clone, Copy)]
struct SurfaceShader {
    id: ShaderId,
    options: Option<SurfaceOptions>,
}

/// Manages validated WGSL surface shaders and HDR full-screen effects (`REN-9`).
/// Failing edits leave the previously active shader intact and return [`ShaderCompileDiagnostic`].
#[derive(Default)]
pub struct ShaderRegistry {
    surface_shaders: FxHashMap<AssetId, SurfaceShader>,
    bound_materials: FxHashMap<AssetId, Vec<MaterialId>>,
    hdr_effects: FxHashMap<AssetId, HdrEffectId>,
}

impl ShaderRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn surface_shader_id(&self, asset: AssetId) -> Option<ShaderId> {
        self.surface_shaders.get(&asset).map(|s| s.id)
    }

    #[must_use]
    pub fn hdr_effect_id(&self, asset: AssetId) -> Option<HdrEffectId> {
        self.hdr_effects.get(&asset).copied()
    }

    /// Resolve the active generation here. World snapshots hold only the asset
    /// path and values, and can be rendered with an independent SGL scene.
    pub(crate) fn frame_effect(
        &self,
        world: &World,
        scene: &Scene,
        planning: bool,
    ) -> Option<sgl_3d::HdrEffect> {
        if self.hdr_effects.is_empty() {
            return None;
        }
        let cid = world.component_id_by_slug(HdrEffect3d::SCHEMA.slug)?;
        let mut selected = None;
        world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
            if selected.is_none() && !entities.is_empty() {
                selected = Some(HdrEffect3d::read_component_bytes(
                    &cols[0][..HdrEffect3d::SCHEMA.size],
                ));
            }
        });
        let effect = selected.filter(|e| e.enabled || planning)?;
        let id = self.hdr_effect_id(effect.shader)?;
        scene
            .hdr_effect(id, bytemuck::bytes_of(&effect.params.to_array()))
            .ok()
    }

    pub(crate) fn bind_glb_materials(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        asset: AssetId,
        materials: &[MaterialId],
    ) -> Result<(), String> {
        // GLB reload replaces its materials. Drop superseded handles before tracking the new ones.
        if let Some(bound) = self.bound_materials.get_mut(&asset) {
            bound.retain(|&id| scene.material(id).is_ok());
        }
        for &id in materials {
            // A shader can first become available after the GLB (e.g. fixing invalid WGSL).
            self.bind_material_shader(asset, id);
            if let Some(shader) = self.surface_shaders.get(&asset) {
                set_surface_shader(scene, queue, id, shader.id, shader.options)
                    .map_err(|err| err.to_string())?;
            }
        }
        Ok(())
    }

    /// Track `material` as using surface shader `asset` so hot-reloads rebind it automatically.
    pub fn bind_material_shader(&mut self, asset: AssetId, material: MaterialId) {
        let list = self.bound_materials.entry(asset).or_default();
        if !list.contains(&material) {
            list.push(material);
        }
    }

    /// Validate, register, or hot-swap a surface shader (`Scene::add_shader`).
    /// On WGSL/validation error (e.g. exceeding `SHADER_LOOP_BUDGET`), the previous shader stays active.
    pub fn register_or_reload_surface_shader(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        asset: AssetId,
        label: impl Into<String>,
        wgsl: &str,
    ) -> Result<ShaderId, ShaderCompileDiagnostic> {
        let label = label.into();
        let options = SurfaceOptions::parse(wgsl, &label)?;
        let new_id = scene
            .add_shader(ShaderSource {
                wgsl: wgsl.to_owned(),
                label: label.clone(),
            })
            .map_err(|err| ShaderCompileDiagnostic::from_scene_error(label.clone(), err))?;

        let old = self.surface_shaders.insert(
            asset,
            SurfaceShader {
                id: new_id,
                options,
            },
        );
        // Removing a header resets its overrides. Unmarked shaders leave caller-authored
        // material values alone, including any explicitly assigned culling bound.
        let options = options.or_else(|| old?.options.map(|_| SurfaceOptions::default()));
        if let Some(materials) = self.bound_materials.get(&asset) {
            for &mat_id in materials {
                let _ = set_surface_shader(scene, queue, mat_id, new_id, options);
            }
        }
        if let Some(old) = old {
            let _ = scene.remove_shader(old.id);
        }
        Ok(new_id)
    }

    /// Validate, register, or hot-swap an HDR post-effect shader (`Scene::add_hdr_effect`).
    /// On error, the previous effect stays active.
    pub fn register_or_reload_hdr_effect(
        &mut self,
        scene: &mut Scene,
        asset: AssetId,
        label: impl Into<String>,
        wgsl: &str,
    ) -> Result<HdrEffectId, ShaderCompileDiagnostic> {
        let label = label.into();
        let new_id = scene
            .add_hdr_effect(ShaderSource {
                wgsl: wgsl.to_owned(),
                label: label.clone(),
            })
            .map_err(|err| ShaderCompileDiagnostic::from_scene_error(label.clone(), err))?;

        if let Some(old_id) = self.hdr_effects.insert(asset, new_id) {
            let _ = scene.remove_hdr_effect(old_id);
        }
        Ok(new_id)
    }
}

fn set_surface_shader(
    scene: &mut Scene,
    queue: &wgpu::Queue,
    id: MaterialId,
    shader: ShaderId,
    options: Option<SurfaceOptions>,
) -> Result<(), SceneError> {
    let mut values = scene.material(id)?;
    let displacement_bound = if let Some(options) = options {
        if let sgl_3d::AlphaMode::Blend { .. } = values.alpha {
            values.alpha = sgl_3d::AlphaMode::Blend {
                receives_screen_space_reflections: options.reflective_blend,
                keeps_specular: options.reflective_blend,
            };
        }
        options.displacement_bound
    } else {
        values.shader.map_or(0., |s| s.displacement_bound)
    };
    // SGL initializes the shader's material parameter block to zero on assignment.
    values.shader = Some(MaterialShader {
        shader,
        displacement_bound,
    });
    scene.set_material(queue, id, values)
}

/// Result of pipeline precompilation (`REN-8`).
#[derive(Clone, Debug, Default)]
pub struct CompileStats {
    pub passes: usize,
    pub jobs_run: usize,
    pub ready: bool,
    pub errors: Vec<CompileError>,
}

/// Pipeline precompilation mode (`REN-8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrecompileMode {
    /// Initial load, scene transition, or gated tier change: compiles against `primary_view`
    /// while `RenderBridge` presents a lightweight loading frame until `pending == 0`.
    LoadingGate,
    /// Live `dev` shader/model hot-add or settings tweak: compiles against a lazy 64x64 scratch
    /// `sgl_3d::View` so shared `Renderer` pipelines warm without resetting `primary_view` history.
    BackgroundWarm,
}

/// Minimum WebGPU pipeline compile jobs executed per browser frame (`D-25`, `REN-8`).
pub const MIN_WASM_COMPILE_JOBS_PER_FRAME: usize = 4;
/// Default WebGPU pipeline compile jobs executed per browser frame (`D-25`, `REN-8`).
pub const DEFAULT_WASM_COMPILE_JOBS_PER_FRAME: usize = 8;
/// Maximum WebGPU pipeline compile jobs executed per browser frame (`D-25`, `REN-8`).
pub const MAX_WASM_COMPILE_JOBS_PER_FRAME: usize = 16;

/// Live precompilation progress surfaced via `RenderStatus` (`REN-8`).
#[derive(Clone, Debug, Default)]
pub struct PrecompileProgress {
    pub active: bool,
    pub mode: Option<PrecompileMode>,
    pub jobs_dispatched: usize,
    pub total_jobs_seen: usize,
    pub pending: usize,
    pub last_label: Option<String>,
    pub errors: Vec<CompileError>,
}

impl PrecompileProgress {
    /// Number of compile jobs completed so far in the current pass.
    #[must_use]
    pub fn completed_jobs(&self) -> usize {
        self.total_jobs_seen.saturating_sub(self.pending)
    }

    /// Monotonic completion ratio in `[0.0, 1.0]` for loading progress bars.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.total_jobs_seen == 0 {
            if self.active && self.pending > 0 {
                0.0
            } else {
                1.0
            }
        } else {
            (self.completed_jobs() as f32 / self.total_jobs_seen as f32).clamp(0.0, 1.0)
        }
    }
}

/// Persistent native background worker pool executing `sgl_3d::CompileJob`s without per-frame
/// thread spawning (`ARCH-4`, `REN-8`).
#[cfg(not(target_arch = "wasm32"))]
pub struct CompileWorkerPool {
    sender: Option<mpsc::Sender<CompileJob>>,
    in_flight: Arc<(Mutex<usize>, Condvar)>,
    handles: Vec<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for CompileWorkerPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl CompileWorkerPool {
    #[must_use]
    pub fn new() -> Self {
        let count = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        Self::with_threads(count)
    }

    #[must_use]
    pub fn with_threads(count: usize) -> Self {
        let count = count.clamp(1, 8);
        let (tx, rx) = mpsc::channel::<CompileJob>();
        let rx = Arc::new(Mutex::new(rx));
        let in_flight = Arc::new((Mutex::new(0usize), Condvar::new()));
        let mut handles = Vec::with_capacity(count);
        for idx in 0..count {
            let rx = Arc::clone(&rx);
            let in_flight = Arc::clone(&in_flight);
            let builder = std::thread::Builder::new().name(format!("mycelium-compile-{idx}"));
            let spawn_fn = move || {
                loop {
                    let next_job = {
                        let Ok(guard) = rx.lock() else {
                            break;
                        };
                        guard.recv().ok()
                    };
                    let Some(job) = next_job else {
                        break;
                    };
                    job.run();
                    let (lock, cvar) = &*in_flight;
                    if let Ok(mut pending) = lock.lock() {
                        *pending = pending.saturating_sub(1);
                        if *pending == 0 {
                            cvar.notify_all();
                        }
                    }
                }
            };
            if let Ok(handle) = builder.spawn(spawn_fn) {
                handles.push(handle);
            }
        }
        Self {
            sender: Some(tx),
            in_flight,
            handles,
        }
    }

    pub fn submit(&self, job: CompileJob) {
        let (lock, _) = &*self.in_flight;
        if let Ok(mut pending) = lock.lock() {
            *pending = pending.saturating_add(1);
        }
        if let Some(tx) = &self.sender
            && let Err(err) = tx.send(job)
        {
            // Fallback: run inline if worker pool failed to spawn.
            err.0.run();
            if let Ok(mut pending) = lock.lock() {
                *pending = pending.saturating_sub(1);
                if *pending == 0 {
                    self.in_flight.1.notify_all();
                }
            }
        }
    }

    pub fn wait_idle(&self) {
        let (lock, cvar) = &*self.in_flight;
        if let Ok(mut pending) = lock.lock() {
            while *pending > 0 {
                pending = match cvar.wait(pending) {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for CompileWorkerPool {
    fn drop(&mut self) {
        self.sender.take();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Cross-target incremental pipeline precompiler owning a persistent native worker pool or
/// bounded `wasm32` per-frame job queue (`REN-8`).
pub struct PipelinePrecompiler {
    #[cfg(not(target_arch = "wasm32"))]
    workers: CompileWorkerPool,
    #[cfg(target_arch = "wasm32")]
    wasm_queue: VecDeque<CompileJob>,
    pub wasm_jobs_per_frame: usize,
    scratch: Option<(View, wgpu::Texture, wgpu::TextureView)>,
    progress: PrecompileProgress,
}

impl Default for PipelinePrecompiler {
    fn default() -> Self {
        Self::new()
    }
}

impl PipelinePrecompiler {
    #[must_use]
    pub fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            workers: CompileWorkerPool::new(),
            #[cfg(target_arch = "wasm32")]
            wasm_queue: VecDeque::new(),
            wasm_jobs_per_frame: DEFAULT_WASM_COMPILE_JOBS_PER_FRAME,
            scratch: None,
            progress: PrecompileProgress::default(),
        }
    }

    /// Configure the per-frame `wasm32` compile job budget, clamped to `4..=16` (`D-25`).
    pub fn set_wasm_jobs_per_frame(&mut self, jobs: usize) {
        self.wasm_jobs_per_frame = jobs.clamp(
            MIN_WASM_COMPILE_JOBS_PER_FRAME,
            MAX_WASM_COMPILE_JOBS_PER_FRAME,
        );
    }

    /// Schedule incremental precompilation in `mode`.
    pub fn request(&mut self, mode: PrecompileMode) {
        if self.progress.active && self.progress.mode == Some(PrecompileMode::LoadingGate) {
            return;
        }
        if !self.progress.active || mode == PrecompileMode::LoadingGate {
            self.progress.jobs_dispatched = 0;
            self.progress.total_jobs_seen = 0;
            self.progress.pending = 0;
            self.progress.last_label = None;
        }
        self.progress.active = true;
        self.progress.mode = Some(mode);
        self.progress.errors.clear();
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.progress.active
    }

    #[must_use]
    pub fn is_loading_gate_active(&self) -> bool {
        self.progress.active && self.progress.mode == Some(PrecompileMode::LoadingGate)
    }

    #[must_use]
    pub fn is_background_warm_active(&self) -> bool {
        self.progress.active && self.progress.mode == Some(PrecompileMode::BackgroundWarm)
    }

    #[must_use]
    pub fn progress(&self) -> &PrecompileProgress {
        &self.progress
    }

    /// Advance `LoadingGate` precompilation against `primary_view`. Returns `true` when finished (`pending == 0`).
    #[allow(clippy::too_many_arguments)]
    pub fn step_loading_gate(
        &mut self,
        renderer: &mut Renderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        primary_view: &mut View,
        input: &FrameInput,
        settings: &Settings,
        output: ViewOutput<'_>,
    ) -> bool {
        let mut views = [ViewFrame {
            view: primary_view,
            input,
            settings,
            output,
            timing: None,
        }];
        self.step_views(renderer, device, queue, scene, &mut views)
    }

    /// Advance `BackgroundWarm` precompilation against a lazy 64x64 scratch view so `primary_view`'s
    /// temporal histories remain intact. Returns `true` when finished (`pending == 0`).
    #[allow(clippy::too_many_arguments)]
    pub fn step_background_warm(
        &mut self,
        renderer: &mut Renderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        input: &FrameInput,
        settings: &Settings,
    ) -> bool {
        if self.scratch.is_none() {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mycelium precompile scratch"),
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let tex_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            match View::new(
                renderer,
                device,
                queue,
                wgpu::TextureFormat::Rgba8Unorm,
                [64, 64],
                1.0,
                settings,
            ) {
                Ok(view) => self.scratch = Some((view, texture, tex_view)),
                Err(_) => {
                    self.progress.active = false;
                    self.progress.mode = None;
                    return true;
                }
            }
        }
        let Some((mut scratch_view, scratch_tex, scratch_tex_view)) = self.scratch.take() else {
            return true;
        };
        scratch_view.resize(device, [64, 64], 1.0, settings);
        let done = {
            let mut views = [ViewFrame {
                view: &mut scratch_view,
                input,
                settings,
                output: ViewOutput::Texture(&scratch_tex_view),
                timing: None,
            }];
            self.step_views(renderer, device, queue, scene, &mut views)
        };
        self.scratch = Some((scratch_view, scratch_tex, scratch_tex_view));
        done
    }

    fn step_views(
        &mut self,
        renderer: &mut Renderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        views: &mut [ViewFrame<'_>],
    ) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let budget = self.wasm_jobs_per_frame.clamp(
                MIN_WASM_COMPILE_JOBS_PER_FRAME,
                MAX_WASM_COMPILE_JOBS_PER_FRAME,
            );
            let mut ran = 0usize;
            while ran < budget {
                let Some(job) = self.wasm_queue.pop_front() else {
                    break;
                };
                self.progress.last_label = Some(job.label().to_owned());
                job.run();
                self.progress.jobs_dispatched += 1;
                ran += 1;
            }

            // `sgl_3d::Renderer::compile` is O(1) while `outstanding > 0` (returns `jobs: []`,
            // `pending: outstanding`, plus any completed shader compile errors). When `wasm_queue`
            // is empty and `outstanding == 0`, it discovers the next wave of jobs.
            let compilation = renderer.compile(device, queue, scene, views);
            self.progress.total_jobs_seen += compilation.jobs.len();
            self.progress.errors.extend(compilation.errors);

            for job in compilation.jobs {
                if ran < budget {
                    self.progress.last_label = Some(job.label().to_owned());
                    job.run();
                    self.progress.jobs_dispatched += 1;
                    ran += 1;
                } else {
                    self.wasm_queue.push_back(job);
                }
            }

            // Every `CompileJob` created by `renderer.compile` already incremented `sgl-3d`'s
            // internal `outstanding` counter; after running `ran` jobs on `wasm32` (some async,
            // some immediate), `compilation.pending.max(self.wasm_queue.len())` upper-bounds
            // remaining work, and when `wasm_queue` drains, one follow-up `renderer.compile`
            // confirms `pending == 0` (queuing any newly discovered wave for the next frame).
            self.progress.pending = if !self.wasm_queue.is_empty() {
                compilation.pending.max(self.wasm_queue.len())
            } else if ran > 0 {
                let follow_up = renderer.compile(device, queue, scene, views);
                self.progress.total_jobs_seen += follow_up.jobs.len();
                self.progress.errors.extend(follow_up.errors);
                for job in follow_up.jobs {
                    self.wasm_queue.push_back(job);
                }
                follow_up.pending.max(self.wasm_queue.len())
            } else {
                compilation.pending
            };
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let compilation = renderer.compile(device, queue, scene, views);
            self.progress.total_jobs_seen += compilation.jobs.len();
            self.progress.errors.extend(compilation.errors);

            for job in compilation.jobs {
                self.progress.last_label = Some(job.label().to_owned());
                self.workers.submit(job);
                self.progress.jobs_dispatched += 1;
            }
            self.progress.pending = compilation.pending;
        }

        if self.progress.pending == 0 {
            self.progress.active = false;
            self.progress.mode = None;
            true
        } else {
            false
        }
    }

    /// Synchronously compile all pipelines needed by `views` using the persistent native worker pool
    /// (for headless tests, CLI pre-warm, and `render_offscreen_rgba8`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn compile_blocking(
        &mut self,
        renderer: &mut Renderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        views: &mut [ViewFrame<'_>],
    ) -> CompileStats {
        let mut stats = CompileStats::default();
        if views.is_empty() {
            stats.ready = true;
            return stats;
        }
        const MAX_PASSES: usize = 32;
        for _ in 0..MAX_PASSES {
            stats.passes += 1;
            let compilation = renderer.compile(device, queue, scene, views);
            self.progress.errors.extend(compilation.errors.clone());
            stats.errors.extend(compilation.errors);

            if compilation.jobs.is_empty() {
                stats.ready = compilation.pending == 0;
                self.progress.pending = compilation.pending;
                if stats.ready {
                    self.progress.active = false;
                    self.progress.mode = None;
                    break;
                }
                self.workers.wait_idle();
                continue;
            }

            let job_count = compilation.jobs.len();
            self.progress.total_jobs_seen += job_count;
            stats.jobs_run += job_count;
            for job in compilation.jobs {
                self.progress.last_label = Some(job.label().to_owned());
                self.workers.submit(job);
                self.progress.jobs_dispatched += 1;
            }
            self.workers.wait_idle();
        }
        stats
    }
}

/// Run `sgl_3d::Renderer::compile` planning passes and execute `CompileJob`s across a
/// `CompileWorkerPool` until all pipelines for `views` are compiled (`REN-8`).
#[cfg(not(target_arch = "wasm32"))]
pub fn compile_scene_pipelines(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &mut Scene,
    views: &mut [ViewFrame<'_>],
) -> CompileStats {
    let mut precompiler = PipelinePrecompiler::new();
    precompiler.compile_blocking(renderer, device, queue, scene, views)
}

/// Execute up to `max_jobs_per_slice` (`8..=16` recommended) WebGPU async compile jobs per
/// browser frame without blocking (`REN-8`).
#[cfg(target_arch = "wasm32")]
pub fn compile_scene_pipelines_slice(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &mut Scene,
    views: &mut [ViewFrame<'_>],
    max_jobs_per_slice: usize,
) -> CompileStats {
    let mut stats = CompileStats::default();
    if views.is_empty() {
        stats.ready = true;
        return stats;
    }
    stats.passes = 1;
    let compilation = renderer.compile(device, queue, scene, views);
    stats.errors = compilation.errors;
    stats.ready = compilation.pending == 0;
    let limit = max_jobs_per_slice.clamp(
        MIN_WASM_COMPILE_JOBS_PER_FRAME,
        MAX_WASM_COMPILE_JOBS_PER_FRAME,
    );
    for (idx, job) in compilation.jobs.into_iter().enumerate() {
        if idx < limit {
            job.run();
            stats.jobs_run += 1;
        } else {
            drop(job);
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wasm_compile_budget_clamps_to_4_through_16_and_progress_is_monotonic() {
        let mut pre = PipelinePrecompiler::new();
        assert_eq!(pre.wasm_jobs_per_frame, DEFAULT_WASM_COMPILE_JOBS_PER_FRAME);

        pre.set_wasm_jobs_per_frame(0);
        assert_eq!(pre.wasm_jobs_per_frame, MIN_WASM_COMPILE_JOBS_PER_FRAME);
        pre.set_wasm_jobs_per_frame(1);
        assert_eq!(pre.wasm_jobs_per_frame, 4);
        pre.set_wasm_jobs_per_frame(8);
        assert_eq!(pre.wasm_jobs_per_frame, 8);
        pre.set_wasm_jobs_per_frame(64);
        assert_eq!(pre.wasm_jobs_per_frame, MAX_WASM_COMPILE_JOBS_PER_FRAME);

        pre.request(PrecompileMode::LoadingGate);
        assert!(pre.is_loading_gate_active());
        assert_eq!(pre.progress().total_jobs_seen, 0);

        let mut progress = PrecompileProgress {
            active: true,
            mode: Some(PrecompileMode::LoadingGate),
            jobs_dispatched: 0,
            total_jobs_seen: 20,
            pending: 20,
            last_label: Some("pbr_opaque".to_string()),
            errors: Vec::new(),
        };
        assert_eq!(progress.completed_jobs(), 0);
        assert!((progress.fraction() - 0.0).abs() < 1e-6);

        progress.pending = 12;
        assert_eq!(progress.completed_jobs(), 8);
        assert!((progress.fraction() - 0.4).abs() < 1e-6);

        progress.pending = 0;
        assert_eq!(progress.completed_jobs(), 20);
        assert!((progress.fraction() - 1.0).abs() < 1e-6);
    }
}
