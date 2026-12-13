//! Chunk-partitioned `sgl-physics` collision worlds, zero-allocation stack
//! `RegionPhysicsWorld`, and `SpatialQueryBackend` helpers (`PHYS-1`..`PHYS-5`).

use std::sync::Arc;

use glam::{Quat, Vec2, Vec3};
use mycelium_api::builtins::{Collider3d, Mover2d, Transform2d, WorldTransform3d};
use mycelium_api::{Component, LAYER_WORLD_SOLID, WorldHost, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_physics::{
    Collider, ColliderKind, ColliderSet, Convex, Cut, HeightField, Shape, TriangleSet, Unanswered,
    World as PhysicsWorld,
};

/// Maximum number of chunks assembled on the stack for a single `RegionPhysicsWorld` query (`PHYS-3`).
pub const MAX_REGION_CHUNKS: usize = 64;

/// Broadphase cell size (metres) inside each chunk's `ColliderSet` (`PHYS-2`).
pub const COLLIDER_CELL_SIZE: f32 = 4.0;

/// Collider ID prefix for `HeightField` terrain cells (`(id >> 32) == 0`, never collides with `EntityId`).
pub const TERRAIN_COLLIDER_ID_PREFIX: u64 = 0x0001_0000;

/// Collider ID for static procedural chunk meshes (`(id >> 32) == 0`, never collides with `EntityId`).
pub const STATIC_MESH_COLLIDER_ID: u64 = 2;

/// Encode a `TerrainSample::material_id` into a non-entity `HeightField` cell collider ID.
#[inline]
#[must_use]
pub const fn encode_terrain_collider_id(material_id: u16) -> u64 {
    TERRAIN_COLLIDER_ID_PREFIX | (material_id as u64)
}

/// Decode `TerrainSample::material_id` from a terrain cell collider ID, or `None` for non-terrain IDs.
#[inline]
#[must_use]
pub const fn decode_terrain_material_id(collider_id: u64) -> Option<u16> {
    if (collider_id & !0xFFFF) == TERRAIN_COLLIDER_ID_PREFIX {
        Some((collider_id & 0xFFFF) as u16)
    } else {
        None
    }
}

/// Per-chunk static collision geometry stored in chunk-local `[0, chunk_size)` coordinates (`PHYS-2`).
#[derive(Clone, Debug)]
pub struct ChunkPhysicsData {
    pub chunk: ChunkCoord,
    pub chunk_size: f32,
    pub terrain_field: Option<Arc<HeightField>>,
    pub static_mesh: Option<Arc<TriangleSet>>,
    pub nav_walkable_mesh: Option<Arc<TriangleSet>>,
    pub has_custom_nav_mesh: bool,
    pub static_mesh_bounds: Option<(Vec3, Vec3)>,
    pub terrain_layers: u32,
    pub static_mesh_layers: u32,
    pub terrain_lineage: LineageId,
    pub static_mesh_lineage: LineageId,
    pub static_colliders: ColliderSet<Vec3>,
    pub sensor_colliders: ColliderSet<Vec3>,
    pub collider_owners: FxHashMap<u64, (Option<EntityId>, LineageId)>,
    /// World-Y `[min_height, max_height]` span of `terrain_field` when present (used so actors/casts
    /// in `chunk.y != 0` still hit elevated/depressed `HeightField` terrain stored on `chunk.y == 0`).
    pub terrain_y_bounds: Option<(f32, f32)>,
    pub max_overhang: f32,
}

impl ChunkPhysicsData {
    #[must_use]
    pub fn new(chunk: ChunkCoord, chunk_size: f32) -> Self {
        Self {
            chunk,
            chunk_size,
            terrain_field: None,
            static_mesh: None,
            nav_walkable_mesh: None,
            has_custom_nav_mesh: false,
            static_mesh_bounds: None,
            terrain_layers: LAYER_WORLD_SOLID,
            static_mesh_layers: LAYER_WORLD_SOLID,
            terrain_lineage: LineageId::DYNAMIC,
            static_mesh_lineage: LineageId::DYNAMIC,
            static_colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            sensor_colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            collider_owners: FxHashMap::default(),
            terrain_y_bounds: None,
            max_overhang: 0.0,
        }
    }

    /// Record chunk-local geometry bounds `[min, max]` (e.g., from a `TriangleSet` static mesh)
    /// into `max_overhang` so queries in neighboring chunks include overhanging triangles.
    pub fn record_local_bounds(&mut self, min: Vec3, max: Vec3) {
        let protrude = (-min.x)
            .max(-min.y)
            .max(-min.z)
            .max(max.x - self.chunk_size)
            .max(max.y - self.chunk_size)
            .max(max.z - self.chunk_size);
        if protrude.is_finite() && protrude > 0.0 {
            self.max_overhang = self.max_overhang.max(protrude + 0.5);
        }
    }

    /// Insert a static collider (or sensor) in chunk-local coordinates and record its provenance.
    pub fn insert_static_collider(
        &mut self,
        collider: Collider<Vec3>,
        entity: Option<EntityId>,
        lineage: LineageId,
    ) {
        let half = collider.shape.half_extents();
        let cmin = collider.position - half;
        let cmax = collider.position + half;
        let protrude = (-cmin.x)
            .max(-cmin.y)
            .max(-cmin.z)
            .max(cmax.x - self.chunk_size)
            .max(cmax.y - self.chunk_size)
            .max(cmax.z - self.chunk_size);
        if protrude.is_finite() && protrude > 0.0 {
            self.max_overhang = self.max_overhang.max(protrude + 0.5);
        }
        self.collider_owners.insert(collider.id, (entity, lineage));
        if collider.kind == ColliderKind::Sensor {
            self.sensor_colliders.insert(collider);
        } else {
            self.static_colliders.insert(collider);
        }
    }

    /// Look up `(Option<EntityId>, LineageId)` for `collider_id`.
    #[inline]
    #[must_use]
    pub fn owner_of(&self, collider_id: u64) -> Option<(Option<EntityId>, LineageId)> {
        if decode_terrain_material_id(collider_id).is_some() {
            return Some((None, self.terrain_lineage));
        }
        if collider_id == STATIC_MESH_COLLIDER_ID {
            return self
                .collider_owners
                .get(&STATIC_MESH_COLLIDER_ID)
                .copied()
                .or(Some((None, self.static_mesh_lineage)));
        }
        self.collider_owners.get(&collider_id).copied()
    }

    /// Visit colliders near `[min, max]`, skipping terrain/static-mesh walks when masked out and
    /// tagging yielded surface triangles with `terrain_layers` / `static_mesh_layers`.
    pub fn colliders_near_masked(
        &self,
        min: Vec3,
        max: Vec3,
        mask: u32,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        let mut unanswered = false;
        if (self.terrain_layers & mask) != 0
            && let Some(hf) = &self.terrain_field
        {
            let layers = self.terrain_layers;
            if hf
                .colliders_near(min, max, &mut |c| {
                    let mut tagged = *c;
                    tagged.layers = layers;
                    visit(&tagged);
                })
                .is_err()
            {
                unanswered = true;
            }
        }
        if (self.static_mesh_layers & mask) != 0
            && let Some(mesh) = &self.static_mesh
        {
            let layers = self.static_mesh_layers;
            if mesh
                .colliders_near(min, max, &mut |c| {
                    let mut tagged = *c;
                    tagged.layers = layers;
                    visit(&tagged);
                })
                .is_err()
            {
                unanswered = true;
            }
        }
        if self
            .static_colliders
            .colliders_near(min, max, visit)
            .is_err()
        {
            unanswered = true;
        }
        if self
            .sensor_colliders
            .colliders_near(min, max, visit)
            .is_err()
        {
            unanswered = true;
        }
        if unanswered { Err(Unanswered) } else { Ok(()) }
    }

    /// Visit colliders along `[min, max] + motion`, skipping terrain/static-mesh walks when masked
    /// out and tagging yielded surface triangles with `terrain_layers` / `static_mesh_layers`.
    pub fn colliders_along_masked(
        &self,
        min: Vec3,
        max: Vec3,
        motion: Vec3,
        mask: u32,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        if (self.terrain_layers & mask) != 0
            && let Some(hf) = &self.terrain_field
        {
            let layers = self.terrain_layers;
            hf.colliders_along(min, max, motion, &mut |c| {
                let mut tagged = *c;
                tagged.layers = layers;
                visit(&tagged);
            })?;
        }
        if (self.static_mesh_layers & mask) != 0
            && let Some(mesh) = &self.static_mesh
        {
            let layers = self.static_mesh_layers;
            mesh.colliders_along(min, max, motion, &mut |c| {
                let mut tagged = *c;
                tagged.layers = layers;
                visit(&tagged);
            })?;
        }
        self.static_colliders
            .colliders_along(min, max, motion, visit)?;
        self.sensor_colliders
            .colliders_along(min, max, motion, visit)
    }
}

impl PhysicsWorld<Vec3> for ChunkPhysicsData {
    fn colliders_near(
        &self,
        min: Vec3,
        max: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        self.colliders_near_masked(min, max, u32::MAX, visit)
    }

    fn colliders_along(
        &self,
        min: Vec3,
        max: Vec3,
        motion: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        self.colliders_along_masked(min, max, motion, u32::MAX, visit)
    }
}

/// Per-chunk dynamic colliders in chunk-local coordinates (`PHYS-2`).
#[derive(Clone, Debug)]
pub struct DynamicChunkBucket {
    pub colliders: ColliderSet<Vec3>,
    pub sensors: ColliderSet<Vec3>,
    pub owners: FxHashMap<u64, (EntityId, LineageId)>,
    cached_colliders: FxHashMap<u64, Collider<Vec3>>,
    cached_sensors: FxHashMap<u64, Collider<Vec3>>,
    seen_colliders: FxHashSet<u64>,
    seen_sensors: FxHashSet<u64>,
    stale_ids: Vec<u64>,
}

impl Default for DynamicChunkBucket {
    fn default() -> Self {
        Self {
            colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            sensors: ColliderSet::new(COLLIDER_CELL_SIZE),
            owners: FxHashMap::default(),
            cached_colliders: FxHashMap::default(),
            cached_sensors: FxHashMap::default(),
            seen_colliders: FxHashSet::default(),
            seen_sensors: FxHashSet::default(),
            stale_ids: Vec::new(),
        }
    }
}

/// One chunk slice inside [`RegionPhysicsWorld`] translated relative to `base_chunk`.
#[derive(Clone, Copy)]
pub struct RegionChunkEntry<'a> {
    pub chunk: ChunkCoord,
    pub static_data: Option<&'a ChunkPhysicsData>,
    pub dynamic_bucket: Option<&'a DynamicChunkBucket>,
    pub static_ecs_bucket: Option<&'a DynamicChunkBucket>,
    pub offset: Vec3,
}

