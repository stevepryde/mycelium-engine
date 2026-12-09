//! Background CPU preparation and budgeted main-thread GPU admission for chunk visual meshes (`REN-4`, `REN-5`).

use glam::{Mat4, Vec3};
use mycelium_api::ChunkVisualMesh;
use mycelium_schema::{ChunkCoord, LineageId};
use rustc_hash::FxHashMap;
use sgl_3d::{
    InstanceId, InstanceState, MaterialId, Mobility, ModelId, ModelMesh, PreparedModel, Scene,
    asset::Vertex,
};

/// Maximum triangles admitted per frame before halting bulk static chunk streaming (`REN-5`).
pub const MAX_CHUNK_TRIANGLES_PER_FRAME: usize = 1 << 21;

/// Pure-CPU prepared chunk payload ready for main-thread admission into `sgl_3d::Scene` (`REN-4`).
pub struct PreparedChunkUpload {
    pub chunk: ChunkCoord,
    pub generation: u64,
    pub lineage: LineageId,
    pub byte_size: usize,
    pub triangle_count: usize,
    pub prepared_model: Option<PreparedModel>,
}

/// Per-frame admission limits for chunk GPU uploads (`REN-4`, `REN-5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkUploadBudget {
    pub max_chunks_per_frame: usize,
    pub max_bytes_per_frame: usize,
    pub max_static_edits_per_frame: usize,
}

impl Default for ChunkUploadBudget {
    fn default() -> Self {
        Self {
            max_chunks_per_frame: 16,
            max_bytes_per_frame: 8 * 1024 * 1024,
            max_static_edits_per_frame: 1023,
        }
    }
}

/// Summary of chunk admissions and evictions performed in one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChunkFlushStats {
    pub admitted_chunks: usize,
    pub replaced_chunks: usize,
    pub cleared_chunks: usize,
    pub admitted_bytes: usize,
    pub admitted_triangles: usize,
    pub remaining_pending: usize,
}

#[derive(Clone, Copy, Debug)]
struct ResidentChunk {
    model: ModelId,
    instance: InstanceId,
    generation: u64,
    lineage: LineageId,
}

/// Convert a [`ChunkVisualMesh`] into SGL3D [`Vertex`] data on any CPU thread.
#[must_use]
pub fn build_chunk_sgl_vertices(mesh: &ChunkVisualMesh) -> Vec<Vertex> {
    let mut out = Vec::with_capacity(mesh.positions.len());
    let base = mesh.base_color;
    for (i, &pos) in mesh.positions.iter().enumerate() {
        let raw_normal = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
        let normal = Vec3::from_array(raw_normal)
            .try_normalize()
            .filter(|n| n.is_finite())
            .unwrap_or(Vec3::Y)
            .to_array();
        let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
        let color = if let Some(&c) = mesh.colors.get(i) {
            [
                ((f32::from(c[0]) / 255.0) * base[0]).clamp(0.0, 1.0),
                ((f32::from(c[1]) / 255.0) * base[1]).clamp(0.0, 1.0),
                ((f32::from(c[2]) / 255.0) * base[2]).clamp(0.0, 1.0),
                ((f32::from(c[3]) / 255.0) * base[3]).clamp(0.0, 1.0),
            ]
        } else {
            base.map(|v| v.clamp(0.0, 1.0))
        };
        out.push(Vertex {
            position: pos,
            normal,
            uv,
            uv1: [0.0; 2],
            color,
            lightmap_uv: [0.0; 2],
            lightmap_bounds: [0.0, 0.0, 1.0, 1.0],
            tangent: [0.0; 4],
        });
    }
    out
}

