//! Pre-tick pose capture and chunk-relative presentation interpolation (`REN-3`, `ARCH-4`).

use glam::{Quat, Vec2, Vec3};
use mycelium_api::{Component, Transform2d, WorldHost, WorldPos3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityFlags, EntityId};

/// Default spatial jump threshold (metres) above which 3D interpolation snaps cleanly instead of lerping.
pub const DEFAULT_TELEPORT_THRESHOLD_3D: f32 = 32.0;

/// Pre-tick 3D pose stored in [`PrevTransformCache`] for render-frame interpolation (`REN-3`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PrevPose3d {
    pub chunk: ChunkCoord,
    pub local_position: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub tick: u64,
}

/// Pre-tick 2D pose stored in [`PrevTransformCache`] for render-frame interpolation (`REN-3`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PrevPose2d {
    pub position: Vec2,
    pub rotation: f32,
    pub scale: Vec2,
    pub tick: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct SlotEntry3d {
    generation: u32,
    epoch: u64,
    pose: PrevPose3d,
}

#[derive(Clone, Copy, Debug, Default)]
struct SlotEntry2d {
    generation: u32,
    epoch: u64,
    pose: PrevPose2d,
}

/// Dense slot-indexed cache capturing pre-tick poses of moving (`!EntityFlags::STATIC`)
/// 3D and 2D entities (both authoritative and client-local `LOCAL_SLOT_BIT`) with zero
/// steady-state heap allocations (`REN-3`, `ARCH-4`, `NET-9`).
#[derive(Clone, Debug)]
pub struct PrevTransformCache {
    entries_3d: Vec<SlotEntry3d>,
    entries_2d: Vec<SlotEntry2d>,
    local_entries_3d: Vec<SlotEntry3d>,
    local_entries_2d: Vec<SlotEntry2d>,
    capture_epoch: u64,
    pub teleport_threshold: f32,
    pub teleport_threshold_2d: f32,
}

impl Default for PrevTransformCache {
    fn default() -> Self {
        Self {
            entries_3d: Vec::new(),
            entries_2d: Vec::new(),
            local_entries_3d: Vec::new(),
            local_entries_2d: Vec::new(),
            capture_epoch: 0,
            teleport_threshold: DEFAULT_TELEPORT_THRESHOLD_3D,
            teleport_threshold_2d: f32::INFINITY,
        }
    }
}