/// Zero-allocation stack composite `sgl_physics::World<Vec3>` spanning nearby chunks in
/// `base_chunk`-local coordinates (`PHYS-3`).
pub struct RegionPhysicsWorld<'a> {
    entries: [Option<RegionChunkEntry<'a>>; MAX_REGION_CHUNKS],
    len: usize,
    ignore_id: u64,
    sensors_only: bool,
    query_mask: u32,
}

impl<'a> RegionPhysicsWorld<'a> {
    #[must_use]
    pub fn new(ignore_id: u64) -> Self {
        Self {
            entries: [None; MAX_REGION_CHUNKS],
            len: 0,
            ignore_id,
            sensors_only: false,
            query_mask: u32::MAX,
        }
    }

    #[must_use]
    pub fn with_sensors_only(mut self, sensors_only: bool) -> Self {
        self.sensors_only = sensors_only;
        self
    }

    #[must_use]
    pub fn with_mask(mut self, mask: u32) -> Self {
        self.query_mask = mask;
        self
    }

    pub fn push(&mut self, entry: RegionChunkEntry<'a>) -> bool {
        if self.len >= MAX_REGION_CHUNKS {
            return false;
        }
        self.entries[self.len] = Some(entry);
        self.len += 1;
        true
    }

    #[must_use]
    pub fn has_any_sensors(&self) -> bool {
        self.entries[..self.len].iter().flatten().any(|e| {
            e.static_data
                .is_some_and(|s| !s.sensor_colliders.is_empty())
                || e.dynamic_bucket.is_some_and(|d| !d.sensors.is_empty())
                || e.static_ecs_bucket.is_some_and(|d| !d.sensors.is_empty())
        })
    }