/// Pack a [`ChunkVisualMesh`] into a `Send` [`PreparedChunkUpload`] using [`PreparedModel::new`]
/// on any worker thread with zero `wgpu` locks (`REN-4`).
pub fn prepare_chunk_visual_mesh(
    mesh: &ChunkVisualMesh,
    material: MaterialId,
) -> Result<PreparedChunkUpload, String> {
    if mesh.positions.is_empty() || mesh.indices.is_empty() {
        return Ok(PreparedChunkUpload {
            chunk: mesh.chunk,
            generation: mesh.generation,
            lineage: mesh.lineage,
            byte_size: 0,
            triangle_count: 0,
            prepared_model: None,
        });
    }
    if !mesh.indices.len().is_multiple_of(3) {
        return Err(format!(
            "chunk {:?} index count {} is not a multiple of 3",
            mesh.chunk,
            mesh.indices.len()
        ));
    }

    let vertices = build_chunk_sgl_vertices(mesh);
    let triangle_count = mesh.indices.len() / 3;
    let byte_size = mesh.estimated_byte_size();
    let prepared = PreparedModel::new(vec![ModelMesh {
        vertices,
        indices: mesh.indices.clone(),
        material,
        deformation: Default::default(),
    }])
    .map_err(|err| format!("failed to prepare chunk {:?}: {err}", mesh.chunk))?;

    Ok(PreparedChunkUpload {
        chunk: mesh.chunk,
        generation: mesh.generation,
        lineage: mesh.lineage,
        byte_size,
        triangle_count,
        prepared_model: Some(prepared),
    })
}

/// Manages pending worker-prepared chunks and resident static `sgl_3d` chunk instances (`REN-4`, `REN-5`).
pub struct ChunkSceneTable {
    default_material: MaterialId,
    pending: Vec<PreparedChunkUpload>,
    resident: FxHashMap<ChunkCoord, ResidentChunk>,
    instance_lookup: FxHashMap<InstanceId, (ChunkCoord, LineageId)>,
}

