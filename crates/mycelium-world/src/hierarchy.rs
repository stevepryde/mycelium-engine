//! Zero-steady-state-allocation dirty-flagged hierarchical 3D world-pose cache (`WORLD-1`, `ARCH-4`, `NET-9`).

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
const FLAG_SEEN_WORLD_TRANSFORM: u8 = 1 << 5;
const FLAG_SEEN_LOCAL_TRANSFORM: u8 = 1 << 6;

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
    parent_valid: bool,
}

#[derive(Clone, Debug, Default)]
struct PoseSlotBank {
    poses: Vec<CachedWorldPose>,
    seen_gen: Vec<u32>,
    flags: Vec<u8>,
    parents: Vec<Option<EntityId>>,
    local_wt: Vec<WorldTransform3d>,
    local_t: Vec<Transform3d>,
}

impl PoseSlotBank {
    fn with_capacity(slot_capacity: usize) -> Self {
        Self {
            poses: vec![CachedWorldPose::default(); slot_capacity],
            seen_gen: vec![0; slot_capacity],
            flags: vec![0; slot_capacity],
            parents: vec![None; slot_capacity],
            local_wt: vec![WorldTransform3d::default(); slot_capacity],
            local_t: vec![Transform3d::default(); slot_capacity],
        }
    }