    #[must_use]
    pub fn lookup_owner(
        &self,
        collider_id: u64,
        hint_pos_local: Vec3,
        chunk_size: f32,
    ) -> (Option<EntityId>, LineageId) {
        // Check closest chunk by hint position first.
        let mut fallback = None;
        for entry in self.entries[..self.len].iter().flatten() {
            let in_chunk = hint_pos_local - entry.offset;
            let inside = in_chunk.x >= -0.5
                && in_chunk.x <= chunk_size + 0.5
                && in_chunk.y >= -0.5
                && in_chunk.y <= chunk_size + 0.5
                && in_chunk.z >= -0.5
                && in_chunk.z <= chunk_size + 0.5;
            if let Some(d) = entry.dynamic_bucket
                && let Some(&(ent, lin)) = d.owners.get(&collider_id)
            {
                if inside {
                    return (Some(ent), lin);
                }
                fallback = Some((Some(ent), lin));
            }
            if let Some(sec) = entry.static_ecs_bucket
                && let Some(&(ent, lin)) = sec.owners.get(&collider_id)
            {
                if inside {
                    return (Some(ent), lin);
                }
                fallback = fallback.or(Some((Some(ent), lin)));
            }
            if let Some(s) = entry.static_data
                && let Some(owner) = s.owner_of(collider_id)
            {
                if inside {
                    return owner;
                }
                fallback = fallback.or(Some(owner));
            }
        }
        fallback.unwrap_or((None, LineageId::DYNAMIC))
    }
}

