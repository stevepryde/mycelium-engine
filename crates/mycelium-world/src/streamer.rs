//! Chunk streaming lifecycle (`WORLD-2`), background chunk workers, and [`WorldManager`]
//! implementing `SpatialQueryBackend` and `NavQueryBackend`.

use std::collections::BTreeMap;
#[cfg(target_arch = "wasm32")]
use std::collections::VecDeque;
use std::sync::Arc;

use glam::{Vec2, Vec3};
use mycelium_api::builtins::{Mover2d, Mover3d, WorldTransform3d};
use mycelium_api::module::RayHit3d;
use mycelium_api::{
    ChunkVisualMesh, GroundHit3d, NavIslandSummary, NavQueryBackend, OverlapHit3d,
    ProcGenDescriptor, SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_physics::{Contacts, MoverState, Unanswered};

use crate::hierarchy::HierarchyTransformCache;
use crate::lineage::LineageTable;
use crate::navmesh::NavMeshWorld;
use crate::physics::{ChunkPhysicsData, PhysicsPartition};
use crate::prefab::PrefabRegistry;
use crate::region::{RegionError, RegionRegistry};
#[cfg(not(target_arch = "wasm32"))]
use crate::streamer_delta::WorkerPool;
#[cfg(target_arch = "wasm32")]
use crate::streamer_delta::execute_chunk_job;
use crate::streamer_delta::{ChunkWorkItem, CompletedChunkJob};

pub use crate::streamer_delta::{ChunkDeltaStore, ChunkState, PersistedEntityDelta};

/// Top-level large-world coordinator owning chunk streaming, `ProcGen ⊕ Stamps ⊕ Entities`,
/// `LineageTable`, `PrefabRegistry`, `HierarchyTransformCache`, `PhysicsPartition`, and `NavMeshWorld`.
pub struct WorldManager {
    pub chunk_size: f32,
    pub world_seed: u64,
    pub sim_radius: i32,
    pub render_radius: i32,
    pub y_radius: i32,
    pub hysteresis: i32,
    pub lineage: LineageTable,
    pub prefabs: PrefabRegistry,
    pub regions: RegionRegistry,
    pub hierarchy: HierarchyTransformCache,
    pub nav: NavMeshWorld,
    pub physics: PhysicsPartition,
    pub delta_store: ChunkDeltaStore,

    chunk_states: FxHashMap<ChunkCoord, ChunkState>,
    chunk_generations: FxHashMap<ChunkCoord, u64>,
    chunk_visuals: FxHashMap<ChunkCoord, Arc<[ChunkVisualMesh]>>,
    chunk_entities: FxHashMap<ChunkCoord, Vec<EntityId>>,
    procgen_stages: Arc<Vec<ProcGenDescriptor>>,
    regions_snapshot: Arc<RegionRegistry>,
    regions_dirty: bool,
    global_generation: u64,
    residency_generation: u64,
    in_flight: usize,
    desired_scratch: FxHashSet<ChunkCoord>,
    current_chunks_scratch: Vec<ChunkCoord>,
    to_queue_scratch: Vec<ChunkCoord>,

    #[cfg(not(target_arch = "wasm32"))]
    workers: Option<WorkerPool>,
    #[cfg(target_arch = "wasm32")]
    pending_wasm: VecDeque<ChunkWorkItem>,
}

impl WorldManager {
    #[must_use]
    pub fn new(chunk_size: f32, world_seed: u64) -> Self {
        assert!(
            chunk_size.is_finite() && chunk_size > 0.0,
            "chunk_size must be positive and finite"
        );
        Self {
            chunk_size,
            world_seed,
            sim_radius: 2,
            render_radius: 2,
            y_radius: 0,
            hysteresis: 1,
            lineage: LineageTable::new(),
            prefabs: PrefabRegistry::new(),
            regions: RegionRegistry::new(),
            hierarchy: HierarchyTransformCache::new(),
            nav: NavMeshWorld::new(chunk_size),
            physics: PhysicsPartition::new(chunk_size),
            delta_store: ChunkDeltaStore::new(),
            chunk_states: FxHashMap::default(),
            chunk_generations: FxHashMap::default(),
            chunk_visuals: FxHashMap::default(),
            chunk_entities: FxHashMap::default(),
            procgen_stages: Arc::new(Vec::new()),
            regions_snapshot: Arc::new(RegionRegistry::new()),
            regions_dirty: false,
            global_generation: 1,
            residency_generation: 0,
            in_flight: 0,
            desired_scratch: FxHashSet::default(),
            current_chunks_scratch: Vec::new(),
            to_queue_scratch: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            workers: None,
            #[cfg(target_arch = "wasm32")]
            pending_wasm: VecDeque::new(),
        }
    }

    /// Changes when chunk admission or eviction mutates the simulated environment.
    #[must_use]
    pub const fn residency_generation(&self) -> u64 {
        self.residency_generation
    }

    /// Snapshot admitted chunks without sharing mutable query state or worker queues.
    /// Pending requests belong to the source and can be scheduled independently by the fork.
    #[must_use]
    pub fn fork(&self) -> Self {
        self.snapshot(false)
    }

    /// Store only non-derivable spatial data. Rebuild the hierarchy and ECS
    /// colliders from the matching world before querying a restored snapshot.
    #[must_use]
    pub fn history_snapshot(&self) -> Self {
        self.snapshot(true)
    }

    fn snapshot(&self, history: bool) -> Self {
        let mut fork = Self {
            sim_radius: self.sim_radius,
            render_radius: self.render_radius,
            y_radius: self.y_radius,
            hysteresis: self.hysteresis,
            lineage: self.lineage.clone(),
            prefabs: self.prefabs.clone(),
            regions: self.regions.clone(),
            hierarchy: if history {
                HierarchyTransformCache::new()
            } else {
                self.hierarchy.clone()
            },
            nav: self.nav.fork(),
            physics: if history {
                self.physics.history_snapshot()
            } else {
                self.physics.clone()
            },
            delta_store: self.delta_store.clone(),
            chunk_generations: self.chunk_generations.clone(),
            chunk_visuals: self.chunk_visuals.clone(),
            chunk_entities: self.chunk_entities.clone(),
            procgen_stages: Arc::clone(&self.procgen_stages),
            regions_snapshot: Arc::clone(&self.regions_snapshot),
            regions_dirty: self.regions_dirty,
            global_generation: self.global_generation,
            residency_generation: self.residency_generation,
            ..Self::new(self.chunk_size, self.world_seed)
        };
        // Reloading chunks may have a replacement in flight. Keep their last admitted data.
        fork.chunk_states.extend(
            self.chunk_visuals
                .keys()
                .map(|&c| (c, ChunkState::Resident)),
        );
        fork
    }

    pub fn set_radii(&mut self, sim_radius: i32, render_radius: i32, hysteresis: i32) {
        self.sim_radius = sim_radius.max(0);
        self.render_radius = render_radius.max(self.sim_radius);
        self.hysteresis = hysteresis.max(0);
    }

    pub fn set_procgen_stages(&mut self, stages: Vec<ProcGenDescriptor>) {
        self.procgen_stages = Arc::new(stages);
    }

    #[must_use]
    pub fn chunk_state(&self, chunk: ChunkCoord) -> ChunkState {
        self.chunk_states
            .get(&chunk)
            .copied()
            .unwrap_or(ChunkState::Unloaded)
    }

    #[must_use]
    pub fn resident_chunks(&self) -> Vec<ChunkCoord> {
        let mut out = Vec::new();
        self.collect_resident_chunks_into(&mut out);
        out
    }

    /// Populate `out` with sorted resident chunk coordinates, reusing `out`'s allocation (`ARCH-4`).
    pub fn collect_resident_chunks_into(&self, out: &mut Vec<ChunkCoord>) {
        out.clear();
        out.extend(
            self.chunk_states
                .iter()
                .filter_map(|(&coord, &state)| (state == ChunkState::Resident).then_some(coord)),
        );
        out.sort_by_key(|c| (c.x, c.y, c.z));
    }

    /// Number of chunk generation jobs currently queued or executing in workers / `wasm32` slices.
    #[must_use]
    pub fn pending_chunk_count(&self) -> usize {
        self.in_flight
    }

    /// Drain completed background chunk jobs (or advance a bounded `wasm32` slice) without
    /// advancing gameplay simulation ticks.
    pub fn pump_completed_jobs(&mut self, world: &mut World) {
        self.drain_completed_jobs(world);
    }

    #[must_use]
    pub fn chunk_visuals(&self, chunk: ChunkCoord) -> Option<&[ChunkVisualMesh]> {
        self.chunk_visuals.get(&chunk).map(AsRef::as_ref)
    }

    /// Load or reload a `.region.ron` file and incrementally re-queue ONLY affected resident chunks (`PG-4`).
    pub fn reload_region_ron(
        &mut self,
        file: &str,
        ron_str: &str,
    ) -> Result<Vec<ChunkCoord>, RegionError> {
        let affected = self
            .regions
            .reload_region_ron(file, ron_str, self.chunk_size)?;
        self.regions_dirty = true;
        self.global_generation += 1;
        for &chunk in &affected {
            let state = self.chunk_state(chunk);
            if state != ChunkState::Unloaded && state != ChunkState::Evicting {
                self.queue_chunk(chunk);
            }
        }
        Ok(affected)
    }

    /// Synchronize streaming, background jobs, dynamic physics, nav blockers, and hierarchy poses.
    pub fn update(&mut self, world: &mut World, anchors: &[ChunkCoord]) {
        self.drain_completed_jobs(world);

        if !anchors.is_empty() {
            self.desired_scratch.clear();
            for &anchor in anchors {
                for dy in -self.y_radius..=self.y_radius {
                    for dz in -self.render_radius..=self.render_radius {
                        for dx in -self.render_radius..=self.render_radius {
                            self.desired_scratch.insert(ChunkCoord::new(
                                anchor.x + dx,
                                anchor.y + dy,
                                anchor.z + dz,
                            ));
                        }
                    }
                }
            }

            let keep_r = self.render_radius + self.hysteresis;
            self.current_chunks_scratch.clear();
            self.current_chunks_scratch
                .extend(self.chunk_states.keys().copied());
            for i in 0..self.current_chunks_scratch.len() {
                let chunk = self.current_chunks_scratch[i];
                let near_any = anchors.iter().any(|a| {
                    (chunk.x - a.x).abs() <= keep_r
                        && (chunk.y - a.y).abs() <= self.y_radius + self.hysteresis
                        && (chunk.z - a.z).abs() <= keep_r
                });
                if !near_any && self.chunk_state(chunk) == ChunkState::Resident {
                    self.evict_chunk(chunk, world);
                }
            }

            self.to_queue_scratch.clear();
            for &c in &self.desired_scratch {
                if self.chunk_state(c) == ChunkState::Unloaded {
                    self.to_queue_scratch.push(c);
                }
            }
            if !self.to_queue_scratch.is_empty() {
                let primary = anchors[0];
                self.to_queue_scratch.sort_unstable_by_key(|c| {
                    let dx = c.x - primary.x;
                    let dy = c.y - primary.y;
                    let dz = c.z - primary.z;
                    (dx * dx + dy * dy + dz * dz, *c)
                });
                for i in 0..self.to_queue_scratch.len() {
                    let c = self.to_queue_scratch[i];
                    self.queue_chunk(c);
                }
            }
        }

        self.drain_completed_jobs(world);
        self.physics.sync_from_world(world);
        self.nav.sync_dynamic_blockers(world);
        self.hierarchy.update(world, self.chunk_size);
    }

    /// Block / pump all pending chunk generation & nav baking jobs to completion (deterministic test/wasm helper).
    pub fn flush_all_pending_for_tests(&mut self, world: &mut World) {
        #[cfg(not(target_arch = "wasm32"))]
        while self.in_flight > 0 {
            if let Some(pool) = &self.workers
                && let Some(done) = pool.recv_blocking()
            {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.admit_completed_job(done, world);
            } else {
                break;
            }
        }

        #[cfg(target_arch = "wasm32")]
        while let Some(item) = self.pending_wasm.pop_front() {
            self.in_flight = self.in_flight.saturating_sub(1);
            let done = execute_chunk_job(item);
            self.admit_completed_job(done, world);
        }

        self.physics.sync_from_world(world);
        self.nav.sync_dynamic_blockers(world);
        self.hierarchy.update(world, self.chunk_size);
    }

    /// Explicitly queue a chunk for deterministic evaluation + meshing + nav baking.
    pub fn queue_chunk(&mut self, chunk: ChunkCoord) {
        if self.regions_dirty {
            self.regions_snapshot = Arc::new(self.regions.clone());
            self.regions_dirty = false;
        }
        self.global_generation += 1;
        let generation = self.global_generation;
        self.chunk_states.insert(chunk, ChunkState::Queued);
        self.chunk_generations.insert(chunk, generation);

        let item = ChunkWorkItem {
            chunk,
            world_seed: self.world_seed,
            chunk_size: self.chunk_size,
            generation,
            stages: Arc::clone(&self.procgen_stages),
            regions: Arc::clone(&self.regions_snapshot),
            profiles: Arc::new(self.nav.profiles.clone()),
        };

        self.chunk_states.insert(chunk, ChunkState::Generating);
        self.in_flight += 1;

        #[cfg(not(target_arch = "wasm32"))]
        {
            let pool = self.workers.get_or_insert_with(|| WorkerPool::new(2));
            pool.submit(item);
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.pending_wasm.push_back(item);
        }
    }

    pub fn evict_chunk(&mut self, chunk: ChunkCoord, world: &mut World) {
        self.residency_generation = self.residency_generation.wrapping_add(1);
        self.chunk_states.insert(chunk, ChunkState::Evicting);
        let extra = self.chunk_entities.remove(&chunk).unwrap_or_default();
        self.delta_store
            .evict_chunk_entities(chunk, world, self.chunk_size, &self.lineage, &extra);
        self.chunk_visuals.remove(&chunk);
        self.physics.remove_chunk(chunk);
        self.nav.remove_chunk(chunk);
        self.chunk_states.insert(chunk, ChunkState::Unloaded);
    }

    fn drain_completed_jobs(&mut self, world: &mut World) {
        #[cfg(not(target_arch = "wasm32"))]
        while let Some(done) = self.workers.as_ref().and_then(WorkerPool::try_recv) {
            self.in_flight = self.in_flight.saturating_sub(1);
            self.admit_completed_job(done, world);
        }

        #[cfg(target_arch = "wasm32")]
        {
            let budget = 2usize;
            for _ in 0..budget {
                let Some(item) = self.pending_wasm.pop_front() else {
                    break;
                };
                self.in_flight = self.in_flight.saturating_sub(1);
                let done = execute_chunk_job(item);
                self.admit_completed_job(done, world);
            }
        }
    }

    fn admit_completed_job(&mut self, job: CompletedChunkJob, world: &mut World) {
        if self.chunk_generations.get(&job.chunk).copied() != Some(job.generation) {
            return;
        }
        if self.chunk_state(job.chunk) == ChunkState::Unloaded {
            return;
        }
        self.residency_generation = self.residency_generation.wrapping_add(1);
        self.chunk_states.insert(job.chunk, ChunkState::Admitting);

        let mut remap: BTreeMap<LineageId, LineageId> = BTreeMap::new();
        remap.insert(LineageId::DYNAMIC, LineageId::DYNAMIC);
        for rec in job.local_lineage.iter() {
            if rec.id != LineageId::DYNAMIC {
                let host_id = self.lineage.register(rec.origin.clone());
                remap.insert(rec.id, host_id);
            }
        }
        let map_lin = |id: LineageId| remap.get(&id).copied().unwrap_or(id);

        let mut visuals = job.eval.visual_meshes;
        for m in &mut visuals {
            m.lineage = map_lin(m.lineage);
        }
        self.chunk_visuals.insert(job.chunk, visuals.into());

        let mut phys = ChunkPhysicsData::new(job.chunk, self.chunk_size);
        phys.terrain_field = job.eval.terrain_field;
        phys.terrain_y_bounds = job.eval.terrain_y_bounds;
        phys.static_mesh = job.eval.static_mesh;
        phys.nav_walkable_mesh = job.eval.nav_walkable_mesh;
        phys.has_custom_nav_mesh = job.eval.has_custom_nav_mesh;
        phys.static_mesh_bounds = job.eval.static_mesh_bounds;
        if let Some((bmin, bmax)) = job.eval.static_mesh_bounds {
            phys.record_local_bounds(bmin, bmax);
        }
        let terrain_lin = map_lin(job.eval.terrain_lineage);
        let mesh_lin = map_lin(job.eval.mesh_lineage);
        phys.terrain_lineage = terrain_lin;
        phys.static_mesh_lineage = mesh_lin;
        if phys.terrain_field.is_some() {
            phys.collider_owners.insert(1, (None, terrain_lin));
        }
        if phys.static_mesh.is_some() {
            phys.collider_owners
                .insert(crate::physics::STATIC_MESH_COLLIDER_ID, (None, mesh_lin));
        }
        for (collider, lineage, _) in job.eval.static_colliders {
            phys.insert_static_collider(collider, None, map_lin(lineage));
        }
        self.physics.insert_chunk(phys);

        for tile in job.nav_tiles {
            self.nav.insert_tile(tile);
        }

        if let Some(old_ents) = self.chunk_entities.remove(&job.chunk) {
            for ent in old_ents {
                if world
                    .entities()
                    .get(ent)
                    .is_some_and(|s| !s.flags.contains(EntityFlags::PERSISTENT))
                {
                    world.despawn_immediate(ent);
                }
            }
        }

        let had_delta = self.delta_store.has_chunk(job.chunk);
        let mut spawned = Vec::new();
        if had_delta {
            spawned.extend(self.delta_store.restore_chunk_entities(
                job.chunk,
                world,
                &mut self.lineage,
            ));
        }
        for req in job.eval.prefab_spawns {
            let Some(is_persistent) = self.prefabs.is_prefab_persistent(&req.prefab) else {
                continue;
            };
            if had_delta && is_persistent {
                continue;
            }
            let pos = WorldPos3d::new(job.chunk, req.local_position);
            if let Ok(ent) = self.prefabs.spawn_prefab_at(
                &req.prefab,
                world,
                &mut self.lineage,
                Some(pos),
                Some(req.origin),
            ) {
                if let Some(mut wt) = world.get_component::<WorldTransform3d>(ent) {
                    let combined = req.rotation * wt.rotation;
                    if combined.is_finite() && combined.length_squared() > 1e-12 {
                        let norm = combined.normalize();
                        if norm != wt.rotation {
                            wt.rotation = norm;
                            let _ = world.insert_component(ent, wt);
                        }
                    }
                }
                spawned.push(ent);
            }
        }
        self.chunk_entities.insert(job.chunk, spawned);
        self.chunk_states.insert(job.chunk, ChunkState::Resident);
    }

    #[must_use]
    pub fn connected_islands(
        &self,
        profile_id: u32,
        min_chunk: ChunkCoord,
        max_chunk: ChunkCoord,
    ) -> NavIslandSummary {
        self.nav.connected_islands(profile_id, min_chunk, max_chunk)
    }
}

impl SpatialQueryBackend for WorldManager {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        self.physics.step_mover3d(
            base_chunk,
            local_pos,
            mover,
            dt,
            ignore_collider_id,
            out_contacts,
        )
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        self.physics
            .step_mover2d(pos, mover, dt, ignore_collider_id, out_contacts)
    }

    fn pick_ray3d(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        self.physics.pick_ray3d(origin, dir, max_dist, mask)
    }

    fn pick_ray3d_ignoring(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<RayHit3d> {
        self.physics
            .pick_ray3d_ignoring(origin, dir, max_dist, mask, ignore_collider_id)
    }

    fn cast_sphere3d(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        self.physics
            .cast_sphere3d(origin, radius, dir, max_dist, mask, ignore_collider_id)
    }

    fn ground_under3d(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d> {
        self.physics.ground_under3d(pos, radius, max_drop, mask)
    }

    fn overlap_sphere3d_slice(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &mut [OverlapHit3d],
    ) -> usize {
        self.physics
            .overlap_sphere3d_slice(center, radius, mask, out)
    }

    fn overlap_sphere3d(&self, center: WorldPos3d, radius: f32, mask: u32, out_ids: &mut Vec<u64>) {
        self.physics.overlap_sphere3d(center, radius, mask, out_ids);
    }
}

impl NavQueryBackend for WorldManager {
    fn find_path(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        self.nav.find_path(profile_id, start, goal, out_waypoints)
    }

    fn find_path_slice(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        self.nav
            .find_path_slice(profile_id, start, goal, out_waypoints)
    }

    fn closest_nav_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d> {
        self.nav.closest_nav_point(profile_id, pos, search_radius)
    }

    fn is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool {
        self.nav.is_reachable(profile_id, start, goal)
    }

    fn nav_generation(&self) -> u64 {
        self.nav.generation()
    }
}
