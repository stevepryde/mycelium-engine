//! Chunk-partitioned `sgl-physics` collision worlds, zero-allocation stack
//! `RegionPhysicsWorld`, and `SpatialQueryBackend` helpers (`PHYS-1`..`PHYS-5`).

use std::sync::Arc;

use glam::{Quat, Vec2, Vec3};
use mycelium_api::Component;
use mycelium_api::builtins::{Collider3d, Mover2d, Transform2d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId};
use rustc_hash::FxHashMap;
use sgl_physics::{
    Collider, ColliderKind, ColliderSet, Convex, Cut, HeightField, Shape, TriangleSet, Unanswered,
    World as PhysicsWorld,
};

/// Maximum number of chunks assembled on the stack for a single `RegionPhysicsWorld` query (`PHYS-3`).
pub const MAX_REGION_CHUNKS: usize = 64;

/// Broadphase cell size (metres) inside each chunk's `ColliderSet` (`PHYS-2`).
pub const COLLIDER_CELL_SIZE: f32 = 4.0;

/// Per-chunk static collision geometry stored in chunk-local `[0, chunk_size)` coordinates (`PHYS-2`).
#[derive(Clone, Debug)]
pub struct ChunkPhysicsData {
    pub chunk: ChunkCoord,
    pub chunk_size: f32,
    pub terrain_field: Option<Arc<HeightField>>,
    pub static_mesh: Option<Arc<TriangleSet>>,
    pub static_colliders: ColliderSet<Vec3>,
    pub sensor_colliders: ColliderSet<Vec3>,
    pub collider_owners: FxHashMap<u64, (Option<EntityId>, LineageId)>,
}

impl ChunkPhysicsData {
    #[must_use]
    pub fn new(chunk: ChunkCoord, chunk_size: f32) -> Self {
        Self {
            chunk,
            chunk_size,
            terrain_field: None,
            static_mesh: None,
            static_colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            sensor_colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            collider_owners: FxHashMap::default(),
        }
    }

    /// Insert a static collider (or sensor) in chunk-local coordinates and record its provenance.
    pub fn insert_static_collider(
        &mut self,
        collider: Collider<Vec3>,
        entity: Option<EntityId>,
        lineage: LineageId,
    ) {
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
        self.collider_owners.get(&collider_id).copied()
    }
}

impl PhysicsWorld<Vec3> for ChunkPhysicsData {
    fn colliders_near(
        &self,
        min: Vec3,
        max: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        if let Some(hf) = &self.terrain_field {
            hf.colliders_near(min, max, visit)?;
        }
        if let Some(mesh) = &self.static_mesh {
            mesh.colliders_near(min, max, visit)?;
        }
        self.static_colliders.colliders_near(min, max, visit)?;
        self.sensor_colliders.colliders_near(min, max, visit)
    }

    fn colliders_along(
        &self,
        min: Vec3,
        max: Vec3,
        motion: Vec3,
        visit: &mut dyn FnMut(&Collider<Vec3>),
    ) -> Result<(), Unanswered> {
        if let Some(hf) = &self.terrain_field {
            hf.colliders_along(min, max, motion, visit)?;
        }
        if let Some(mesh) = &self.static_mesh {
            mesh.colliders_along(min, max, motion, visit)?;
        }
        self.static_colliders
            .colliders_along(min, max, motion, visit)?;
        self.sensor_colliders
            .colliders_along(min, max, motion, visit)
    }
}

/// Per-chunk dynamic colliders in chunk-local coordinates (`PHYS-2`).
#[derive(Clone, Debug)]
pub struct DynamicChunkBucket {
    pub colliders: ColliderSet<Vec3>,
    pub sensors: ColliderSet<Vec3>,
    pub owners: FxHashMap<u64, (EntityId, LineageId)>,
}

impl Default for DynamicChunkBucket {
    fn default() -> Self {
        Self {
            colliders: ColliderSet::new(COLLIDER_CELL_SIZE),
            sensors: ColliderSet::new(COLLIDER_CELL_SIZE),
            owners: FxHashMap::default(),
        }
    }
}

/// One chunk slice inside [`RegionPhysicsWorld`] translated relative to `base_chunk`.
#[derive(Clone, Copy)]
pub struct RegionChunkEntry<'a> {
    pub chunk: ChunkCoord,
    pub static_data: Option<&'a ChunkPhysicsData>,
    pub dynamic_bucket: Option<&'a DynamicChunkBucket>,
    pub offset: Vec3,
}