impl PhysicsWorld<Vec3> for RegionPhysicsWorld<'_> {
    fn colliders_near(
        &self,
        min: Vec3,
        max: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        let ignore_id = self.ignore_id;
        let mask = self.query_mask;
        let sensors_only = self.sensors_only;
        for entry in self.entries[..self.len].iter().flatten() {
            let local_min = min - entry.offset;
            let local_max = max - entry.offset;
            let mut translate = |c: &Collider<Vec3>| {
                if (ignore_id != 0 && c.id == ignore_id) || (c.layers & mask) == 0 {
                    return;
                }
                let mut shifted = *c;
                shifted.position += entry.offset;
                if sensors_only {
                    shifted.kind = ColliderKind::Solid;
                }
                visit(&shifted);
            };
            if sensors_only {
                if let Some(s) = entry.static_data
                    && !s.sensor_colliders.is_empty()
                {
                    s.sensor_colliders
                        .colliders_near(local_min, local_max, &mut translate)?;
                }
                if let Some(d) = entry.dynamic_bucket
                    && !d.sensors.is_empty()
                {
                    d.sensors
                        .colliders_near(local_min, local_max, &mut translate)?;
                }
                if let Some(sec) = entry.static_ecs_bucket
                    && !sec.sensors.is_empty()
                {
                    sec.sensors
                        .colliders_near(local_min, local_max, &mut translate)?;
                }
            } else {
                if let Some(s) = entry.static_data {
                    s.colliders_near_masked(local_min, local_max, mask, &mut translate)?;
                }
                if let Some(d) = entry.dynamic_bucket {
                    d.colliders
                        .colliders_near(local_min, local_max, &mut translate)?;
                    d.sensors
                        .colliders_near(local_min, local_max, &mut translate)?;
                }
                if let Some(sec) = entry.static_ecs_bucket {
                    sec.colliders
                        .colliders_near(local_min, local_max, &mut translate)?;
                    sec.sensors
                        .colliders_near(local_min, local_max, &mut translate)?;
                }
            }
        }
        Ok(())
    }

    fn colliders_along(
        &self,
        min: Vec3,
        max: Vec3,
        motion: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        let ignore_id = self.ignore_id;
        let mask = self.query_mask;
        let sensors_only = self.sensors_only;
        for entry in self.entries[..self.len].iter().flatten() {
            let local_min = min - entry.offset;
            let local_max = max - entry.offset;
            let mut translate = |c: &Collider<Vec3>| {
                if (ignore_id != 0 && c.id == ignore_id) || (c.layers & mask) == 0 {
                    return;
                }
                let mut shifted = *c;
                shifted.position += entry.offset;
                if sensors_only {
                    shifted.kind = ColliderKind::Solid;
                }
                visit(&shifted);
            };
            if sensors_only {
                if let Some(s) = entry.static_data
                    && !s.sensor_colliders.is_empty()
                {
                    s.sensor_colliders.colliders_along(
                        local_min,
                        local_max,
                        motion,
                        &mut translate,
                    )?;
                }
                if let Some(d) = entry.dynamic_bucket
                    && !d.sensors.is_empty()
                {
                    d.sensors
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                }
                if let Some(sec) = entry.static_ecs_bucket
                    && !sec.sensors.is_empty()
                {
                    sec.sensors
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                }
            } else {
                if let Some(s) = entry.static_data {
                    s.colliders_along_masked(local_min, local_max, motion, mask, &mut translate)?;
                }
                if let Some(d) = entry.dynamic_bucket {
                    d.colliders
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                    d.sensors
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                }
                if let Some(sec) = entry.static_ecs_bucket {
                    sec.colliders
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                    sec.sensors
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                }
            }
        }
        Ok(())
    }
}