impl ChunkSceneTable {
    /// Create a new table and register a default vertex-colored chunk PBR material in `scene`.
    pub fn new(
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, String> {
        let mats = scene
            .add_materials(
                device,
                queue,
                &[sgl_3d::asset::Material {
                    name: "mycelium-chunk-terrain".into(),
                    base: [1.0, 1.0, 1.0, 1.0],
                    roughness: 0.85,
                    metallic: 0.0,
                    ..Default::default()
                }],
                &[],
            )
            .map_err(|err| format!("failed to register chunk material: {err}"))?;
        Ok(Self::with_material(mats[0]))
    }

    /// Create a table using an existing `MaterialId`.
    #[must_use]
    pub fn with_material(default_material: MaterialId) -> Self {
        Self {
            default_material,
            pending: Vec::new(),
            resident: FxHashMap::default(),
            instance_lookup: FxHashMap::default(),
        }
    }

    #[must_use]
    pub const fn default_material(&self) -> MaterialId {
        self.default_material
    }

    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    #[must_use]
    pub fn resident_count(&self) -> usize {
        self.resident.len()
    }

    #[must_use]
    pub fn has_chunk(&self, chunk: ChunkCoord) -> bool {
        self.resident.contains_key(&chunk)
    }

    #[must_use]
    pub fn chunk_generation(&self, chunk: ChunkCoord) -> Option<u64> {
        self.resident.get(&chunk).map(|r| r.generation)
    }

    #[must_use]
    pub fn lookup_instance(&self, instance: InstanceId) -> Option<(ChunkCoord, LineageId)> {
        self.instance_lookup.get(&instance).copied()
    }

    /// Queue a worker-prepared chunk upload, superseding any older pending upload for the same chunk.
    pub fn queue(&mut self, upload: PreparedChunkUpload) {
        if let Some(existing) = self.pending.iter_mut().find(|p| p.chunk == upload.chunk) {
            if upload.generation >= existing.generation {
                *existing = upload;
            }
            return;
        }
        self.pending.push(upload);
    }

    /// Admit up to `budget` chunks nearest `camera_chunk` into `scene` (`REN-4`, `REN-5`).
    #[allow(clippy::too_many_arguments)]
    pub fn flush(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        camera_chunk: ChunkCoord,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        budget: ChunkUploadBudget,
    ) -> Result<ChunkFlushStats, String> {
        let mut stats = ChunkFlushStats::default();
        if self.pending.is_empty() {
            return Ok(stats);
        }

        // Sort descending by squared chunk distance so `pop()` yields nearest-to-camera first.
        let cam = camera_chunk.to_ivec3();
        self.pending.sort_by(|a, b| {
            let da = (a.chunk.to_ivec3() - cam).as_i64vec3().length_squared();
            let db = (b.chunk.to_ivec3() - cam).as_i64vec3().length_squared();
            db.cmp(&da).then_with(|| b.generation.cmp(&a.generation))
        });

        let mut static_edits = 0usize;
        while let Some(next) = self.pending.last() {
            if stats.admitted_chunks >= budget.max_chunks_per_frame {
                break;
            }
            if static_edits >= budget.max_static_edits_per_frame {
                break;
            }
            if stats.admitted_chunks > 0
                && stats.admitted_bytes.saturating_add(next.byte_size) > budget.max_bytes_per_frame
            {
                break;
            }
            if stats.admitted_chunks > 0
                && stats.admitted_triangles.saturating_add(next.triangle_count)
                    > MAX_CHUNK_TRIANGLES_PER_FRAME
            {
                break;
            }

            let upload = self.pending.pop().expect("checked last");
            if let Some(&res) = self.resident.get(&upload.chunk)
                && upload.generation < res.generation
            {
                continue;
            }

            match upload.prepared_model {
                None => {
                    if self.evict_chunk(scene, upload.chunk)? {
                        stats.cleared_chunks += 1;
                        static_edits += 1;
                    }
                }
                Some(prepared) => {
                    if let Some(res) = self.resident.get_mut(&upload.chunk) {
                        scene
                            .set_model(device, queue, res.model, prepared)
                            .map_err(|err| {
                                format!("set_model failed for chunk {:?}: {err}", upload.chunk)
                            })?;
                        res.generation = upload.generation;
                        res.lineage = upload.lineage;
                        self.instance_lookup
                            .insert(res.instance, (upload.chunk, upload.lineage));
                        stats.replaced_chunks += 1;
                    } else {
                        let model = scene.add_model(device, queue, prepared).map_err(|err| {
                            format!("add_model failed for chunk {:?}: {err}", upload.chunk)
                        })?;
                        let offset = (upload.chunk.to_ivec3() - render_origin_chunk.to_ivec3())
                            .as_vec3()
                            * chunk_size;
                        let state = InstanceState {
                            pose: Mat4::from_translation(offset),
                            ..InstanceState::new(model)
                        };
                        let instance =
                            match scene.add_instance(device, queue, state, Mobility::Static) {
                                Ok(id) => id,
                                Err(err) => {
                                    let _ = scene.remove_model(model);
                                    return Err(format!(
                                        "add_instance failed for chunk {:?}: {err}",
                                        upload.chunk
                                    ));
                                }
                            };
                        self.resident.insert(
                            upload.chunk,
                            ResidentChunk {
                                model,
                                instance,
                                generation: upload.generation,
                                lineage: upload.lineage,
                            },
                        );
                        self.instance_lookup
                            .insert(instance, (upload.chunk, upload.lineage));
                    }
                    stats.admitted_chunks += 1;
                    stats.admitted_bytes += upload.byte_size;
                    stats.admitted_triangles += upload.triangle_count;
                    static_edits += 1;
                }
            }
        }

        stats.remaining_pending = self.pending.len();
        Ok(stats)
    }

    /// Remove a resident chunk's instance and model from `scene`.
    pub fn evict_chunk(&mut self, scene: &mut Scene, chunk: ChunkCoord) -> Result<bool, String> {
        let Some(res) = self.resident.remove(&chunk) else {
            return Ok(false);
        };
        self.instance_lookup.remove(&res.instance);
        scene
            .remove_instance(res.instance)
            .map_err(|err| format!("remove_instance failed for chunk {chunk:?}: {err}"))?;
        scene
            .remove_model(res.model)
            .map_err(|err| format!("remove_model failed for chunk {chunk:?}: {err}"))?;
        Ok(true)
    }

    /// Evict all resident and pending chunks outside the Chebyshev radius around `center`.
    pub fn evict_outside(
        &mut self,
        scene: &mut Scene,
        center: ChunkCoord,
        radius_xz: i32,
        radius_y: i32,
    ) -> Result<usize, String> {
        let in_window = |c: ChunkCoord| {
            (c.x - center.x).abs() <= radius_xz
                && (c.z - center.z).abs() <= radius_xz
                && (c.y - center.y).abs() <= radius_y
        };
        self.pending.retain(|p| in_window(p.chunk));

        let to_evict: Vec<ChunkCoord> = self
            .resident
            .keys()
            .copied()
            .filter(|&c| !in_window(c))
            .collect();
        let mut evicted = 0usize;
        for chunk in to_evict {
            if self.evict_chunk(scene, chunk)? {
                evicted += 1;
            }
        }
        Ok(evicted)
    }
}
