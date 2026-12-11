//! `ChunkState`, persistent Layer-2 [`ChunkDeltaStore`], and background chunk job execution
//! (`WORLD-2`, `PG-3`).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

use mycelium_api::builtins::WorldTransform3d;
use mycelium_api::{Component, NavAgentProfile, ProcGenDescriptor};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::lineage::{LineageTable, OriginKind};
use crate::navmesh::{NavTile, bake_chunk_nav_tile};
use crate::physics::ChunkPhysicsData;
use crate::procgen::{EvaluatedChunk, evaluate_chunk};
use crate::region::RegionRegistry;

/// Deterministic chunk streaming lifecycle state (`WORLD-2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChunkState {
    Unloaded,
    Queued,
    Generating,
    MeshingAndNavBaking,
    Admitting,
    Resident,
    Evicting,
}

/// Serialized persistent Layer-2 entity snapshot retained across chunk eviction (`WORLD-2`, `PG-3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedEntityDelta {
    pub flags: EntityFlags,
    pub name: Option<String>,
    pub lineage_origin: OriginKind,
    pub parent_index: Option<usize>,
    pub components: Vec<(String, Vec<u8>)>,
}

/// Persistent delta store keeping dirty `EntityFlags::PERSISTENT` Layer-2 entities across chunk unload (`WORLD-2`).
#[derive(Clone, Debug, Default)]
pub struct ChunkDeltaStore {
    chunks: FxHashMap<ChunkCoord, Vec<PersistedEntityDelta>>,
}

impl ChunkDeltaStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn has_chunk(&self, chunk: ChunkCoord) -> bool {
        self.chunks.contains_key(&chunk)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Snapshot all `EntityFlags::PERSISTENT` entity subtrees rooted in `chunk` and despawn chunk entities.
    pub fn evict_chunk_entities(
        &mut self,
        chunk: ChunkCoord,
        world: &mut World,
        chunk_size: f32,
        lineage: &LineageTable,
        extra_chunk_entities: &[EntityId],
    ) {
        let mut roots: Vec<EntityId> = Vec::new();
        let wt3_id = world.components().id_by_slug("world_transform3d");
        if let Some(cid) = wt3_id {
            let sz = core::mem::size_of::<WorldTransform3d>();
            for arch in &world.archetypes().archetypes {
                let Some(col_idx) = arch.layout.column_index(cid) else {
                    continue;
                };
                let col = &arch.layout.columns[col_idx];
                for page in &arch.pages {
                    if page.len == 0 {
                        continue;
                    }
                    let bytes = &page.as_bytes()[col.offset..col.offset + col.size * page.len];
                    for (i, &ent) in page.entities[..page.len].iter().enumerate() {
                        if world
                            .entities()
                            .get(ent)
                            .is_some_and(|s| s.parent.is_some())
                        {
                            continue;
                        }
                        let mut wt =
                            WorldTransform3d::read_component_bytes(&bytes[i * sz..(i + 1) * sz]);
                        wt.normalize(chunk_size);
                        if wt.chunk == chunk {
                            roots.push(ent);
                        }
                    }
                }
            }
        }

        let mut persisted = Vec::new();
        let mut to_despawn: Vec<EntityId> = Vec::new();
        let mut seen: FxHashSet<EntityId> = FxHashSet::default();

        for root in roots {
            if !seen.insert(root) {
                continue;
            }
            let Some(slot) = world.entities().get(root).copied() else {
                continue;
            };
            if slot.flags.contains(EntityFlags::PERSISTENT) {
                collect_persistent_subtree(root, None, world, lineage, &mut persisted);
                to_despawn.push(root);
            } else if slot.flags.contains(EntityFlags::STATIC) {
                to_despawn.push(root);
            }
        }

        for &ent in extra_chunk_entities {
            if seen.insert(ent)
                && let Some(slot) = world.entities().get(ent).copied()
            {
                if slot.flags.contains(EntityFlags::PERSISTENT) {
                    collect_persistent_subtree(ent, None, world, lineage, &mut persisted);
                }
                to_despawn.push(ent);
            }
        }

        if persisted.is_empty() {
            self.chunks.remove(&chunk);
        } else {
            self.chunks.insert(chunk, persisted);
        }

        for ent in to_despawn {
            world.despawn_immediate(ent);
        }
    }

    /// Restore persisted entities for `chunk` when re-entering residency (`WORLD-2`).
    pub fn restore_chunk_entities(
        &mut self,
        chunk: ChunkCoord,
        world: &mut World,
        lineage: &mut LineageTable,
    ) -> Vec<EntityId> {
        let Some(entries) = self.chunks.remove(&chunk) else {
            return Vec::new();
        };
        let mut spawned = Vec::with_capacity(entries.len());
        for entry in entries {
            let parent = entry.parent_index.and_then(|pi| spawned.get(pi).copied());
            let lin_id = lineage.register(entry.lineage_origin.clone());
            let Ok(ent) = world.spawn_immediate(parent, entry.flags, entry.name.as_deref(), lin_id)
            else {
                spawned.push(EntityId::new(0, 1).unwrap());
                continue;
            };
            for (slug, bytes) in entry.components {
                if let Some(cid) = world.components().id_by_slug(&slug) {
                    let _ = world.insert_raw(ent, cid, &bytes);
                }
            }
            spawned.push(ent);
        }
        spawned
    }
}