/// Opaque snapshot of [`PhysicsPartition`] kinematic velocity tracking slots used to isolate
/// fork and probe simulation steps from the live world (`ECS-8`, `AGT-9`).
#[derive(Clone, Debug, Default)]
pub struct KinematicSyncSnapshot(Vec<PrevKinematicColliderSlot>);

#[derive(Clone, Copy, Debug, Default)]
struct PrevKinematicColliderSlot {
    generation: u32,
    last_sync_tick: u64,
    collider_pos: WorldPos3d,
    velocity: Vec3,
}

/// Partitioned 3D static + dynamic physics storage and 2D physics world (`PHYS-1`..`PHYS-5`).
#[derive(Clone, Debug)]
pub struct PhysicsPartition {
    pub chunk_size: f32,
    pub static_chunks: FxHashMap<ChunkCoord, Arc<ChunkPhysicsData>>,
    pub dynamic_3d: FxHashMap<ChunkCoord, DynamicChunkBucket>,
    pub static_ecs_3d: FxHashMap<ChunkCoord, DynamicChunkBucket>,
    pub world_2d: ColliderSet<Vec2>,
    cached_2d: FxHashMap<u64, Collider<Vec2>>,
    seen_2d: FxHashSet<u64>,
    stale_2d: Vec<u64>,
    pub(crate) max_overhang: f32,
    static_max_overhang: f32,
    prev_kinematic_slots: Vec<PrevKinematicColliderSlot>,
    wt3_id: Option<ComponentId>,
    col3_id: Option<ComponentId>,
    t2_id: Option<ComponentId>,
    mov2_id: Option<ComponentId>,
}

impl PhysicsPartition {
    #[must_use]
    pub fn new(chunk_size: f32) -> Self {
        Self {
            chunk_size,
            static_chunks: FxHashMap::default(),
            dynamic_3d: FxHashMap::default(),
            static_ecs_3d: FxHashMap::default(),
            world_2d: ColliderSet::new(chunk_size),
            cached_2d: FxHashMap::default(),
            seen_2d: FxHashSet::default(),
            stale_2d: Vec::new(),
            max_overhang: 2.0,
            static_max_overhang: 2.0,
            prev_kinematic_slots: Vec::new(),
            wt3_id: None,
            col3_id: None,
            t2_id: None,
            mov2_id: None,
        }
    }

    // Dynamic buckets are rebuilt by sync_from_world on a detached preview.
    // Only static spatial data and the velocity history cannot be derived there.
    pub(crate) fn history_snapshot(&self) -> Self {
        Self {
            static_chunks: self.static_chunks.clone(),
            static_max_overhang: self.static_max_overhang,
            prev_kinematic_slots: self.prev_kinematic_slots.clone(),
            ..Self::new(self.chunk_size)
        }
    }

    pub fn insert_chunk(&mut self, data: ChunkPhysicsData) {
        if data.max_overhang > self.static_max_overhang {
            self.static_max_overhang = data.max_overhang;
            self.max_overhang = self.max_overhang.max(self.static_max_overhang);
        }
        self.static_chunks.insert(data.chunk, Arc::new(data));
    }

    pub fn remove_chunk(&mut self, chunk: ChunkCoord) {
        self.static_chunks.remove(&chunk);
    }

    /// Snapshot kinematic velocity tracking state before temporarily syncing a fork/probe world.
    #[must_use]
    pub fn snapshot_kinematic_state(&self) -> KinematicSyncSnapshot {
        KinematicSyncSnapshot(self.prev_kinematic_slots.clone())
    }

    /// Restore kinematic velocity tracking state after stepping a fork/probe world.
    pub fn restore_kinematic_state(&mut self, snapshot: KinematicSyncSnapshot) {
        self.prev_kinematic_slots = snapshot.0;
    }