    fn reserve(&mut self, slot_capacity: usize) {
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
}

/// Dirty-flagged hierarchical 3D world transform cache (`WORLD-1`, `ARCH-4`, `NET-9`).
///
/// Pre-allocates dense per-slot arrays for both authoritative (`!EntityId::is_local()`) and
/// client-local (`EntityId::is_local()`) entity namespaces plus traversal scratch buffers;
/// steady-state calls to [`Self::update`] perform zero heap allocations.
#[derive(Clone, Debug)]
pub struct HierarchyTransformCache {
    auth: PoseSlotBank,
    local: PoseSlotBank,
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
            auth: PoseSlotBank::with_capacity(slot_capacity),
            local: PoseSlotBank::default(),
            dirty_roots: Vec::with_capacity(slot_capacity.min(1024)),
            stack: Vec::with_capacity(128),
            last_tick: u64::MAX,
            wt3_id: None,
            t3_id: None,
            force_full_scan: true,
        }
    }

    #[inline]
    fn bank(&self, is_local: bool) -> &PoseSlotBank {
        if is_local { &self.local } else { &self.auth }
    }

    #[inline]
    fn bank_mut(&mut self, is_local: bool) -> &mut PoseSlotBank {
        if is_local {
            &mut self.local
        } else {
            &mut self.auth
        }
    }

    /// Pre-grow authoritative dense arrays to hold at least `slot_capacity` entity slots without allocating later.
    pub fn reserve_slots(&mut self, slot_capacity: usize) {
        self.auth.reserve(slot_capacity);
    }

    /// Pre-grow client-local (`LOCAL_SLOT_BIT`) dense arrays to hold at least `local_slot_capacity` slots.
    pub fn reserve_local_slots(&mut self, local_slot_capacity: usize) {
        self.local.reserve(local_slot_capacity);
    }

    /// Explicitly mark `entity` dirty so its subtree is recomputed on the next [`Self::update`].
    pub fn mark_dirty(&mut self, entity: EntityId) {
        let bank = self.bank_mut(entity.is_local());
        let idx = entity.table_slot() as usize;
        if idx < bank.flags.len() {
            bank.flags[idx] |= FLAG_DIRTY_SELF;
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
        let pose = self
            .bank(entity.is_local())
            .poses
            .get(entity.table_slot() as usize)?;
        (pose.valid && pose.generation == entity.generation()).then_some(pose)
    }

    /// Update dirty world poses from `world` with zero steady-state heap allocations (`ARCH-4`, `NET-9`).
    pub fn update(&mut self, world: &World, chunk_size: f32) {
        let total_slots = world.entities().total_slots() as usize;
        let local_total_slots = world.entities().local_total_slots() as usize;
        self.reserve_slots(total_slots);
        self.reserve_local_slots(local_total_slots);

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

        self.sweep_removed_in_bank(world, false);
        self.sweep_removed_in_bank(world, true);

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
                    let is_local = entity.is_local();
                    let idx = entity.table_slot() as usize;
                    let mut should_bubble = false;
                    {
                        let bank = self.bank_mut(is_local);
                        if idx >= bank.flags.len() {
                            continue;
                        }
                        if bank.seen_gen[idx] != entity.generation() {
                            bank.flags[idx] = 0;
                            bank.poses[idx].valid = false;
                            bank.parents[idx] = None;
                            bank.seen_gen[idx] = entity.generation();
                        }
                        let newly_added = (bank.flags[idx] & FLAG_HAS_WORLD_TRANSFORM) == 0;
                        bank.flags[idx] |= FLAG_SEEN_WORLD_TRANSFORM;

                        let slot_parent = world.entities().get(entity).and_then(|s| s.parent);
                        let gen_changed = !bank.poses[idx].valid
                            || bank.poses[idx].generation != entity.generation();
                        let parent_changed = bank.parents[idx] != slot_parent;
                        let was_marked = (bank.flags[idx] & FLAG_DIRTY_SELF) != 0;

                        if page_dirty || gen_changed || parent_changed || was_marked || newly_added
                        {
                            let wt = WorldTransform3d::read_component_bytes(
                                &bytes[i * sz..(i + 1) * sz],
                            );
                            let value_changed = gen_changed
                                || parent_changed
                                || was_marked
                                || newly_added
                                || bank.local_wt[idx] != wt;
                            bank.local_wt[idx] = wt;
                            bank.parents[idx] = slot_parent;
                            bank.flags[idx] |= FLAG_HAS_WORLD_TRANSFORM;
                            if value_changed {
                                bank.flags[idx] |= FLAG_DIRTY_SELF;
                                should_bubble = true;
                            }
                        }
                    }
                    if should_bubble {
                        self.bubble_dirty_to_root(world, entity);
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
                    let is_local = entity.is_local();
                    let idx = entity.table_slot() as usize;
                    let mut should_bubble = false;
                    {
                        let bank = self.bank_mut(is_local);
                        if idx >= bank.flags.len() {
                            continue;
                        }
                        if bank.seen_gen[idx] != entity.generation() {
                            bank.flags[idx] = 0;
                            bank.poses[idx].valid = false;
                            bank.parents[idx] = None;
                            bank.seen_gen[idx] = entity.generation();
                        }
                        let newly_added = (bank.flags[idx] & FLAG_HAS_LOCAL_TRANSFORM) == 0;
                        bank.flags[idx] |= FLAG_SEEN_LOCAL_TRANSFORM;

                        let slot_parent = world.entities().get(entity).and_then(|s| s.parent);
                        let gen_changed = !bank.poses[idx].valid
                            || bank.poses[idx].generation != entity.generation();
                        let parent_changed = bank.parents[idx] != slot_parent;
                        let was_marked = (bank.flags[idx] & FLAG_DIRTY_SELF) != 0;

                        if page_dirty || gen_changed || parent_changed || was_marked || newly_added
                        {
                            let lt =
                                Transform3d::read_component_bytes(&bytes[i * sz..(i + 1) * sz]);
                            let value_changed = gen_changed
                                || parent_changed
                                || was_marked
                                || newly_added
                                || bank.local_t[idx] != lt;
                            bank.local_t[idx] = lt;
                            bank.parents[idx] = slot_parent;
                            bank.flags[idx] |= FLAG_HAS_LOCAL_TRANSFORM;
                            if value_changed {
                                bank.flags[idx] |= FLAG_DIRTY_SELF;
                                should_bubble = true;
                            }
                        }
                    }
                    if should_bubble {
                        self.bubble_dirty_to_root(world, entity);
                    }
                }
            }
        }
    }

    fn sweep_removed_in_bank(&mut self, world: &World, is_local: bool) {
        let len = self.bank(is_local).flags.len();
        for idx in 0..len {
            let f = self.bank(is_local).flags[idx];
            if (f
                & (FLAG_HAS_WORLD_TRANSFORM
                    | FLAG_HAS_LOCAL_TRANSFORM
                    | FLAG_SEEN_WORLD_TRANSFORM
                    | FLAG_SEEN_LOCAL_TRANSFORM))
                == 0
            {
                continue;
            }
            let lost_wt =
                (f & FLAG_HAS_WORLD_TRANSFORM) != 0 && (f & FLAG_SEEN_WORLD_TRANSFORM) == 0;
            let lost_lt =
                (f & FLAG_HAS_LOCAL_TRANSFORM) != 0 && (f & FLAG_SEEN_LOCAL_TRANSFORM) == 0;

            let mut new_f = f & !(FLAG_SEEN_WORLD_TRANSFORM | FLAG_SEEN_LOCAL_TRANSFORM);
            if lost_wt {
                new_f &= !FLAG_HAS_WORLD_TRANSFORM;
            }
            if lost_lt {
                new_f &= !FLAG_HAS_LOCAL_TRANSFORM;
            }

            if !lost_wt && !lost_lt {
                self.bank_mut(is_local).flags[idx] = new_f;
                continue;
            }

            let generation = self.bank(is_local).seen_gen[idx];
            let ent_opt = if is_local {
                EntityId::new_local(idx as u32, generation)
            } else {
                EntityId::new(idx as u32, generation)
            };
            if let Some(ent) = ent_opt
                && world.entities().is_alive(ent)
            {
                new_f |= FLAG_DIRTY_SELF;
                {
                    let bank = self.bank_mut(is_local);
                    bank.flags[idx] = new_f;
                    bank.parents[idx] = world.entities().get(ent).and_then(|s| s.parent);
                }
                self.bubble_dirty_to_root(world, ent);
            } else {
                let bank = self.bank_mut(is_local);
                bank.flags[idx] = 0;
                bank.poses[idx].valid = false;
                bank.parents[idx] = None;
            }
        }
    }

    fn bubble_dirty_to_root(&mut self, world: &World, start: EntityId) {
        let mut cur = Some(start);
        while let Some(ent) = cur {
            let idx = ent.table_slot() as usize;
            let bank = self.bank_mut(ent.is_local());
            if idx >= bank.flags.len() {
                break;
            }
            bank.flags[idx] |= FLAG_DIRTY_SUBTREE;
            let parent = world.entities().get(ent).and_then(|s| s.parent);
            if parent.is_none() {
                if (bank.flags[idx] & FLAG_QUEUED_ROOT) == 0 {
                    bank.flags[idx] |= FLAG_QUEUED_ROOT;
                    self.dirty_roots.push(ent);
                }
                break;
            }
            cur = parent;
        }
    }

    fn recompute_subtree(&mut self, world: &World, root: EntityId, chunk_size: f32) {
        let root_is_local = root.is_local();
        let root_idx = root.table_slot() as usize;
        let (root_has_wt, root_wt, root_dirty, root_was_valid) = {
            let bank = self.bank_mut(root_is_local);
            if root_idx >= bank.flags.len() {
                return;
            }
            let has_wt = (bank.flags[root_idx] & FLAG_HAS_WORLD_TRANSFORM) != 0;
            let dirty =
                (bank.flags[root_idx] & FLAG_DIRTY_SELF) != 0 || !bank.poses[root_idx].valid;
            let was_valid = bank.poses[root_idx].valid;
            let wt = bank.local_wt[root_idx];
            bank.flags[root_idx] &= !(FLAG_DIRTY_SELF | FLAG_DIRTY_SUBTREE | FLAG_QUEUED_ROOT);
            (has_wt, wt, dirty, was_valid)
        };

        self.stack.clear();
        if root_has_wt {
            let root_pos = WorldPos3d::from_chunk_and_local_normalized(
                root_wt.chunk,
                root_wt.local_position,
                chunk_size,
            );
            let root_mat = Mat4::from_scale_rotation_translation(
                root_wt.scale,
                root_wt.rotation,
                root_pos.local,
            );
            if root_dirty {
                self.bank_mut(root_is_local).poses[root_idx] = CachedWorldPose {
                    chunk: root_pos.chunk,
                    local_matrix: root_mat,
                    position: root_pos,
                    rotation: root_wt.rotation,
                    scale: root_wt.scale,
                    generation: root.generation(),
                    valid: true,
                };
            }
            self.stack.push(StackFrame {
                entity: root,
                ref_chunk: root_pos.chunk,
                parent_matrix: root_mat,
                parent_rot: root_wt.rotation,
                parent_scale: root_wt.scale,
                propagate_dirty: root_dirty,
                parent_valid: true,
            });
        } else {
            self.bank_mut(root_is_local).poses[root_idx].valid = false;
            self.stack.push(StackFrame {
                entity: root,
                ref_chunk: ChunkCoord::ZERO,
                parent_matrix: Mat4::IDENTITY,
                parent_rot: Quat::IDENTITY,
                parent_scale: Vec3::ONE,
                propagate_dirty: root_dirty || root_was_valid,
                parent_valid: false,
            });
        }

        while let Some(frame) = self.stack.pop() {
            let mut child_opt = world
                .entities()
                .get(frame.entity)
                .and_then(|s| s.first_child);
            while let Some(child) = child_opt {
                let c_is_local = child.is_local();
                let c_idx = child.table_slot() as usize;
                let next_sibling = world.entities().get(child).and_then(|s| s.next_sibling);
                if c_idx >= self.bank(c_is_local).flags.len() {
                    child_opt = next_sibling;
                    continue;
                }

                let next_frame = {
                    let bank = self.bank_mut(c_is_local);
                    let f = bank.flags[c_idx];
                    let has_local = (f & FLAG_HAS_LOCAL_TRANSFORM) != 0;
                    let has_wt = (f & FLAG_HAS_WORLD_TRANSFORM) != 0;
                    let was_valid = bank.poses[c_idx].valid;
                    let self_dirty = (f & FLAG_DIRTY_SELF) != 0 || !was_valid;
                    let subtree_dirty = (f & FLAG_DIRTY_SUBTREE) != 0;
                    let must_recompute = frame.propagate_dirty || self_dirty;
                    bank.flags[c_idx] &=
                        !(FLAG_DIRTY_SELF | FLAG_DIRTY_SUBTREE | FLAG_QUEUED_ROOT);

                    if has_local && frame.parent_valid {
                        let lt = bank.local_t[c_idx];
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
                            bank.poses[c_idx] = CachedWorldPose {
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
                            let p = bank.poses[c_idx];
                            (p.chunk, p.local_matrix, p.rotation, p.scale)
                        };

                        (must_recompute || subtree_dirty).then_some(StackFrame {
                            entity: child,
                            ref_chunk: c_chunk,
                            parent_matrix: c_mat,
                            parent_rot: c_rot,
                            parent_scale: c_scale,
                            propagate_dirty: must_recompute,
                            parent_valid: true,
                        })
                    } else if has_wt {
                        let cwt = bank.local_wt[c_idx];
                        let pos = WorldPos3d::from_chunk_and_local_normalized(
                            cwt.chunk,
                            cwt.local_position,
                            chunk_size,
                        );
                        let mat = Mat4::from_scale_rotation_translation(
                            cwt.scale,
                            cwt.rotation,
                            pos.local,
                        );
                        if must_recompute {
                            bank.poses[c_idx] = CachedWorldPose {
                                chunk: pos.chunk,
                                local_matrix: mat,
                                position: pos,
                                rotation: cwt.rotation,
                                scale: cwt.scale,
                                generation: child.generation(),
                                valid: true,
                            };
                        }
                        (must_recompute || subtree_dirty).then_some(StackFrame {
                            entity: child,
                            ref_chunk: pos.chunk,
                            parent_matrix: mat,
                            parent_rot: cwt.rotation,
                            parent_scale: cwt.scale,
                            propagate_dirty: must_recompute,
                            parent_valid: true,
                        })
                    } else {
                        bank.poses[c_idx].valid = false;
                        (must_recompute || was_valid || subtree_dirty).then_some(StackFrame {
                            entity: child,
                            ref_chunk: ChunkCoord::ZERO,
                            parent_matrix: Mat4::IDENTITY,
                            parent_rot: Quat::IDENTITY,
                            parent_scale: Vec3::ONE,
                            propagate_dirty: must_recompute || was_valid,
                            parent_valid: false,
                        })
                    }
                };

                if let Some(nf) = next_frame {
                    self.stack.push(nf);
                }
                child_opt = next_sibling;
            }
        }
    }
}