fn collect_persistent_subtree(
    entity: EntityId,
    parent_index: Option<usize>,
    world: &World,
    lineage: &LineageTable,
    out: &mut Vec<PersistedEntityDelta>,
) {
    let Some(slot) = world.entities().get(entity).copied() else {
        return;
    };
    let name = if slot.name == SymbolId::EMPTY {
        None
    } else {
        world.arena().resolve_symbol(slot.name).map(str::to_string)
    };
    let origin = lineage
        .origin(slot.lineage)
        .cloned()
        .unwrap_or(OriginKind::Dynamic);
    let arch = &world.archetypes().archetypes[slot.archetype_id as usize];
    let page = &arch.pages[slot.page_idx as usize];
    let mut components = Vec::with_capacity(arch.layout.columns.len());
    for (col_idx, col) in arch.layout.columns.iter().enumerate() {
        let slug = world.components().schema(col.component).slug.to_string();
        let bytes = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
        components.push((slug, bytes.to_vec()));
    }
    let my_idx = out.len();
    out.push(PersistedEntityDelta {
        flags: slot.flags,
        name,
        lineage_origin: origin,
        parent_index,
        components,
    });
    for child in world.entities().children_of(entity) {
        collect_persistent_subtree(child, Some(my_idx), world, lineage, out);
    }
}

pub(crate) struct ChunkWorkItem {
    pub chunk: ChunkCoord,
    pub world_seed: u64,
    pub chunk_size: f32,
    pub generation: u64,
    pub stages: Arc<Vec<ProcGenDescriptor>>,
    pub regions: Arc<RegionRegistry>,
    pub profiles: Arc<Vec<NavAgentProfile>>,
}

pub(crate) struct CompletedChunkJob {
    pub chunk: ChunkCoord,
    pub generation: u64,
    pub eval: EvaluatedChunk,
    pub local_lineage: LineageTable,
    pub nav_tiles: Vec<NavTile>,
}

pub(crate) fn execute_chunk_job(item: ChunkWorkItem) -> CompletedChunkJob {
    let mut local_lineage = LineageTable::new();
    let eval = evaluate_chunk(
        item.world_seed,
        item.chunk,
        item.chunk_size,
        item.generation,
        &item.stages,
        &item.regions,
        &mut local_lineage,
    );

    let mut phys = ChunkPhysicsData::new(item.chunk, item.chunk_size);
    phys.terrain_field = eval.terrain_field.clone();
    phys.terrain_y_bounds = eval.terrain_y_bounds;
    phys.static_mesh = eval.nav_bake_mesh.clone();
    phys.nav_walkable_mesh = eval.nav_walkable_mesh.clone();
    phys.has_custom_nav_mesh = eval.has_custom_nav_mesh;
    phys.static_mesh_bounds = eval.static_mesh_bounds;
    if let Some((bmin, bmax)) = eval.static_mesh_bounds {
        phys.record_local_bounds(bmin, bmax);
    }
    phys.terrain_lineage = eval.terrain_lineage;
    phys.static_mesh_lineage = eval.mesh_lineage;
    if phys.terrain_field.is_some() {
        phys.collider_owners.insert(1, (None, eval.terrain_lineage));
    }
    if phys.static_mesh.is_some() {
        phys.collider_owners.insert(
            crate::physics::STATIC_MESH_COLLIDER_ID,
            (None, eval.mesh_lineage),
        );
    }

    for &(collider, lineage, bake_nav) in &eval.static_colliders {
        if bake_nav {
            phys.insert_static_collider(collider, None, lineage);
        }
    }

    let mut nav_tiles = Vec::with_capacity(item.profiles.len());
    for &profile in item.profiles.iter() {
        nav_tiles.push(bake_chunk_nav_tile(
            item.chunk,
            item.chunk_size,
            profile,
            &eval.terrain_heights,
            eval.terrain_resolution,
            &phys,
        ));
    }

    CompletedChunkJob {
        chunk: item.chunk,
        generation: item.generation,
        eval,
        local_lineage,
        nav_tiles,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct WorkerPool {
    queue: Arc<(Mutex<VecDeque<ChunkWorkItem>>, Condvar, Mutex<bool>)>,
    rx: mpsc::Receiver<CompletedChunkJob>,
    threads: Vec<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WorkerPool {
    pub fn new(num_threads: usize) -> Self {
        let queue = Arc::new((
            Mutex::new(VecDeque::new()),
            Condvar::new(),
            Mutex::new(false),
        ));
        let (tx, rx) = mpsc::channel();
        let mut threads = Vec::with_capacity(num_threads);
        for idx in 0..num_threads {
            let q = Arc::clone(&queue);
            let tx_c = tx.clone();
            let handle = std::thread::Builder::new()
                .name(format!("mycelium-world-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let item = {
                            let (lock, cv, stop) = &*q;
                            let mut guard = lock.lock().unwrap();
                            loop {
                                if *stop.lock().unwrap() {
                                    return;
                                }
                                if let Some(job) = guard.pop_front() {
                                    break job;
                                }
                                guard = cv.wait(guard).unwrap();
                            }
                        };
                        let done = execute_chunk_job(item);
                        let _ = tx_c.send(done);
                    }
                })
                .expect("spawn world worker");
            threads.push(handle);
        }
        Self { queue, rx, threads }
    }

    pub fn submit(&self, item: ChunkWorkItem) {
        let (lock, cv, _) = &*self.queue;
        let mut guard = lock.lock().unwrap();
        guard.push_back(item);
        cv.notify_one();
    }

    pub fn try_recv(&self) -> Option<CompletedChunkJob> {
        self.rx.try_recv().ok()
    }

    pub fn recv_blocking(&self) -> Option<CompletedChunkJob> {
        self.rx.recv().ok()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for WorkerPool {
    fn drop(&mut self) {
        {
            let (lock, cv, stop) = &*self.queue;
            let _guard = lock.lock().unwrap();
            *stop.lock().unwrap() = true;
            cv.notify_all();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}
