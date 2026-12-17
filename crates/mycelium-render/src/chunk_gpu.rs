//! Background CPU preparation and budgeted main-thread GPU admission for multi-submesh chunk
//! visual meshes (`REN-4`, `REN-5`, `PG-1`).

use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use glam::{Mat4, Vec3};
use mycelium_api::ChunkVisualMesh;
use mycelium_schema::{AssetId, ChunkCoord, LineageId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_3d::{
    InstanceId, InstanceState, MaterialId, Mobility, ModelId, ModelMesh, PreparedModel,
    PreparedModelOptions, RayData, Scene, asset::Vertex,
};

use crate::asset_source::AssetSource;
use crate::materials::PbrMaterialRegistry;

/// Maximum triangles admitted per frame before halting bulk static chunk streaming (`REN-5`).
pub const MAX_CHUNK_TRIANGLES_PER_FRAME: usize = 1 << 21;

/// SGL3D per-`ModelMesh` section limit (`65,536` sections × `128` triangles per section).
const MAX_TRIANGLES_PER_MODEL_MESH: usize = 65_536 * 128;

#[cfg(not(target_arch = "wasm32"))]
const CHUNK_PREP_WORKERS: usize = 2;

/// Pure-CPU prepared chunk payload ready for main-thread admission into `sgl_3d::Scene` (`REN-4`).
pub struct PreparedChunkUpload {
    pub chunk: ChunkCoord,
    pub generation: u64,
    pub visual_revision: u64,
    pub lineage: LineageId,
    pub byte_size: usize,
    pub triangle_count: usize,
    pub mesh_count: usize,
    pub material_ids: Vec<MaterialId>,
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
    visual_revision: u64,
    lineage: LineageId,
}

struct ChunkVisualSource {
    generation: u64,
    visual_revision: u64,
    meshes: Arc<Vec<ChunkVisualMesh>>,
    material_keys: FxHashSet<AssetId>,
    ray_data: RayData,
}

struct ChunkPrepWorkItem {
    chunk: ChunkCoord,
    generation: u64,
    visual_revision: u64,
    material_ids: Vec<MaterialId>,
    submeshes: Vec<(ChunkVisualMesh, MaterialId)>,
    options: PreparedModelOptions,
}

struct ChunkPrepResult {
    chunk: ChunkCoord,
    generation: u64,
    visual_revision: u64,
    material_ids: Vec<MaterialId>,
    outcome: Result<PreparedChunkUpload, String>,
}

#[cfg(not(target_arch = "wasm32"))]
struct WorkerQueueState {
    jobs: VecDeque<ChunkPrepWorkItem>,
    stop: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct ChunkPrepWorkerPool {
    queue: Arc<(Mutex<WorkerQueueState>, Condvar)>,
    rx: mpsc::Receiver<ChunkPrepResult>,
    threads: Vec<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl ChunkPrepWorkerPool {
    fn new(num_threads: usize) -> Self {
        let queue = Arc::new((
            Mutex::new(WorkerQueueState {
                jobs: VecDeque::new(),
                stop: false,
            }),
            Condvar::new(),
        ));
        let (tx, rx) = mpsc::channel();
        let mut threads = Vec::with_capacity(num_threads);
        for idx in 0..num_threads {
            let q = Arc::clone(&queue);
            let tx_c = tx.clone();
            let handle = std::thread::Builder::new()
                .name(format!("mycelium-chunk-prep-{idx}"))
                .spawn(move || {
                    loop {
                        let item = {
                            let (lock, cv) = &*q;
                            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                if state.stop {
                                    return;
                                }
                                if let Some(job) = state.jobs.pop_front() {
                                    break job;
                                }
                                state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        let result = execute_prep_work_item(item);
                        let _ = tx_c.send(result);
                    }
                })
                .expect("spawn chunk prep worker");
            threads.push(handle);
        }
        Self { queue, rx, threads }
    }

    fn submit(&self, item: ChunkPrepWorkItem) {
        let (lock, cv) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.jobs.push_back(item);
        cv.notify_one();
    }

    fn try_recv(&self) -> Option<ChunkPrepResult> {
        self.rx.try_recv().ok()
    }

    fn recv_blocking(&self) -> Option<ChunkPrepResult> {
        self.rx.recv().ok()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ChunkPrepWorkerPool {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.queue;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.stop = true;
            state.jobs.clear();
            cv.notify_all();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

fn execute_prep_work_item(item: ChunkPrepWorkItem) -> ChunkPrepResult {
    let chunk = item.chunk;
    let generation = item.generation;
    let visual_revision = item.visual_revision;
    let material_ids = item.material_ids;
    let submeshes = item.submeshes;
    let options = item.options;
    let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        prepare_chunk_visual_meshes(chunk, generation, &submeshes, options)
    })) {
        Ok(Ok(mut upload)) => {
            upload.visual_revision = visual_revision;
            Ok(upload)
        }
        Ok(Err(err)) => Err(err),
        Err(_) => Err(format!("chunk {chunk:?} background prepare panicked")),
    };
    ChunkPrepResult {
        chunk,
        generation,
        visual_revision,
        material_ids,
        outcome,
    }
}

/// Convert a [`ChunkVisualMesh`] into SGL3D [`Vertex`] data on any CPU thread, orthonormalizing
/// tangent frames against each vertex normal to match `sgl_3d::asset::tangent_off_normal`.
#[must_use]
pub fn build_chunk_sgl_vertices(mesh: &ChunkVisualMesh) -> Vec<Vertex> {
    let mut out = Vec::with_capacity(mesh.positions.len());
    let base = mesh.base_color;
    for (i, &pos) in mesh.positions.iter().enumerate() {
        let raw_normal = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
        let normal_vec = Vec3::from_array(raw_normal)
            .try_normalize()
            .filter(|n| n.is_finite())
            .unwrap_or(Vec3::Y);
        let normal = normal_vec.to_array();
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
        let tangent = orthonormalize_tangent(normal_vec, mesh.tangents.get(i).copied());
        out.push(Vertex {
            position: pos,
            normal,
            uv,
            uv1: [0.0; 2],
            color,
            tangent,
        });
    }
    out
}

#[inline]
fn orthonormalize_tangent(normal: Vec3, raw: Option<[f32; 4]>) -> [f32; 4] {
    let Some(t) = raw else {
        return [0.0; 4];
    };
    if !t.iter().all(|v| v.is_finite()) || t[3].abs() < 0.5 {
        return [0.0; 4];
    }
    let Some(t_norm) = Vec3::new(t[0], t[1], t[2]).try_normalize() else {
        return [0.0; 4];
    };
    let proj = t_norm - normal * normal.dot(t_norm);
    if proj.length_squared() > f32::EPSILON {
        let u = proj.normalize();
        [u.x, u.y, u.z, if t[3] >= 0.0 { 1.0 } else { -1.0 }]
    } else {
        [0.0; 4]
    }
}

/// Pack multiple [`ChunkVisualMesh`] submeshes into a single `Send` [`PreparedChunkUpload`],
/// batching submeshes that share an identical [`MaterialId`] into one [`ModelMesh`] while
/// respecting SGL3D's per-mesh section limit (`REN-4`, `PG-1`).
pub fn prepare_chunk_visual_meshes(
    chunk: ChunkCoord,
    generation: u64,
    meshes: &[(ChunkVisualMesh, MaterialId)],
    options: PreparedModelOptions,
) -> Result<PreparedChunkUpload, String> {
    let lineage = meshes
        .iter()
        .find(|(m, _)| !m.positions.is_empty() && !m.indices.is_empty())
        .or_else(|| meshes.first())
        .map_or(LineageId::DYNAMIC, |(m, _)| m.lineage);

    let mut groups: Vec<(MaterialId, Vec<Vertex>, Vec<u32>)> = Vec::new();
    let mut active_group_for_mat: FxHashMap<MaterialId, usize> = FxHashMap::default();
    let mut total_bytes = 0usize;
    let mut total_triangles = 0usize;

    for (mesh, material) in meshes {
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            continue;
        }
        if !mesh.indices.len().is_multiple_of(3) {
            return Err(format!(
                "chunk {chunk:?} index count {} is not a multiple of 3",
                mesh.indices.len()
            ));
        }
        let sub_vertices = build_chunk_sgl_vertices(mesh);
        let vert_count = sub_vertices.len();
        if let Some(&bad_idx) = mesh
            .indices
            .iter()
            .find(|&&idx| (idx as usize) >= vert_count)
        {
            return Err(format!(
                "chunk {chunk:?} index {bad_idx} out of bounds for {vert_count} vertices"
            ));
        }
        let sub_tris = mesh.indices.len() / 3;
        total_bytes = total_bytes.saturating_add(mesh.estimated_byte_size());
        total_triangles = total_triangles.saturating_add(sub_tris);

        let can_append = active_group_for_mat.get(material).copied().and_then(|idx| {
            let (_, verts, indices) = &groups[idx];
            let current_tris = indices.len() / 3;
            if current_tris.saturating_add(sub_tris) <= MAX_TRIANGLES_PER_MODEL_MESH
                && verts.len().saturating_add(sub_vertices.len()) <= u32::MAX as usize
            {
                Some(idx)
            } else {
                None
            }
        });

        if let Some(group_idx) = can_append {
            let (_, group_verts, group_indices) = &mut groups[group_idx];
            let base = group_verts.len() as u32;
            group_verts.extend(sub_vertices);
            group_indices.reserve(mesh.indices.len());
            group_indices.extend(mesh.indices.iter().map(|&idx| base + idx));
        } else {
            let new_idx = groups.len();
            groups.push((*material, sub_vertices, mesh.indices.clone()));
            active_group_for_mat.insert(*material, new_idx);
        }
    }

    if groups.is_empty() {
        return Ok(PreparedChunkUpload {
            chunk,
            generation,
            visual_revision: 0,
            lineage,
            byte_size: 0,
            triangle_count: 0,
            mesh_count: 0,
            material_ids: Vec::new(),
            prepared_model: None,
        });
    }

    let mut material_ids: Vec<MaterialId> = active_group_for_mat.keys().copied().collect();
    material_ids.sort_by_key(|m| format!("{m:?}"));

    let model_meshes: Vec<ModelMesh> = groups
        .into_iter()
        .map(|(material, vertices, indices)| ModelMesh {
            vertices,
            indices,
            material,
            deformation: Default::default(),
        })
        .collect();
    let mesh_count = model_meshes.len();

    let prepared = PreparedModel::with_options(model_meshes, options)
        .map_err(|err| format!("failed to prepare chunk {chunk:?}: {err}"))?;

    Ok(PreparedChunkUpload {
        chunk,
        generation,
        visual_revision: 0,
        lineage,
        byte_size: total_bytes,
        triangle_count: total_triangles,
        mesh_count,
        material_ids,
        prepared_model: Some(prepared),
    })
}

/// Pack a single [`ChunkVisualMesh`] into a `Send` [`PreparedChunkUpload`] using
/// [`PreparedModel::with_options`] on any worker thread with zero `wgpu` locks (`REN-4`).
pub fn prepare_chunk_visual_mesh(
    mesh: &ChunkVisualMesh,
    material: MaterialId,
) -> Result<PreparedChunkUpload, String> {
    prepare_chunk_visual_meshes(
        mesh.chunk,
        mesh.generation,
        &[(mesh.clone(), material)],
        PreparedModelOptions::default(),
    )
}

/// Manages background `PreparedModel` packing, pending worker-prepared chunks, resident static
/// `sgl_3d` chunk instances, and material hot-reload rebuilds (`REN-4`, `REN-5`, `PG-1`).
pub struct ChunkSceneTable {
    default_material: MaterialId,
    pending: Vec<PreparedChunkUpload>,
    resident: FxHashMap<ChunkCoord, ResidentChunk>,
    instance_lookup: FxHashMap<InstanceId, (ChunkCoord, LineageId)>,
    chunk_sources: FxHashMap<ChunkCoord, ChunkVisualSource>,
    /// Reference counts for `MaterialId`s referenced by in-flight worker jobs or pending uploads
    /// not yet admitted to `sgl_3d::Scene` (prevents premature `Scene::remove_material`).
    pending_or_in_flight_materials: FxHashMap<MaterialId, usize>,
    next_visual_revision: u64,
    #[cfg(not(target_arch = "wasm32"))]
    workers: Option<ChunkPrepWorkerPool>,
    #[cfg(not(target_arch = "wasm32"))]
    in_flight_jobs: usize,
    #[cfg(target_arch = "wasm32")]
    pending_wasm_jobs: VecDeque<ChunkPrepWorkItem>,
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
            chunk_sources: FxHashMap::default(),
            pending_or_in_flight_materials: FxHashMap::default(),
            next_visual_revision: 1,
            #[cfg(not(target_arch = "wasm32"))]
            workers: None,
            #[cfg(not(target_arch = "wasm32"))]
            in_flight_jobs: 0,
            #[cfg(target_arch = "wasm32")]
            pending_wasm_jobs: VecDeque::new(),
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
    pub fn in_flight_count(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.in_flight_jobs
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.pending_wasm_jobs.len()
        }
    }

    /// Total chunk uploads currently preparing in workers or awaiting main-thread GPU admission.
    #[must_use]
    pub fn pending_upload_count(&self) -> usize {
        self.pending.len().saturating_add(self.in_flight_count())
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
    pub fn resident_model(&self, chunk: ChunkCoord) -> Option<ModelId> {
        self.resident.get(&chunk).map(|r| r.model)
    }

    #[must_use]
    pub fn lookup_instance(&self, instance: InstanceId) -> Option<(ChunkCoord, LineageId)> {
        self.instance_lookup.get(&instance).copied()
    }

    /// Returns `true` while `material_id` is still referenced by an in-flight worker job or a
    /// pending (unadmitted) chunk upload, preventing premature `Scene::remove_material`.
    #[must_use]
    pub fn is_material_pending_or_in_flight(&self, material_id: MaterialId) -> bool {
        self.pending_or_in_flight_materials
            .contains_key(&material_id)
    }

    /// Retain chunk submesh sources for material hot-reload and dispatch multi-submesh
    /// `PreparedModel` packing onto background workers (or `wasm32` slice queue) (`REN-4`).
    pub fn submit_chunk_meshes(
        &mut self,
        chunk: ChunkCoord,
        generation: u64,
        submeshes: Vec<(ChunkVisualMesh, MaterialId)>,
        ray_data: RayData,
    ) {
        self.prune_pending_for_chunk(chunk);
        let mut raw_meshes = Vec::with_capacity(submeshes.len());
        let mut material_keys = FxHashSet::default();
        let mut material_id_set = FxHashSet::default();
        for (m, mat_id) in &submeshes {
            if !m.material_key.is_none() {
                material_keys.insert(m.material_key);
            }
            material_id_set.insert(*mat_id);
            raw_meshes.push(m.clone());
        }
        let material_ids: Vec<MaterialId> = material_id_set.into_iter().collect();
        let visual_revision = self.next_visual_revision;
        self.next_visual_revision = self.next_visual_revision.saturating_add(1);
        self.chunk_sources.insert(
            chunk,
            ChunkVisualSource {
                generation,
                visual_revision,
                meshes: Arc::new(raw_meshes),
                material_keys,
                ray_data,
            },
        );
        self.dispatch_work_item(ChunkPrepWorkItem {
            chunk,
            generation,
            visual_revision,
            material_ids,
            submeshes,
            options: PreparedModelOptions { ray_data },
        });
    }

    /// Re-resolve materials and dispatch `Scene::set_model` rebuilds for every tracked chunk
    /// referencing any key in `invalidated_keys` (`PG-1`, `REN-4`).
    pub fn rebuild_chunks_for_materials(
        &mut self,
        invalidated_keys: &FxHashSet<AssetId>,
        materials: &mut PbrMaterialRegistry,
        assets: &mut AssetSource,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<usize, String> {
        if invalidated_keys.is_empty() || self.chunk_sources.is_empty() {
            return Ok(0);
        }
        let mut affected: Vec<ChunkCoord> = self
            .chunk_sources
            .iter()
            .filter_map(|(&chunk, src)| {
                src.material_keys
                    .iter()
                    .any(|k| invalidated_keys.contains(k))
                    .then_some(chunk)
            })
            .collect();
        if affected.is_empty() {
            return Ok(0);
        }
        affected.sort();

        let default_mat = self.default_material;
        let mut rebuilt = 0usize;
        for chunk in affected {
            let Some((generation, meshes, ray_data)) = self
                .chunk_sources
                .get(&chunk)
                .map(|s| (s.generation, Arc::clone(&s.meshes), s.ray_data))
            else {
                continue;
            };
            self.prune_pending_for_chunk(chunk);
            let mut submeshes = Vec::with_capacity(meshes.len());
            let mut material_id_set = FxHashSet::default();
            for mesh in meshes.iter() {
                let mat_id = materials.resolve_for_chunk_mesh(
                    assets,
                    scene,
                    device,
                    queue,
                    mesh,
                    default_mat,
                )?;
                material_id_set.insert(mat_id);
                submeshes.push((mesh.clone(), mat_id));
            }
            let material_ids: Vec<MaterialId> = material_id_set.into_iter().collect();
            let visual_revision = self.next_visual_revision;
            self.next_visual_revision = self.next_visual_revision.saturating_add(1);
            if let Some(src) = self.chunk_sources.get_mut(&chunk) {
                src.visual_revision = visual_revision;
            }
            self.dispatch_work_item(ChunkPrepWorkItem {
                chunk,
                generation,
                visual_revision,
                material_ids,
                submeshes,
                options: PreparedModelOptions { ray_data },
            });
            rebuilt += 1;
        }
        Ok(rebuilt)
    }

    /// Block until all in-flight background chunk preparation jobs have completed and entered
    /// the pending upload queue (deterministic test / offline render helper).
    pub fn flush_workers_blocking(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            while self.in_flight_jobs > 0 {
                let next = self.workers.as_ref().and_then(|pool| pool.recv_blocking());
                let Some(result) = next else {
                    self.in_flight_jobs = 0;
                    break;
                };
                self.in_flight_jobs = self.in_flight_jobs.saturating_sub(1);
                self.finish_prep_result(result);
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            while let Some(item) = self.pending_wasm_jobs.pop_front() {
                let result = execute_prep_work_item(item);
                self.finish_prep_result(result);
            }
        }
    }

    /// Queue a worker-prepared chunk upload, superseding any older pending upload for the same chunk.
    pub fn queue(&mut self, upload: PreparedChunkUpload) {
        if !self.is_tracked_revision_current(
            upload.chunk,
            upload.generation,
            upload.visual_revision,
        ) {
            return;
        }
        if let Some(idx) = self.pending.iter().position(|p| p.chunk == upload.chunk) {
            let existing = &self.pending[idx];
            if (upload.generation, upload.visual_revision)
                >= (existing.generation, existing.visual_revision)
            {
                let old = std::mem::replace(&mut self.pending[idx], upload);
                self.release_material_refs(&old.material_ids);
                let new_mats = self.pending[idx].material_ids.clone();
                self.retain_material_refs(&new_mats);
            }
            return;
        }
        self.retain_material_refs(&upload.material_ids);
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
        self.drain_completed_workers(budget.max_chunks_per_frame);

        let mut stats = ChunkFlushStats::default();
        if self.pending.is_empty() {
            return Ok(stats);
        }

        // Sort descending by squared chunk distance so `pop()` yields nearest-to-camera first.
        let cam = camera_chunk.to_ivec3();
        self.pending.sort_by(|a, b| {
            let da = (a.chunk.to_ivec3() - cam).as_i64vec3().length_squared();
            let db = (b.chunk.to_ivec3() - cam).as_i64vec3().length_squared();
            db.cmp(&da)
                .then_with(|| b.generation.cmp(&a.generation))
                .then_with(|| b.visual_revision.cmp(&a.visual_revision))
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
            self.release_material_refs(&upload.material_ids);
            if !self.is_tracked_revision_current(
                upload.chunk,
                upload.generation,
                upload.visual_revision,
            ) {
                continue;
            }
            if let Some(&res) = self.resident.get(&upload.chunk)
                && (upload.generation, upload.visual_revision)
                    < (res.generation, res.visual_revision)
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
                        res.visual_revision = upload.visual_revision;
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
                                visual_revision: upload.visual_revision,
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

    /// Remove a resident chunk's instance and model from `scene`, pruning any pending uploads.
    pub fn evict_chunk(&mut self, scene: &mut Scene, chunk: ChunkCoord) -> Result<bool, String> {
        self.chunk_sources.remove(&chunk);
        self.prune_pending_for_chunk(chunk);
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
        let mut idx = 0;
        while idx < self.pending.len() {
            if !in_window(self.pending[idx].chunk) {
                let removed = self.pending.swap_remove(idx);
                self.release_material_refs(&removed.material_ids);
            } else {
                idx += 1;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let mut kept = VecDeque::with_capacity(self.pending_wasm_jobs.len());
            while let Some(job) = self.pending_wasm_jobs.pop_front() {
                if in_window(job.chunk) {
                    kept.push_back(job);
                } else {
                    self.release_material_refs(&job.material_ids);
                }
            }
            self.pending_wasm_jobs = kept;
        }
        self.chunk_sources.retain(|&c, _| in_window(c));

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

    fn is_tracked_revision_current(
        &self,
        chunk: ChunkCoord,
        generation: u64,
        visual_revision: u64,
    ) -> bool {
        if visual_revision == 0 {
            return true;
        }
        self.chunk_sources.get(&chunk).is_some_and(|src| {
            (src.generation, src.visual_revision) == (generation, visual_revision)
        })
    }

    fn retain_material_refs(&mut self, ids: &[MaterialId]) {
        for &id in ids {
            *self.pending_or_in_flight_materials.entry(id).or_insert(0) += 1;
        }
    }

    fn release_material_refs(&mut self, ids: &[MaterialId]) {
        for &id in ids {
            if let Some(count) = self.pending_or_in_flight_materials.get_mut(&id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.pending_or_in_flight_materials.remove(&id);
                }
            }
        }
    }

    fn prune_pending_for_chunk(&mut self, chunk: ChunkCoord) {
        let mut idx = 0;
        while idx < self.pending.len() {
            if self.pending[idx].chunk == chunk {
                let removed = self.pending.swap_remove(idx);
                self.release_material_refs(&removed.material_ids);
            } else {
                idx += 1;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let mut kept = VecDeque::with_capacity(self.pending_wasm_jobs.len());
            while let Some(job) = self.pending_wasm_jobs.pop_front() {
                if job.chunk == chunk {
                    self.release_material_refs(&job.material_ids);
                } else {
                    kept.push_back(job);
                }
            }
            self.pending_wasm_jobs = kept;
        }
    }

    fn finish_prep_result(&mut self, result: ChunkPrepResult) {
        self.release_material_refs(&result.material_ids);
        if !self.is_tracked_revision_current(
            result.chunk,
            result.generation,
            result.visual_revision,
        ) {
            return;
        }
        match result.outcome {
            Ok(upload) => self.queue(upload),
            Err(err) => {
                log::warn!("chunk {:?} background prepare failed: {err}", result.chunk);
            }
        }
    }

    fn dispatch_work_item(&mut self, item: ChunkPrepWorkItem) {
        self.retain_material_refs(&item.material_ids);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let pool = self
                .workers
                .get_or_insert_with(|| ChunkPrepWorkerPool::new(CHUNK_PREP_WORKERS));
            pool.submit(item);
            self.in_flight_jobs = self.in_flight_jobs.saturating_add(1);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.pending_wasm_jobs.push_back(item);
        }
    }

    fn drain_completed_workers(&mut self, max_wasm_slice: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = max_wasm_slice;
            if self.in_flight_jobs == 0 {
                return;
            }
            if self.workers.is_none() {
                self.in_flight_jobs = 0;
                return;
            }
            while let Some(result) = self
                .workers
                .as_ref()
                .and_then(ChunkPrepWorkerPool::try_recv)
            {
                self.in_flight_jobs = self.in_flight_jobs.saturating_sub(1);
                self.finish_prep_result(result);
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let budget = max_wasm_slice.max(1);
            for _ in 0..budget {
                let Some(item) = self.pending_wasm_jobs.pop_front() else {
                    break;
                };
                let result = execute_prep_work_item(item);
                self.finish_prep_result(result);
            }
        }
    }
}

impl crate::SceneExtractor {
    pub(crate) fn upload_procedural_model(
        &mut self,
        scene: &mut sgl_3d::Scene,
        gpu: &crate::RenderDevice,
        assets: &mut crate::AssetSource,
        materials: &mut crate::PbrMaterialRegistry,
        asset: mycelium_schema::AssetId,
        meshes: &[(String, mycelium_api::ChunkVisualMesh)],
    ) -> Result<(), String> {
        let default_material = self.primitives().default_material;
        let device = &gpu.device;
        let queue = &gpu.queue;
        let mut submeshes = Vec::with_capacity(meshes.len());
        for (material_path, mesh) in meshes {
            let mut mesh = mesh.clone();
            mesh.material_key = assets.register_path(material_path);
            let material = materials.resolve_for_chunk_mesh(
                assets,
                scene,
                device,
                queue,
                &mesh,
                default_material,
            )?;
            submeshes.push((mesh, material));
        }
        let model = prepare_chunk_visual_meshes(
            ChunkCoord::ZERO,
            0,
            &submeshes,
            PreparedModelOptions {
                ray_data: scene.ray_data(),
            },
        )?
        .prepared_model
        .ok_or_else(|| "no renderable submeshes".to_string())?;
        let wants_ray_displacement = submeshes.iter().any(|(mesh, _)| mesh.ray_displacement);
        let model = if wants_ray_displacement {
            if scene.ray_data() == sgl_3d::RayData::Disabled {
                return Err(
                    "ray_displacement requires a scene with ray data enabled".to_string(),
                );
            }
            let [(mesh, material)] = submeshes.as_slice() else {
                return Err(
                    "ray_displacement requires a single-mesh procedural model".to_string(),
                );
            };
            let mat = scene.material(*material).map_err(|e| e.to_string())?;
            if !mesh.ray_displacement || !crate::extract_water::is_opaque_or_masked(&mat) {
                return Err(
                    "ray_displacement requires an opaque or masked material".to_string(),
                );
            }
            model.with_ray_displacement().map_err(|e| e.to_string())?
        } else {
            model
        };
        if let Some(id) = self.registered_asset_model(asset) {
            scene
                .set_model(device, queue, id, model)
                .map_err(|err| err.to_string())?;
        } else {
            let id = scene
                .add_model(device, queue, model)
                .map_err(|err| err.to_string())?;
            self.register_asset_model(asset, id);
        }
        Ok(())
    }
}