    /// Synchronize dynamic (and ECS-spawned static) `Collider3d` and 2D `Mover2d` colliders from `world`.
    pub fn sync_from_world(&mut self, world: &World) {
        for b in self.dynamic_3d.values_mut() {
            b.owners.clear();
            b.seen_colliders.clear();
            b.seen_sensors.clear();
        }
        for b in self.static_ecs_3d.values_mut() {
            b.owners.clear();
            b.seen_colliders.clear();
            b.seen_sensors.clear();
        }
        self.seen_2d.clear();

        let tick = world.tick();
        let dt = WorldHost::fixed_dt(world).max(1e-6);
        let total_slots = world.entities().total_slots() as usize;
        if total_slots > self.prev_kinematic_slots.len() {
            self.prev_kinematic_slots
                .resize(total_slots, PrevKinematicColliderSlot::default());
        }
        let max_delta_sq = self.chunk_size * self.chunk_size;
        let mut overhang = self.static_max_overhang.max(2.0);

        self.wt3_id = self
            .wt3_id
            .or_else(|| world.components().id_by_slug("world_transform3d"));
        self.col3_id = self
            .col3_id
            .or_else(|| world.components().id_by_slug("collider3d"));
        self.t2_id = self
            .t2_id
            .or_else(|| world.components().id_by_slug("transform2d"));
        self.mov2_id = self
            .mov2_id
            .or_else(|| world.components().id_by_slug("mover2d"));

        if let (Some(wt_id), Some(c3_id)) = (self.wt3_id, self.col3_id) {
            let wt_sz = core::mem::size_of::<WorldTransform3d>();
            let c3_sz = core::mem::size_of::<Collider3d>();
            for arch in &world.archetypes().archetypes {
                let (Some(wt_col), Some(c3_col)) = (
                    arch.layout.column_index(wt_id),
                    arch.layout.column_index(c3_id),
                ) else {
                    continue;
                };
                for page in &arch.pages {
                    if page.len == 0 {
                        continue;
                    }
                    let wt_bytes = page.as_bytes();
                    let wt_off = arch.layout.columns[wt_col].offset;
                    let c3_off = arch.layout.columns[c3_col].offset;
                    for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                        let col = Collider3d::read_component_bytes(
                            &wt_bytes[c3_off + i * c3_sz..c3_off + (i + 1) * c3_sz],
                        );
                        if !col.active {
                            continue;
                        }
                        let mut wt = WorldTransform3d::read_component_bytes(
                            &wt_bytes[wt_off + i * wt_sz..wt_off + (i + 1) * wt_sz],
                        );
                        wt.normalize(self.chunk_size);
                        let slot = world.entities().get(entity);
                        if slot.is_some_and(|s| !s.flags.contains(EntityFlags::ENABLED)) {
                            continue;
                        }
                        let is_static = slot.is_some_and(|s| s.flags.contains(EntityFlags::STATIC));
                        let lineage = slot.map_or(LineageId::DYNAMIC, |s| s.lineage);
                        let mut collider = build_sgl_collider3d(entity.raw(), &wt, &col);

                        let half = collider.shape.half_extents();
                        let cmin = collider.position - half;
                        let cmax = collider.position + half;
                        let protrude = (-cmin.x)
                            .max(-cmin.y)
                            .max(-cmin.z)
                            .max(cmax.x - self.chunk_size)
                            .max(cmax.y - self.chunk_size)
                            .max(cmax.z - self.chunk_size);
                        if protrude.is_finite() && protrude > 0.0 {
                            overhang = overhang.max(protrude + 0.5);
                        }

                        if !is_static && !entity.is_local() {
                            let idx = entity.table_slot() as usize;
                            if idx < self.prev_kinematic_slots.len() {
                                let cur_pos = WorldPos3d::from_chunk_and_local_normalized(
                                    wt.chunk,
                                    collider.position,
                                    self.chunk_size,
                                );
                                let kslot = &mut self.prev_kinematic_slots[idx];
                                if kslot.generation != entity.generation()
                                    || tick < kslot.last_sync_tick
                                {
                                    kslot.generation = entity.generation();
                                    kslot.last_sync_tick = tick;
                                    kslot.collider_pos = cur_pos;
                                    kslot.velocity = Vec3::ZERO;
                                } else if tick > kslot.last_sync_tick {
                                    let elapsed = dt * ((tick - kslot.last_sync_tick) as f32);
                                    let delta =
                                        kslot.collider_pos.delta_to(cur_pos, self.chunk_size);
                                    let vel = if !col.is_sensor
                                        && delta.is_finite()
                                        && delta.length_squared() <= max_delta_sq
                                    {
                                        delta / elapsed
                                    } else {
                                        Vec3::ZERO
                                    };
                                    kslot.collider_pos = cur_pos;
                                    kslot.last_sync_tick = tick;
                                    kslot.velocity = vel;
                                } else if cur_pos != kslot.collider_pos {
                                    let delta =
                                        kslot.collider_pos.delta_to(cur_pos, self.chunk_size);
                                    kslot.velocity = if !col.is_sensor
                                        && delta.is_finite()
                                        && delta.length_squared() <= max_delta_sq
                                    {
                                        delta / dt
                                    } else {
                                        Vec3::ZERO
                                    };
                                    kslot.collider_pos = cur_pos;
                                }
                                collider = collider.with_velocity(kslot.velocity);
                            }
                        }

                        let bucket_map = if is_static {
                            &mut self.static_ecs_3d
                        } else {
                            &mut self.dynamic_3d
                        };
                        let bucket = bucket_map.entry(wt.chunk).or_default();
                        bucket.owners.insert(entity.raw(), (entity, lineage));
                        if collider.kind == ColliderKind::Sensor {
                            bucket.seen_sensors.insert(collider.id);
                            upsert_collider3d(
                                &mut bucket.sensors,
                                &mut bucket.cached_sensors,
                                collider,
                            );
                        } else {
                            bucket.seen_colliders.insert(collider.id);
                            upsert_collider3d(
                                &mut bucket.colliders,
                                &mut bucket.cached_colliders,
                                collider,
                            );
                        }
                    }
                }
            }
        }
        for b in self.dynamic_3d.values_mut() {
            prune_unseen_colliders3d(
                &mut b.colliders,
                &mut b.cached_colliders,
                &b.seen_colliders,
                &mut b.stale_ids,
            );
            prune_unseen_colliders3d(
                &mut b.sensors,
                &mut b.cached_sensors,
                &b.seen_sensors,
                &mut b.stale_ids,
            );
        }
        for b in self.static_ecs_3d.values_mut() {
            prune_unseen_colliders3d(
                &mut b.colliders,
                &mut b.cached_colliders,
                &b.seen_colliders,
                &mut b.stale_ids,
            );
            prune_unseen_colliders3d(
                &mut b.sensors,
                &mut b.cached_sensors,
                &b.seen_sensors,
                &mut b.stale_ids,
            );
        }
        self.max_overhang = overhang;

