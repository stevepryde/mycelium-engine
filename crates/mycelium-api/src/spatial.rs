//! Shared chunked spatial types, GPU-free chunk visual mesh payloads, and `SpatialQueryBackend` /
//! `NavQueryBackend` traits (`WORLD-1`, `PHYS-3`..`PHYS-5`, `NAV-1`..`NAV-3`).

use glam::{Vec2, Vec3};
use mycelium_schema::{AssetId, ChunkCoord, EntityId, LineageId};
use serde::{Deserialize, Serialize};
use sgl_physics::{Contacts, MoverState, Unanswered};

use crate::builtins::{Mover2d, Mover3d};
use crate::module::RayHit3d;

/// Default collision layer bit for static world terrain, chunk meshes, and solid props (`Collider3d::default().layers == 1`).
pub const LAYER_WORLD_SOLID: u32 = 1 << 0;
/// Default collision layer bit for character movers and actor hitboxes.
pub const LAYER_ACTOR: u32 = 1 << 1;
/// Selective barrier layer (e.g. grates/windows that block shots or movers independently of `LAYER_WORLD_SOLID`).
pub const LAYER_WINDOW_BLOCK_SHOT: u32 = 1 << 2;
/// Trigger, pickup, and sensor volumes.
pub const LAYER_SENSOR: u32 = 1 << 3;
/// Mask matching all 32 collision layers.
pub const LAYER_ALL: u32 = u32::MAX;

/// Canonical 3D position in chunked large-world space (`(ChunkCoord, LocalPos)`, `WORLD-1`, `D-15`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldPos3d {
    pub chunk: ChunkCoord,
    pub local: Vec3,
}

impl WorldPos3d {
    #[must_use]
    pub const fn new(chunk: ChunkCoord, local: Vec3) -> Self {
        Self { chunk, local }
    }

    #[must_use]
    pub fn from_chunk_and_local_normalized(
        chunk: ChunkCoord,
        local: Vec3,
        chunk_size: f32,
    ) -> Self {
        let mut p = Self { chunk, local };
        p.normalize(chunk_size);
        p
    }

    /// Normalize `local` into `[0.0, chunk_size)` while updating `chunk`.
    pub fn normalize(&mut self, chunk_size: f32) {
        if chunk_size <= 0.0 || !self.local.is_finite() {
            return;
        }
        let inv = 1.0 / chunk_size;
        let dx = (self.local.x * inv).floor() as i32;
        let dy = (self.local.y * inv).floor() as i32;
        let dz = (self.local.z * inv).floor() as i32;
        if dx != 0 || dy != 0 || dz != 0 {
            self.chunk.x = self.chunk.x.saturating_add(dx);
            self.chunk.y = self.chunk.y.saturating_add(dy);
            self.chunk.z = self.chunk.z.saturating_add(dz);
            self.local -= Vec3::new(dx as f32, dy as f32, dz as f32) * chunk_size;
        }
    }

    /// Exact offset from `reference_chunk` in metres (`(self.chunk - reference_chunk) * chunk_size + self.local`).
    #[must_use]
    pub fn relative_to(self, reference_chunk: ChunkCoord, chunk_size: f32) -> Vec3 {
        let dc = self.chunk.to_ivec3() - reference_chunk.to_ivec3();
        dc.as_vec3() * chunk_size + self.local
    }

    /// Displacement vector `other - self` in metres without catastrophic cancellation (`WORLD-1`).
    #[must_use]
    pub fn delta_to(self, other: Self, chunk_size: f32) -> Vec3 {
        let dc = other.chunk.to_ivec3() - self.chunk.to_ivec3();
        dc.as_vec3() * chunk_size + (other.local - self.local)
    }

    /// Squared Euclidean distance to `other` in metres.
    #[must_use]
    pub fn distance_squared_to(self, other: Self, chunk_size: f32) -> f32 {
        self.delta_to(other, chunk_size).length_squared()
    }

    /// Return `self + offset_metres`, normalized into `[0.0, chunk_size)`.
    #[must_use]
    pub fn add_offset(mut self, offset_metres: Vec3, chunk_size: f32) -> Self {
        self.local += offset_metres;
        self.normalize(chunk_size);
        self
    }
}

/// Parameter profile for tiled NavMesh extraction and agent pathfinding (`NAV-1`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NavAgentProfile {
    pub id: u32,
    pub radius: f32,
    pub height: f32,
    pub step_height: f32,
    pub normal_threshold: f32,
}