impl PrevTransformCache {
    #[must_use]
    pub fn new(teleport_threshold: f32) -> Self {
        Self {
            teleport_threshold,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_teleport_threshold(mut self, threshold: f32) -> Self {
        self.teleport_threshold = threshold;
        self
    }

    pub fn set_teleport_threshold(&mut self, threshold: f32) {
        self.teleport_threshold = threshold;
    }

    pub fn set_teleport_threshold_2d(&mut self, threshold: f32) {
        self.teleport_threshold_2d = threshold;
    }

    /// Pre-allocate slot capacity for at least `total_slots` authoritative entities.
    pub fn reserve_slots(&mut self, total_slots: usize) {
        if self.entries_3d.len() < total_slots {
            self.entries_3d.resize(total_slots, SlotEntry3d::default());
        }
        if self.entries_2d.len() < total_slots {
            self.entries_2d.resize(total_slots, SlotEntry2d::default());
        }
    }

    /// Pre-allocate slot capacity for at least `local_total_slots` client-local (`LOCAL_SLOT_BIT`) entities.
    pub fn reserve_local_slots(&mut self, local_total_slots: usize) {
        if self.local_entries_3d.len() < local_total_slots {
            self.local_entries_3d
                .resize(local_total_slots, SlotEntry3d::default());
        }
        if self.local_entries_2d.len() < local_total_slots {
            self.local_entries_2d
                .resize(local_total_slots, SlotEntry2d::default());
        }
    }

    pub fn clear(&mut self) {
        self.capture_epoch = self.capture_epoch.wrapping_add(1);
        for entry in &mut self.entries_3d {
            entry.generation = 0;
        }
        for entry in &mut self.entries_2d {
            entry.generation = 0;
        }
        for entry in &mut self.local_entries_3d {
            entry.generation = 0;
        }
        for entry in &mut self.local_entries_2d {
            entry.generation = 0;
        }
    }

    /// Capture pre-tick poses of all moving (`!EntityFlags::STATIC`) 3D and 2D entities.
    ///
    /// Performs zero heap allocations once slot tables reach the world's high-water slot count.
    pub fn capture_pre_tick(&mut self, world: &World) {
        let total_slots = world.entities().total_slots() as usize;
        let local_total_slots = world.entities().local_total_slots() as usize;
        self.reserve_slots(total_slots);
        self.reserve_local_slots(local_total_slots);
        self.capture_epoch = self.capture_epoch.wrapping_add(1);
        let epoch = self.capture_epoch;
        let tick = world.tick();

        if let Some(wt_id) = resolve_component_id::<WorldTransform3d>(world) {
            let sz = core::mem::size_of::<WorldTransform3d>();
            let entities = world.entities();
            let entries = &mut self.entries_3d;
            let local_entries = &mut self.local_entries_3d;
            WorldHost::for_each_read_pages(world, &[wt_id], &[], &mut |ids, cols| {
                let col = cols[0];
                for (i, &eid) in ids.iter().enumerate() {
                    let Some(slot) = entities.get(eid) else {
                        continue;
                    };
                    if slot.flags.contains(EntityFlags::STATIC) {
                        continue;
                    }
                    let wt = WorldTransform3d::read_component_bytes(&col[i * sz..(i + 1) * sz]);
                    let s_idx = eid.table_slot() as usize;
                    let target = if eid.is_local() {
                        &mut *local_entries
                    } else {
                        &mut *entries
                    };
                    if s_idx < target.len() {
                        target[s_idx] = SlotEntry3d {
                            generation: eid.generation(),
                            epoch,
                            pose: PrevPose3d {
                                chunk: wt.chunk,
                                local_position: wt.local_position,
                                rotation: wt.rotation,
                                scale: wt.scale,
                                tick,
                            },
                        };
                    }
                }
            });
        }

        if let Some(t2_id) = resolve_component_id::<Transform2d>(world) {
            let sz = core::mem::size_of::<Transform2d>();
            let entities = world.entities();
            let entries = &mut self.entries_2d;
            let local_entries = &mut self.local_entries_2d;
            WorldHost::for_each_read_pages(world, &[t2_id], &[], &mut |ids, cols| {
                let col = cols[0];
                for (i, &eid) in ids.iter().enumerate() {
                    let Some(slot) = entities.get(eid) else {
                        continue;
                    };
                    if slot.flags.contains(EntityFlags::STATIC) {
                        continue;
                    }
                    let t2 = Transform2d::read_component_bytes(&col[i * sz..(i + 1) * sz]);
                    let s_idx = eid.table_slot() as usize;
                    let target = if eid.is_local() {
                        &mut *local_entries
                    } else {
                        &mut *entries
                    };
                    if s_idx < target.len() {
                        target[s_idx] = SlotEntry2d {
                            generation: eid.generation(),
                            epoch,
                            pose: PrevPose2d {
                                position: t2.position,
                                rotation: t2.rotation,
                                scale: t2.scale,
                                tick,
                            },
                        };
                    }
                }
            });
        }
    }

    /// Manually record a pre-tick 3D pose for `entity` in the current capture epoch.
    pub fn record_prev_pose_3d(&mut self, entity: EntityId, pose: PrevPose3d) {
        let s_idx = entity.table_slot() as usize;
        let entries = if entity.is_local() {
            &mut self.local_entries_3d
        } else {
            &mut self.entries_3d
        };
        if entries.len() <= s_idx {
            entries.resize(s_idx + 1, SlotEntry3d::default());
        }
        entries[s_idx] = SlotEntry3d {
            generation: entity.generation(),
            epoch: self.capture_epoch,
            pose,
        };
    }

    /// Manually record a pre-tick 2D pose for `entity` in the current capture epoch.
    pub fn record_prev_pose_2d(&mut self, entity: EntityId, pose: PrevPose2d) {
        let s_idx = entity.table_slot() as usize;
        let entries = if entity.is_local() {
            &mut self.local_entries_2d
        } else {
            &mut self.entries_2d
        };
        if entries.len() <= s_idx {
            entries.resize(s_idx + 1, SlotEntry2d::default());
        }
        entries[s_idx] = SlotEntry2d {
            generation: entity.generation(),
            epoch: self.capture_epoch,
            pose,
        };
    }

    /// Fetch the cached pre-tick 3D pose for `entity` if generation and capture epoch match.
    #[must_use]
    pub fn prev_pose_3d(&self, entity: EntityId) -> Option<&PrevPose3d> {
        let entries = if entity.is_local() {
            &self.local_entries_3d
        } else {
            &self.entries_3d
        };
        let entry = entries.get(entity.table_slot() as usize)?;
        (entry.generation == entity.generation() && entry.epoch == self.capture_epoch)
            .then_some(&entry.pose)
    }

    /// Fetch the cached pre-tick 2D pose for `entity` if generation and capture epoch match.
    #[must_use]
    pub fn prev_pose_2d(&self, entity: EntityId) -> Option<&PrevPose2d> {
        let entries = if entity.is_local() {
            &self.local_entries_2d
        } else {
            &self.entries_2d
        };
        let entry = entries.get(entity.table_slot() as usize)?;
        (entry.generation == entity.generation() && entry.epoch == self.capture_epoch)
            .then_some(&entry.pose)
    }

    /// Interpolate `entity`'s 3D world transform between its cached pre-tick pose and `current` (`REN-3`).
    ///
    /// Performs linear interpolation in chunk-relative float space (accurate at arbitrary world
    /// coordinates) and shortest-arc quaternion `slerp`. Snaps cleanly to `current` when `entity`
    /// has no valid pre-tick entry, its generation changed, or its displacement exceeds
    /// `teleport_threshold`.
    #[must_use]
    pub fn interpolated_world_transform3d(
        &self,
        entity: EntityId,
        current: &WorldTransform3d,
        chunk_size: f32,
        alpha: f32,
    ) -> (ChunkCoord, Vec3, Quat, Vec3) {
        let alpha = alpha.clamp(0.0, 1.0);
        let Some(prev) = self.prev_pose_3d(entity) else {
            return (
                current.chunk,
                current.local_position,
                current.rotation,
                current.scale,
            );
        };

        let prev_rel = (prev.chunk.to_ivec3() - current.chunk.to_ivec3()).as_vec3() * chunk_size
            + prev.local_position;
        let delta = current.local_position - prev_rel;
        if !delta.is_finite()
            || (self.teleport_threshold > 0.0
                && self.teleport_threshold.is_finite()
                && delta.length_squared() > self.teleport_threshold * self.teleport_threshold)
        {
            return (
                current.chunk,
                current.local_position,
                current.rotation,
                current.scale,
            );
        }

        if alpha <= 0.0 {
            return (prev.chunk, prev.local_position, prev.rotation, prev.scale);
        }
        if alpha >= 1.0 {
            return (
                current.chunk,
                current.local_position,
                current.rotation,
                current.scale,
            );
        }

        let interp_local = prev_rel + delta * alpha;
        let pos =
            WorldPos3d::from_chunk_and_local_normalized(current.chunk, interp_local, chunk_size);
        let rot = prev
            .rotation
            .normalize()
            .slerp(current.rotation.normalize(), alpha);
        let scale = prev.scale.lerp(current.scale, alpha);
        (pos.chunk, pos.local, rot, scale)
    }

    /// Interpolate `entity`'s 2D transform between its cached pre-tick pose and `current` (`REN-3`).
    #[must_use]
    pub fn interpolated_transform2d(
        &self,
        entity: EntityId,
        current: &Transform2d,
        alpha: f32,
    ) -> (Vec2, f32, Vec2) {
        let alpha = alpha.clamp(0.0, 1.0);
        let Some(prev) = self.prev_pose_2d(entity) else {
            return (current.position, current.rotation, current.scale);
        };

        let delta = current.position - prev.position;
        if !delta.is_finite()
            || (self.teleport_threshold_2d > 0.0
                && self.teleport_threshold_2d.is_finite()
                && delta.length_squared() > self.teleport_threshold_2d * self.teleport_threshold_2d)
        {
            return (current.position, current.rotation, current.scale);
        }

        if alpha <= 0.0 {
            return (prev.position, prev.rotation, prev.scale);
        }
        if alpha >= 1.0 {
            return (current.position, current.rotation, current.scale);
        }

        let pos = prev.position + delta * alpha;
        let rot = prev.rotation + shortest_angle_diff(prev.rotation, current.rotation) * alpha;
        let scale = prev.scale.lerp(current.scale, alpha);
        (pos, rot, scale)
    }
}

#[inline]
fn shortest_angle_diff(from: f32, to: f32) -> f32 {
    let two_pi = core::f32::consts::TAU;
    let mut diff = (to - from) % two_pi;
    if diff > core::f32::consts::PI {
        diff -= two_pi;
    } else if diff < -core::f32::consts::PI {
        diff += two_pi;
    }
    diff
}

#[inline]
pub(crate) fn resolve_component_id<C: Component>(world: &World) -> Option<ComponentId> {
    let cached = C::cached_id();
    if cached != ComponentId::UNBOUND {
        Some(cached)
    } else {
        let found = world.components().id_by_slug(C::SCHEMA.slug)?;
        C::bind_id(found);
        Some(found)
    }
}