        if let (Some(t2_id), Some(m2_id)) = (self.t2_id, self.mov2_id) {
            let t2_sz = core::mem::size_of::<Transform2d>();
            let m2_sz = core::mem::size_of::<Mover2d>();
            for arch in &world.archetypes().archetypes {
                let (Some(t2_col), Some(m2_col)) = (
                    arch.layout.column_index(t2_id),
                    arch.layout.column_index(m2_id),
                ) else {
                    continue;
                };
                for page in &arch.pages {
                    if page.len == 0 {
                        continue;
                    }
                    let raw = page.as_bytes();
                    let t2_off = arch.layout.columns[t2_col].offset;
                    let m2_off = arch.layout.columns[m2_col].offset;
                    for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                        let t2 = Transform2d::read_component_bytes(
                            &raw[t2_off + i * t2_sz..t2_off + (i + 1) * t2_sz],
                        );
                        let m2 = Mover2d::read_component_bytes(
                            &raw[m2_off + i * m2_sz..m2_off + (i + 1) * m2_sz],
                        );
                        let shape = if m2.radius > 0.0 {
                            Shape::Ball { radius: m2.radius }
                        } else {
                            Shape::Box {
                                half: m2.half_extents,
                            }
                        };
                        let col2d = Collider::new(entity.raw(), shape, t2.position)
                            .with_layers(m2.collision_mask);
                        self.seen_2d.insert(col2d.id);
                        upsert_collider2d(&mut self.world_2d, &mut self.cached_2d, col2d);
                    }
                }
            }
        }
        prune_unseen_colliders2d(
            &mut self.world_2d,
            &mut self.cached_2d,
            &self.seen_2d,
            &mut self.stale_2d,
        );
    }
}

