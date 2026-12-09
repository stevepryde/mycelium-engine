//! Validated WGSL shader hot-swapping (`REN-9`) and hitch-free pipeline compilation (`REN-8`).

use mycelium_schema::AssetId;
use rustc_hash::FxHashMap;
use sgl_3d::{
    CompileError, HdrEffectId, MaterialId, MaterialShader, Renderer, Scene, SceneError, ShaderId,
    ShaderSource, ViewFrame, shader::ShaderError,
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
            ShaderError::MissingFunction { .. } => Self {
                label,
                kind: "MissingFunction".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::Signature { .. } => Self {
                label,
                kind: "Signature".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::Forbidden { .. } => Self {
                label,
                kind: "Forbidden".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::Discard { .. } => Self {
                label,
                kind: "Discard".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::UnboundedLoop { .. } => Self {
                label,
                kind: "UnboundedLoop".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::LoopBudget { .. } => Self {
                label,
                kind: "LoopBudget".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::SceneDepthInVertex { .. } => Self {
                label,
                kind: "SceneDepthInVertex".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::NonUniformDerivative { .. } => Self {
                label,
                kind: "NonUniformDerivative".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::NameTaken { .. } => Self {
                label,
                kind: "NameTaken".into(),
                message,
                line: None,
                column: None,
            },
            ShaderError::ParamsTooLarge { .. } => Self {
                label,
                kind: "ParamsTooLarge".into(),
                message,
                line: None,
                column: None,
            },
        }
    }
}

/// Manages validated WGSL surface shaders and HDR full-screen effects (`REN-9`).
/// Failing edits leave the previously active shader intact and return [`ShaderCompileDiagnostic`].
#[derive(Default)]
pub struct ShaderRegistry {
    surface_shaders: FxHashMap<AssetId, ShaderId>,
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
        self.surface_shaders.get(&asset).copied()
    }

    #[must_use]
    pub fn hdr_effect_id(&self, asset: AssetId) -> Option<HdrEffectId> {
        self.hdr_effects.get(&asset).copied()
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
        let new_id = scene
            .add_shader(ShaderSource {
                wgsl: wgsl.to_owned(),
                label: label.clone(),
            })
            .map_err(|err| ShaderCompileDiagnostic::from_scene_error(label.clone(), err))?;

        let old_id = self.surface_shaders.insert(asset, new_id);
        if let Some(materials) = self.bound_materials.get(&asset) {
            for &mat_id in materials {
                if let Ok(mut values) = scene.material(mat_id) {
                    let displacement_bound = values.shader.map_or(0.0, |s| s.displacement_bound);
                    values.shader = Some(MaterialShader {
                        shader: new_id,
                        displacement_bound,
                    });
                    let _ = scene.set_material(queue, mat_id, values);
                }
            }
        }
        if let Some(old_id) = old_id {
            let _ = scene.remove_shader(old_id);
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

/// Result of pipeline precompilation (`REN-8`).
#[derive(Clone, Debug, Default)]
pub struct CompileStats {
    pub passes: usize,
    pub jobs_run: usize,
    pub ready: bool,
    pub errors: Vec<CompileError>,
}

/// Run `sgl_3d::Renderer::compile` planning passes and execute `CompileJob`s across worker
/// threads until all pipelines for `views` are compiled (`REN-8`).
#[cfg(not(target_arch = "wasm32"))]
pub fn compile_scene_pipelines(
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

    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 8));
    const MAX_PASSES: usize = 32;

    for _ in 0..MAX_PASSES {
        stats.passes += 1;
        let compilation = renderer.compile(device, queue, scene, views);
        stats.errors.extend(compilation.errors);

        if compilation.jobs.is_empty() {
            stats.ready = compilation.pending == 0;
            if stats.ready {
                break;
            }
            continue;
        }

        let job_count = compilation.jobs.len();
        stats.jobs_run += job_count;
        let mut jobs = compilation.jobs;
        let chunk_len = job_count.div_ceil(workers).max(1);
        std::thread::scope(|scope| {
            while !jobs.is_empty() {
                let take = chunk_len.min(jobs.len());
                let batch: Vec<_> = jobs.drain(..take).collect();
                scope.spawn(move || {
                    for job in batch {
                        job.run();
                    }
                });
            }
        });
    }

    stats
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
    let limit = max_jobs_per_slice.clamp(1, 32);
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
