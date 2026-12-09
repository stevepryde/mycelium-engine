//! Zero-steady-state-allocation dirty-flagged hierarchical 3D world-pose cache (`WORLD-1`, `ARCH-4`).

use glam::{Mat4, Quat, Vec3};
use mycelium_api::builtins::{Transform3d, WorldTransform3d};
use mycelium_api::{Component, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityId};

const FLAG_DIRTY_SELF: u8 = 1 << 0;
const FLAG_DIRTY_SUBTREE: u8 = 1 << 1;
const FLAG_QUEUED_ROOT: u8 = 1 << 2;
const FLAG_HAS_WORLD_TRANSFORM: u8 = 1 << 3;
const FLAG_HAS_LOCAL_TRANSFORM: u8 = 1 << 4;

/// Cached chunk-relative world pose of a spatial 3D entity (`WORLD-1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CachedWorldPose {
    pub chunk: ChunkCoord,
    pub local_matrix: Mat4,
    pub position: WorldPos3d,
    pub rotation: Quat,
    pub scale: Vec3,
    pub generation: u32,
    pub valid: bool,
}

impl Default for CachedWorldPose {
    fn default() -> Self {
        Self {
            chunk: ChunkCoord::ZERO,
            local_matrix: Mat4::IDENTITY,
            position: WorldPos3d::default(),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            generation: 0,
            valid: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StackFrame {
    entity: EntityId,
    ref_chunk: ChunkCoord,
    parent_matrix: Mat4,
    parent_rot: Quat,
    parent_scale: Vec3,
    propagate_dirty: bool,
}

/// Dirty-flagged hierarchical 3D world transform cache (`WORLD-1`, `ARCH-4`).
///
/// Pre-allocates dense per-slot arrays and traversal scratch buffers; steady-state calls to
/// [`Self::update`] perform zero heap allocations.
#[derive(Clone, Debug)]
pub struct HierarchyTransformCache {
    poses: Vec<CachedWorldPose>,
    seen_gen: Vec<u32>,
    flags: Vec<u8>,
    parents: Vec<Option<EntityId>>,
    local_wt: Vec<WorldTransform3d>,
    local_t: Vec<Transform3d>,
    dirty_roots: Vec<EntityId>,
    stack: Vec<StackFrame>,
    last_tick: u64,
    wt3_id: Option<ComponentId>,
    t3_id: Option<ComponentId>,
    force_full_scan: bool,
}

impl Default for HierarchyTransformCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HierarchyTransformCache {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(256)
    }

    #[must_use]
    pub fn with_capacity(slot_capacity: usize) -> Self {
        Self {
            poses: vec![CachedWorldPose::default(); slot_capacity],
            seen_gen: vec![0; slot_capacity],
            flags: vec![0; slot_capacity],
            parents: vec![None; slot_capacity],
            local_wt: vec![WorldTransform3d::default(); slot_capacity],
            local_t: vec![Transform3d::default(); slot_capacity],
            dirty_roots: Vec::with_capacity(slot_capacity.min(1024)),
            stack: Vec::with_capacity(128),
            last_tick: u64::MAX,
            wt3_id: None,
            t3_id: None,
            force_full_scan: true,
        }
    }

    /// Pre-grow internal dense arrays to hold at least `slot_capacity` entity slots without allocating later.
    pub fn reserve_slots(&mut self, slot_capacity: usize) {
        if slot_capacity > self.poses.len() {
            self.poses.resize(slot_capacity, CachedWorldPose::default());
            self.seen_gen.resize(slot_capacity, 0);
            self.flags.resize(slot_capacity, 0);
            self.parents.resize(slot_capacity, None);
            self.local_wt
                .resize(slot_capacity, WorldTransform3d::default());
            self.local_t.resize(slot_capacity, Transform3d::default());
        }
    }

    /// Explicitly mark `entity` dirty so its subtree is recomputed on the next [`Self::update`].
    pub fn mark_dirty(&mut self, entity: EntityId) {
        let idx = entity.slot() as usize;
        if idx < self.flags.len() {
            self.flags[idx] |= FLAG_DIRTY_SELF;
        }
    }

    /// Force a full re-evaluation on the next [`Self::update`].
    pub fn invalidate_all(&mut self) {
        self.force_full_scan = true;
    }

    /// Look up the cached world pose for `entity`.
    #[inline]
    #[must_use]
    pub fn get(&self, entity: EntityId) -> Option<&CachedWorldPose> {
        let pose = self.poses.get(entity.slot() as usize)?;
        (pose.valid && pose.generation == entity.generation()).then_some(pose)
    }

    /// Update dirty world poses from `world` with zero steady-state heap allocations (`ARCH-4`).
    pub fn update(&mut self, world: &World, chunk_size: f32) {
        let total_slots = world.entities().total_slots() as usize;
        self.reserve_slots(total_slots);

        let wt3_id = self
            .wt3_id
            .or_else(|| world.components().id_by_slug("world_transform3d"));
        self.wt3_id = wt3_id;
        let t3_id = self
            .t3_id
            .or_else(|| world.components().id_by_slug("transform3d"));
        self.t3_id = t3_id;

        self.dirty_roots.clear();

        let current_tick = world.tick();
        let last_tick = self.last_tick;
        let full_scan = self.force_full_scan || last_tick == u64::MAX || current_tick <= last_tick;

        if let Some(cid) = wt3_id {
            self.scan_world_transforms(world, cid, last_tick, full_scan);
        }
        if let Some(cid) = t3_id {
            self.scan_local_transforms(world, cid, last_tick, full_scan);
        }

        for i in 0..self.dirty_roots.len() {
            let root = self.dirty_roots[i];
            self.recompute_subtree(world, root, chunk_size);
        }

        self.last_tick = current_tick;
        self.force_full_scan = false;
    }

    fn scan_world_transforms(
        &mut self,
        world: &World,
        cid: ComponentId,
        last_tick: u64,
        full_scan: bool,
    ) {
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
                let page_dirty = full_scan || page.dirty_ticks.get(col_idx) > last_tick;
                let bytes = &page.as_bytes()[col.offset..col.offset + col.size * page.len];
                for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                    let idx = entity.slot() as usize;
                    if self.seen_gen[idx] != entity.generation() {
                        self.flags[idx] = 0;
                        self.seen_gen[idx] = entity.generation();
                    }
                    let slot_parent = world.entities().get(entity).and_then(|s| s.parent);
                    let gen_changed =
                        !self.poses[idx].valid || self.poses[idx].generation != entity.generation();
                    let parent_changed = self.parents[idx] != slot_parent;
                    let was_marked = (self.flags[idx] & FLAG_DIRTY_SELF) != 0;

                    if page_dirty || gen_changed || parent_changed || was_marked {
                        let wt =
                            WorldTransform3d::read_component_bytes(&bytes[i * sz..(i + 1) * sz]);
                        let value_changed =
                            gen_changed || parent_changed || was_marked || self.local_wt[idx] != wt;
                        self.local_wt[idx] = wt;
                        self.parents[idx] = slot_parent;
                        self.flags[idx] |= FLAG_HAS_WORLD_TRANSFORM;
                        if value_changed {
                            self.flags[idx] |= FLAG_DIRTY_SELF;
                            self.bubble_dirty_to_root(world, entity);
                        }
                    }
                }
            }
        }
    }

    fn scan_local_transforms(
        &mut self,
        world: &World,
        cid: ComponentId,
        last_tick: u64,
        full_scan: bool,
    ) {
        let sz = core::mem::size_of::<Transform3d>();
        for arch in &world.archetypes().archetypes {
            let Some(col_idx) = arch.layout.column_index(cid) else {
                continue;
            };
            let col = &arch.layout.columns[col_idx];
            for page in &arch.pages {
                if page.len == 0 {
                    continue;
                }
                let page_dirty = full_scan || page.dirty_ticks.get(col_idx) > last_tick;
                let bytes = &page.as_bytes()[col.offset..col.offset + col.size * page.len];
                for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                    let idx = entity.slot() as usize;
                    if self.seen_gen[idx] != entity.generation() {
                        self.flags[idx] = 0;
                        self.seen_gen[idx] = entity.generation();
                    }
                    let slot_parent = world.entities().get(entity).and_then(|s| s.parent);
                    let gen_changed =
                        !self.poses[idx].valid || self.poses[idx].generation != entity.generation();
                    let parent_changed = self.parents[idx] != slot_parent;
                    let was_marked = (self.flags[idx] & FLAG_DIRTY_SELF) != 0;

                    if page_dirty || gen_changed || parent_changed || was_marked {
                        let lt = Transform3d::read_component_bytes(&bytes[i * sz..(i + 1) * sz]);
                        let value_changed =
                            gen_changed || parent_changed || was_marked || self.local_t[idx] != lt;
                        self.local_t[idx] = lt;
                        self.parents[idx] = slot_parent;
                        self.flags[idx] |= FLAG_HAS_LOCAL_TRANSFORM;
                        if value_changed {
                            self.flags[idx] |= FLAG_DIRTY_SELF;
                            self.bubble_dirty_to_root(world, entity);
                        }
                    }
                }
            }
        }
    }

    fn bubble_dirty_to_root(&mut self, world: &World, start: EntityId) {
        let mut cur = Some(start);
        while let Some(ent) = cur {
            let idx = ent.slot() as usize;
            if idx >= self.flags.len() {
                break;
            }
            self.flags[idx] |= FLAG_DIRTY_SUBTREE;
            let parent = world.entities().get(ent).and_then(|s| s.parent);
            if parent.is_none() {
                if (self.flags[idx] & FLAG_QUEUED_ROOT) == 0 {
                    self.flags[idx] |= FLAG_QUEUED_ROOT;
                    self.dirty_roots.push(ent);
                }
                break;
            }
            cur = parent;
        }
    }

    fn recompute_subtree(&mut self, world: &World, root: EntityId, chunk_size: f32) {
        let root_idx = root.slot() as usize;
        if (self.flags[root_idx] & FLAG_HAS_WORLD_TRANSFORM) == 0 {
            self.flags[root_idx] &= !(FLAG_DIRTY_SELF | FLAG_DIRTY_SUBTREE | FLAG_QUEUED_ROOT);
            return;
        }

        let wt = self.local_wt[root_idx];
        let root_pos =
            WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, chunk_size);
        let root_mat = Mat4::from_scale_rotation_translation(wt.scale, wt.rotation, root_pos.local);
        let root_dirty =
            (self.flags[root_idx] & FLAG_DIRTY_SELF) != 0 || !self.poses[root_idx].valid;

        if root_dirty {
            self.poses[root_idx] = CachedWorldPose {
                chunk: root_pos.chunk,
                local_matrix: root_mat,
                position: root_pos,
                rotation: wt.rotation,
                scale: wt.scale,
                generation: root.generation(),
                valid: true,
            };
        }
        self.flags[root_idx] &= !(FLAG_DIRTY_SELF | FLAG_DIRTY_SUBTREE | FLAG_QUEUED_ROOT);

        self.stack.clear();
        self.stack.push(StackFrame {
            entity: root,
            ref_chunk: root_pos.chunk,
            parent_matrix: root_mat,
            parent_rot: wt.rotation,
            parent_scale: wt.scale,
            propagate_dirty: root_dirty,
        });

        while let Some(frame) = self.stack.pop() {
            let mut child_opt = world
                .entities()
                .get(frame.entity)
                .and_then(|s| s.first_child);
            while let Some(child) = child_opt {
                let c_idx = child.slot() as usize;
                let next_sibling = world.entities().get(child).and_then(|s| s.next_sibling);
                if c_idx >= self.flags.len() {
                    child_opt = next_sibling;
                    continue;
                }

                let has_local = (self.flags[c_idx] & FLAG_HAS_LOCAL_TRANSFORM) != 0;
                let has_wt = (self.flags[c_idx] & FLAG_HAS_WORLD_TRANSFORM) != 0;
                let self_dirty =
                    (self.flags[c_idx] & FLAG_DIRTY_SELF) != 0 || !self.poses[c_idx].valid;
                let subtree_dirty = (self.flags[c_idx] & FLAG_DIRTY_SUBTREE) != 0;
                let must_recompute = frame.propagate_dirty || self_dirty;

                if has_local {
                    let lt = self.local_t[c_idx];
                    let (c_chunk, c_mat, c_rot, c_scale) = if must_recompute {
                        let mat_in_ref = frame.parent_matrix * lt.to_mat4();
                        let trans_in_ref = mat_in_ref.w_axis.truncate();
                        let pos = WorldPos3d::from_chunk_and_local_normalized(
                            frame.ref_chunk,
                            trans_in_ref,
                            chunk_size,
                        );
                        let mut normalized_mat = mat_in_ref;
                        normalized_mat.w_axis = pos.local.extend(1.0);
                        let rot = frame.parent_rot * lt.rotation;
                        let scale = frame.parent_scale * lt.scale;
                        self.poses[c_idx] = CachedWorldPose {
                            chunk: pos.chunk,
                            local_matrix: normalized_mat,
                            position: pos,
                            rotation: rot,
                            scale,
                            generation: child.generation(),
                            valid: true,
                        };
                        (pos.chunk, normalized_mat, rot, scale)
                    } else {
                        let p = self.poses[c_idx];
                        (p.chunk, p.local_matrix, p.rotation, p.scale)
                    };

                    if must_recompute || subtree_dirty {
                        self.stack.push(StackFrame {
                            entity: child,
                            ref_chunk: c_chunk,
                            parent_matrix: c_mat,
                            parent_rot: c_rot,
                            parent_scale: c_scale,
                            propagate_dirty: must_recompute,
                        });
                    }
                } else if has_wt {
                    let cwt = self.local_wt[c_idx];
                    let pos = WorldPos3d::from_chunk_and_local_normalized(
                        cwt.chunk,
                        cwt.local_position,
                        chunk_size,
                    );
                    let mat =
                        Mat4::from_scale_rotation_translation(cwt.scale, cwt.rotation, pos.local);
                    if must_recompute {
                        self.poses[c_idx] = CachedWorldPose {
                            chunk: pos.chunk,
                            local_matrix: mat,
                            position: pos,
                            rotation: cwt.rotation,
                            scale: cwt.scale,
                            generation: child.generation(),
                            valid: true,
                        };
                    }
                    if must_recompute || subtree_dirty {
                        self.stack.push(StackFrame {
                            entity: child,
                            ref_chunk: pos.chunk,
                            parent_matrix: mat,
                            parent_rot: cwt.rotation,
                            parent_scale: cwt.scale,
                            propagate_dirty: must_recompute,
                        });
                    }
                }

                self.flags[c_idx] &= !(FLAG_DIRTY_SELF | FLAG_DIRTY_SUBTREE | FLAG_QUEUED_ROOT);
                child_opt = next_sibling;
            }
        }
    }
}