fn upsert_collider3d(
    set: &mut ColliderSet<Vec3>,
    cached: &mut FxHashMap<u64, Collider<Vec3>>,
    collider: Collider<Vec3>,
) {
    if let Some(prev) = cached.get_mut(&collider.id) {
        if prev.shape == collider.shape
            && prev.kind == collider.kind
            && prev.layers == collider.layers
            && prev.cut == collider.cut
            && prev.push == collider.push
        {
            if prev.position != collider.position {
                set.set_position(collider.id, collider.position);
            }
            if prev.velocity != collider.velocity {
                set.set_velocity(collider.id, collider.velocity);
            }
            *prev = collider;
        } else {
            set.insert(collider);
            *prev = collider;
        }
    } else {
        set.insert(collider);
        cached.insert(collider.id, collider);
    }
}

fn prune_unseen_colliders3d(
    set: &mut ColliderSet<Vec3>,
    cached: &mut FxHashMap<u64, Collider<Vec3>>,
    seen: &FxHashSet<u64>,
    stale_ids: &mut Vec<u64>,
) {
    if cached.len() == seen.len() {
        return;
    }
    stale_ids.clear();
    for &id in cached.keys() {
        if !seen.contains(&id) {
            stale_ids.push(id);
        }
    }
    for id in stale_ids.drain(..) {
        cached.remove(&id);
        set.remove(id);
    }
}

fn upsert_collider2d(
    set: &mut ColliderSet<Vec2>,
    cached: &mut FxHashMap<u64, Collider<Vec2>>,
    collider: Collider<Vec2>,
) {
    if let Some(prev) = cached.get_mut(&collider.id) {
        if prev.shape == collider.shape
            && prev.kind == collider.kind
            && prev.layers == collider.layers
            && prev.cut == collider.cut
            && prev.push == collider.push
        {
            if prev.position != collider.position {
                set.set_position(collider.id, collider.position);
            }
            if prev.velocity != collider.velocity {
                set.set_velocity(collider.id, collider.velocity);
            }
            *prev = collider;
        } else {
            set.insert(collider);
            *prev = collider;
        }
    } else {
        set.insert(collider);
        cached.insert(collider.id, collider);
    }
}

fn prune_unseen_colliders2d(
    set: &mut ColliderSet<Vec2>,
    cached: &mut FxHashMap<u64, Collider<Vec2>>,
    seen: &FxHashSet<u64>,
    stale_ids: &mut Vec<u64>,
) {
    if cached.len() == seen.len() {
        return;
    }
    stale_ids.clear();
    for &id in cached.keys() {
        if !seen.contains(&id) {
            stale_ids.push(id);
        }
    }
    for id in stale_ids.drain(..) {
        cached.remove(&id);
        set.remove(id);
    }
}

/// Convert a normalized `WorldTransform3d` + `Collider3d` into an `sgl_physics::Collider<Vec3>`.
#[must_use]
pub fn build_sgl_collider3d(id: u64, wt: &WorldTransform3d, col: &Collider3d) -> Collider<Vec3> {
    let scale = wt.scale.abs();
    let pos = wt.local_position + wt.rotation * (col.offset * scale);
    let shape = match col.shape_kind {
        1 => Shape::Ball {
            radius: col.radius * scale.max_element(),
        },
        2 => Shape::Capsule {
            half_axis: wt.rotation * (Vec3::Y * (col.half_height * scale.y)),
            radius: col.radius * scale.x.max(scale.z),
        },
        _ => {
            let half = col.half_extents * scale;
            if col.has_cut || wt.rotation.angle_between(Quat::IDENTITY) < 1e-4 {
                Shape::Box { half }
            } else {
                let corners = [
                    Vec3::new(-half.x, -half.y, -half.z),
                    Vec3::new(half.x, -half.y, -half.z),
                    Vec3::new(half.x, half.y, -half.z),
                    Vec3::new(-half.x, half.y, -half.z),
                    Vec3::new(-half.x, -half.y, half.z),
                    Vec3::new(half.x, -half.y, half.z),
                    Vec3::new(half.x, half.y, half.z),
                    Vec3::new(-half.x, half.y, half.z),
                ];
                Shape::Convex(Convex::hull(&corners, wt.rotation))
            }
        }
    };

    let mut out = Collider::new(id, shape, pos)
        .with_kind(if col.is_sensor {
            ColliderKind::Sensor
        } else {
            ColliderKind::Solid
        })
        .with_layers(col.layers);

    if col.has_cut
        && matches!(out.shape, Shape::Box { .. })
        && col.cut_normal.length_squared() > 0.0
    {
        out = out.with_cut(Cut::new(col.cut_normal, col.cut_offset));
    }
    out
}