/// Zero-allocation stack composite `sgl_physics::World<Vec3>` spanning nearby chunks in
/// `base_chunk`-local coordinates (`PHYS-3`).
pub struct RegionPhysicsWorld<'a> {
    entries: [Option<RegionChunkEntry<'a>>; MAX_REGION_CHUNKS],
    len: usize,
    ignore_id: u64,
    sensors_only: bool,
}

impl<'a> RegionPhysicsWorld<'a> {
    #[must_use]
    pub fn new(ignore_id: u64) -> Self {
        Self {
            entries: [None; MAX_REGION_CHUNKS],
            len: 0,
            ignore_id,
            sensors_only: false,
        }
    }

    #[must_use]
    pub fn with_sensors_only(mut self, sensors_only: bool) -> Self {
        self.sensors_only = sensors_only;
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
        for entry in self.entries[..self.len].iter().flatten() {
            let local_min = min - entry.offset;
            let local_max = max - entry.offset;
            let mut translate = |c: &Collider<Vec3>| {
                if ignore_id != 0 && c.id == ignore_id {
                    return;
                }
                let mut shifted = *c;
                shifted.position += entry.offset;
                visit(&shifted);
            };
            if self.sensors_only {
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
            } else {
                if let Some(s) = entry.static_data {
                    s.colliders_near(local_min, local_max, &mut translate)?;
                }
                if let Some(d) = entry.dynamic_bucket {
                    d.colliders
                        .colliders_near(local_min, local_max, &mut translate)?;
                    d.sensors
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
        for entry in self.entries[..self.len].iter().flatten() {
            let local_min = min - entry.offset;
            let local_max = max - entry.offset;
            let mut translate = |c: &Collider<Vec3>| {
                if ignore_id != 0 && c.id == ignore_id {
                    return;
                }
                let mut shifted = *c;
                shifted.position += entry.offset;
                visit(&shifted);
            };
            if self.sensors_only {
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
            } else {
                if let Some(s) = entry.static_data {
                    s.colliders_along(local_min, local_max, motion, &mut translate)?;
                }
                if let Some(d) = entry.dynamic_bucket {
                    d.colliders
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                    d.sensors
                        .colliders_along(local_min, local_max, motion, &mut translate)?;
                }
            }
        }
        Ok(())
    }
}

/// Partitioned 3D static + dynamic physics storage and 2D physics world (`PHYS-1`..`PHYS-5`).
#[derive(Clone, Debug)]
pub struct PhysicsPartition {
    pub chunk_size: f32,
    pub static_chunks: FxHashMap<ChunkCoord, ChunkPhysicsData>,
    pub dynamic_3d: FxHashMap<ChunkCoord, DynamicChunkBucket>,
    pub static_ecs_3d: FxHashMap<ChunkCoord, DynamicChunkBucket>,
    pub world_2d: ColliderSet<Vec2>,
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
            wt3_id: None,
            col3_id: None,
            t2_id: None,
            mov2_id: None,
        }
    }

    pub fn insert_chunk(&mut self, data: ChunkPhysicsData) {
        self.static_chunks.insert(data.chunk, data);
    }

    pub fn remove_chunk(&mut self, chunk: ChunkCoord) {
        self.static_chunks.remove(&chunk);
    }

    /// Synchronize dynamic (and ECS-spawned static) `Collider3d` and 2D `Mover2d` colliders from `world`.
    pub fn sync_from_world(&mut self, world: &World) {
        for b in self.dynamic_3d.values_mut() {
            b.colliders.clear();
            b.sensors.clear();
            b.owners.clear();
        }
        for b in self.static_ecs_3d.values_mut() {
            b.colliders.clear();
            b.sensors.clear();
            b.owners.clear();
        }
        self.world_2d.clear();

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
                        let is_static = slot.is_some_and(|s| s.flags.contains(EntityFlags::STATIC));
                        let lineage = slot.map_or(LineageId::DYNAMIC, |s| s.lineage);
                        let collider = build_sgl_collider3d(entity.raw(), &wt, &col);
                        let bucket_map = if is_static {
                            &mut self.static_ecs_3d
                        } else {
                            &mut self.dynamic_3d
                        };
                        let bucket = bucket_map.entry(wt.chunk).or_default();
                        bucket.owners.insert(entity.raw(), (entity, lineage));
                        if collider.kind == ColliderKind::Sensor {
                            bucket.sensors.insert(collider);
                        } else {
                            bucket.colliders.insert(collider);
                        }
                    }
                }
            }
        }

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
                        self.world_2d.insert(
                            Collider::new(entity.raw(), shape, t2.position)
                                .with_layers(m2.collision_mask),
                        );
                    }
                }
            }
        }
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