impl Default for NavAgentProfile {
    fn default() -> Self {
        Self {
            id: 0,
            radius: 0.4,
            height: 1.8,
            step_height: 0.35,
            normal_threshold: 0.7,
        }
    }
}

/// Summary of walkable NavMesh connectivity across a queried chunk region (`NAV-3`, `AGT-8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavIslandSummary {
    pub island_count: usize,
    pub total_polygons: usize,
    pub largest_island_polygons: usize,
    pub disconnected_polygons: usize,
}

/// Result of a 3D swept sphere cast (`PHYS-3`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SphereCastHit3d {
    pub entity: Option<EntityId>,
    pub collider_id: u64,
    /// Fraction of requested sweep travelled in `[0.0, 1.0]`.
    pub toi: f32,
    /// Distance travelled by the sphere center before contact (`max_dist * toi`), in metres.
    pub distance: f32,
    /// Normalized sphere center at contact (`origin + dir * distance`, `D-15`).
    pub center: WorldPos3d,
    /// Normalized surface contact point (`center - normal * radius`, `D-15`).
    pub point: WorldPos3d,
    /// Unit surface normal pointing from the hit collider toward the swept sphere.
    pub normal: Vec3,
    pub lineage: LineageId,
}

/// One collider overlapping a queried 3D sphere (`PHYS-3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlapHit3d {
    pub entity: Option<EntityId>,
    pub collider_id: u64,
    pub is_sensor: bool,
    pub lineage: LineageId,
}

impl Default for OverlapHit3d {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl OverlapHit3d {
    pub const EMPTY: Self = Self {
        entity: None,
        collider_id: 0,
        is_sensor: false,
        lineage: LineageId::DYNAMIC,
    };
}

/// Result of a `ground_under3d` downward support probe (`PHYS-3`, `AGT-8`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroundHit3d {
    pub entity: Option<EntityId>,
    pub distance: f32,
    pub point: WorldPos3d,
    pub normal: Vec3,
    pub collider_id: u64,
    /// Surface material ID (`TerrainSample::material_id` on `HeightField` terrain, `0` otherwise).
    pub material_id: u16,
    pub lineage: LineageId,
}

/// GPU-free chunk visual mesh buffer produced by `mycelium-world` workers and packed into
/// `sgl_3d::PreparedModel` by `mycelium-render` (`PG-1`, `REN-4`, `ARCH-8`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChunkVisualMesh {
    pub chunk: ChunkCoord,
    pub generation: u64,
    pub lineage: LineageId,
    pub material_key: AssetId,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub colors: Vec<[u8; 4]>,
    pub indices: Vec<u32>,
    pub base_color: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub uv_scale: [f32; 2],
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub alpha_masked: bool,
    pub emits_into_gi: bool,
    /// Retain topology for per-instance ray positions on single-mesh procedural models.
    pub ray_displacement: bool,
}

impl Default for ChunkVisualMesh {
    fn default() -> Self {
        Self {
            chunk: ChunkCoord::ZERO,
            generation: 0,
            lineage: LineageId::DYNAMIC,
            material_key: AssetId::NONE,
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            tangents: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            emissive: [0.0, 0.0, 0.0],
            roughness: 0.85,
            metallic: 0.0,
            uv_scale: [1.0, 1.0],
            alpha_cutoff: 0.5,
            double_sided: false,
            alpha_masked: false,
            emits_into_gi: true,
            ray_displacement: false,
        }
    }
}

impl ChunkVisualMesh {
    /// Approximate CPU/GPU vertex + index byte footprint used for the `8 MiB/frame` upload throttle (`REN-4`).
    #[must_use]
    pub fn estimated_byte_size(&self) -> usize {
        self.positions.len() * 12
            + self.normals.len() * 12
            + self.uvs.len() * 8
            + self.tangents.len() * 16
            + self.colors.len() * 4
            + self.indices.len() * 4
    }
}

/// Chunk-partitioned physics query & kinematic mover interface implemented by `mycelium-world`
/// and driven deterministically by `mycelium-sim` (`PHYS-1`..`PHYS-5`).
pub trait SpatialQueryBackend {
    fn chunk_size(&self) -> f32;

    /// Step one 3D capsule/actor mover in chunk-local coordinates relative to `base_chunk` (`PHYS-3`, `PHYS-4`).
    fn step_mover3d(
        &self,
        base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered>;

    /// Step one 2D box/circle mover (`PHYS-4`).
    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered>;

    /// Hybrid 3D ray picker combining `sgl_physics::ray` (triangles/heightfields/hulls) and `ray_spans` (`PHYS-5`).
    fn pick_ray3d(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d>;

    /// Hybrid 3D ray picker ignoring `ignore_collider_id` (`0` = ignore none).
    fn pick_ray3d_ignoring(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<RayHit3d> {
        let _ = ignore_collider_id;
        self.pick_ray3d(origin, dir, max_dist, mask)
    }

    /// Swept 3D sphere cast (`sgl_physics::cast`) ignoring `ignore_collider_id` (`0` = ignore none).
    fn cast_sphere3d(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d>;

    /// Downward support query returning the nearest walkable/solid ground beneath `pos` (`PHYS-3`, `AGT-8`).
    fn ground_under3d(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d>;

    /// Zero-allocation sphere overlap writing deduplicated hits sorted by `collider_id` into `out`.
    /// Returns the number of hits written (`<= out.len()`).
    fn overlap_sphere3d_slice(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &mut [OverlapHit3d],
    ) -> usize;

    /// `Vec`-collecting convenience helper used by MCP `spatial_query` tooling (`PHYS-3`).
    fn overlap_sphere3d(&self, center: WorldPos3d, radius: f32, mask: u32, out_ids: &mut Vec<u64>);
}

/// Tiled NavMesh query interface implemented by `mycelium-world` and driven by `mycelium-sim` (`NAV-1`..`NAV-3`).
pub trait NavQueryBackend {
    /// Compute a string-pulled path from `start` to `goal` into `out_waypoints` (clearing it first).
    /// Returns `true` if a complete path reaching `goal` was found.
    fn find_path(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool;

    /// Zero-allocation path query writing string-pulled waypoints into `out_waypoints`.
    /// Returns `Some(written)` (`1 <= written <= out_waypoints.len()`) when a complete path to `goal`
    /// exists, or `None` when unreachable / `out_waypoints.is_empty()`.
    fn find_path_slice(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize>;

    /// Project `pos` onto the nearest walkable NavMesh point within `search_radius`.
    fn closest_nav_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d>;

    /// Return `true` when `start` and `goal` lie on connected walkable NavMesh polygons.
    fn is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool;

    /// Monotonically increasing NavMesh topology generation counter bumped whenever any resident
    /// NavTile is inserted, removed, or re-cut by blockers (`NAV-2`, `NAV-3`).
    fn nav_generation(&self) -> u64 {
        0
    }
}

/// No-collision / open-space fallback backend for isolated unit tests without loaded chunks.
#[derive(Clone, Copy, Debug)]
pub struct EmptySpatialNavBackend {
    pub chunk_size: f32,
}

impl Default for EmptySpatialNavBackend {
    fn default() -> Self {
        Self { chunk_size: 32.0 }
    }
}

impl SpatialQueryBackend for EmptySpatialNavBackend {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        _base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: local_pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn pick_ray3d(
        &self,
        _origin: WorldPos3d,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
    ) -> Option<RayHit3d> {
        None
    }

    fn cast_sphere3d(
        &self,
        _origin: WorldPos3d,
        _radius: f32,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
        _ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(
        &self,
        _pos: WorldPos3d,
        _radius: f32,
        _max_drop: f32,
        _mask: u32,
    ) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        _out: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
    }
}

impl NavQueryBackend for EmptySpatialNavBackend {
    fn find_path(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        out_waypoints.clear();
        out_waypoints.push(start);
        out_waypoints.push(goal);
        true
    }

    fn find_path_slice(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        if out_waypoints.is_empty() {
            return None;
        }
        out_waypoints[0] = start;
        if out_waypoints.len() >= 2 {
            out_waypoints[1] = goal;
            Some(2)
        } else {
            Some(1)
        }
    }

    fn closest_nav_point(
        &self,
        _profile_id: u32,
        pos: WorldPos3d,
        _search_radius: f32,
    ) -> Option<WorldPos3d> {
        Some(pos)
    }

    fn is_reachable(&self, _profile_id: u32, _start: WorldPos3d, _goal: WorldPos3d) -> bool {
        true
    }
}
