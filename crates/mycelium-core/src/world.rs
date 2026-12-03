//! The world: entities, their components and the hierarchy.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use glam::{EulerRot, Quat};
use nybl::InstanceGroup;
use serde::{Deserialize, Serialize};
use sgl_core::math::{Mat4, Vec2, Vec3};

use crate::builtins::motion::Contact2d;
use crate::builtins::spatial3d::{
    COLLIDER3D, GroundHit, MoveCapsuleResult, Raycast3dHit, Spatial3dCache, WALK_SURFACE,
};
use crate::defs::{
    Definitions, FileKind, Overrides, PrefabNode, REMOVED, RecordDef, Role, SPAWNED, TRANSFORM,
    TRANSFORM3D,
};
use crate::diagnostics::{Diagnostic, Diagnostics};
use crate::replication::{Baseline, Replica};
use crate::script::{self, Scripts};
use crate::step::{Link, Queued, Target};
use crate::trace::Trace;
use crate::value::{EntityId, PlayerId, Value};

/// Deepest an entity may sit below the entity a prefab is spawned as.
const MAX_PREFAB_DEPTH: u32 = 64;

/// One entity. All of it is plain data.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Entity {
    pub parent: Option<EntityId>,
    pub children: Vec<EntityId>,
    /// Optional non-empty name for hierarchy lookups.
    pub name: Option<String>,
    /// Local visibility flag (effective visibility also requires ancestors visible & enabled).
    pub visible: bool,
    /// Local enabled flag (effective enabled also requires ancestors enabled).
    pub enabled: bool,
    /// Whether this entity survives `load_scene` by attaching under `state.root`.
    pub persistent: bool,
    /// The prefab this entity was built from.
    pub prefab: Option<String>,
    /// Where it sits in what was built with it, so that an edit to the
    /// prefab can find it again. `None` for an entity made in code.
    pub origin: Option<Origin>,
    /// Attached behaviours, in attachment order.
    pub behaviours: Vec<String>,
    /// Component name to field values, in the declaration's field order.
    pub components: BTreeMap<String, Vec<Value>>,
    /// Removed during this step: hidden from everything but its `removed`
    /// event, and deleted when the step ends.
    pub removing: bool,
}

/// One step from a prefab's root to a descendant: either an author-assigned
/// sibling key or the child's ordinal among its unkeyed siblings.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum OriginStep {
    Index(u32),
    Key(String),
}

/// An entity's place in one build of a prefab: the entity the build began
/// at, and the key or unkeyed-sibling position at each level down from there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Origin {
    pub root: EntityId,
    pub path: Vec<OriginStep>,
}

/// One input action of one player, as it was last set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Action {
    pub held: bool,
    pub value: f64,
    /// It became held since the last step, so no step has seen it held.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
    /// It was released again before a step saw it held: the value the
    /// release gave it, which it takes when that step ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<f64>,
}

/// One player: the input actions that have been set for it, by name.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Player {
    pub actions: BTreeMap<String, Action>,
}

/// Everything that persists from one step to the next. Script instances and
/// definitions are not here: they are rebuilt from content.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct State {
    pub exports: BTreeMap<String, BTreeMap<String, Value>>,
    pub entities: BTreeMap<EntityId, Entity>,
    pub next_id: u64,
    pub root: EntityId,
    pub scene: Option<EntityId>,
    pub scene_name: Option<String>,
    /// A scene change a script asked for, applied when the next step starts.
    pub pending_scene: Option<String>,
    pub tick: u64,
    /// The random stream's position.
    pub rng: u64,
    /// Events waiting for the next delivery.
    pub queue: VecDeque<Queued>,
    /// The players, each with its input actions.
    pub players: BTreeMap<PlayerId, Player>,
    /// Current post-movement 2D contacts per entity, sorted by ascending `other` id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contacts: BTreeMap<EntityId, Vec<Contact2d>>,
}

impl State {
    pub fn alive(&self, id: EntityId) -> Option<&Entity> {
        self.entities.get(&id).filter(|entity| !entity.removing)
    }
}

/// An entity's place: position and scale in world units, rotation in
/// radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub position: Vec2,
    pub rotation: f32,
    pub scale: Vec2,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        position: Vec2::ZERO,
        rotation: 0.0,
        scale: Vec2::ONE,
    };

    /// `child`, which is relative to `self`, in the space `self` is in.
    /// Exact while scales along the chain are uniform; a non-uniform scale
    /// under a rotation would need a shear, which is not represented.
    pub fn then(&self, child: &Transform) -> Transform {
        Transform {
            position: self.position
                + Vec2::from_angle(self.rotation).rotate(child.position * self.scale),
            rotation: self.rotation + child.rotation,
            scale: self.scale * child.scale,
        }
    }
}

/// An entity's local 3D transform, in right-handed, Y-up coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform3d {
    /// Translation in metres.
    pub position: Vec3,
    /// Intrinsic X, Y, Z Euler angles in radians.
    pub rotation: Vec3,
    pub scale: Vec3,
}

impl Transform3d {
    pub fn orientation(self) -> Quat {
        Quat::from_euler(
            EulerRot::XYZ,
            self.rotation.x,
            self.rotation.y,
            self.rotation.z,
        )
    }

    /// Local to parent, using column vectors: T × Rx × Ry × Rz × S.
    pub fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.orientation(), self.position)
    }
}

/// One component of one entity.
#[derive(Clone, Copy, Debug)]
pub struct Component<'a> {
    pub def: &'a RecordDef,
    values: &'a [Value],
}

impl<'a> Component<'a> {
    pub fn get(&self, field: &str) -> Option<&'a Value> {
        self.values.get(self.def.field_index(field)?)
    }

    /// Each field's name and value, in declared order.
    pub fn fields(&self) -> impl Iterator<Item = (&'a str, &'a Value)> + use<'a> {
        self.def
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .zip(self.values)
    }
}

/// An entity as plain data, for tools. Serialises to JSON as written.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntityInfo {
    pub id: EntityId,
    pub name: Option<String>,
    pub visible: bool,
    pub enabled: bool,
    pub persistent: bool,
    pub parent: Option<EntityId>,
    pub children: Vec<EntityId>,
    pub prefab: Option<String>,
    pub behaviours: Vec<String>,
    /// Component name to field name to value.
    pub components: BTreeMap<String, BTreeMap<String, Value>>,
}

/// Derived scene-graph caches on [`World`]. Never serialized; invalidated on
/// mutations and rebuilt lazily on demand.
pub(crate) struct WorldCaches {
    names_dirty: bool,
    /// Direct live child lookup: `parent -> (name -> first matching child id)`.
    children_by_name: HashMap<EntityId, HashMap<String, EntityId>>,
    /// Named singleton lookup: `name -> EntityId` (preferring persistent, then lowest id).
    named_singletons: HashMap<String, EntityId>,
    /// Fallback singleton lookup: `component_name -> lowest live EntityId carrying it`.
    component_singletons: HashMap<String, EntityId>,
    transforms: TransformCache,
    /// Cached `(effective_visible, effective_enabled)` for live entities.
    /// Invariant: if a child is cached, its parent is cached too.
    effective_flags: HashMap<EntityId, (bool, bool)>,
    /// Derived 3D spatial broadphase for `collider3d` and `walk_surface`.
    spatial3d: Spatial3dCache,
}

/// Dirty-flagged hierarchical 2D/3D world transform cache.
/// Invariant: an entity is present in a map iff it and all its ancestors are clean.
#[derive(Default)]
pub(crate) struct TransformCache {
    world_2d: HashMap<EntityId, Transform>,
    world_3d: HashMap<EntityId, (Mat4, Quat)>,
}

impl Default for WorldCaches {
    fn default() -> Self {
        Self {
            names_dirty: true,
            children_by_name: HashMap::new(),
            named_singletons: HashMap::new(),
            component_singletons: HashMap::new(),
            transforms: TransformCache::default(),
            effective_flags: HashMap::new(),
            spatial3d: Spatial3dCache::default(),
        }
    }
}

impl TransformCache {
    pub(crate) fn clear(&mut self) {
        self.world_2d.clear();
        self.world_3d.clear();
    }

    pub(crate) fn mark_2d_dirty(&mut self, state: &State, id: EntityId) {
        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            if self.world_2d.remove(&curr).is_some()
                && let Some(entity) = state.entities.get(&curr)
            {
                stack.extend(entity.children.iter().copied());
            }
        }
    }

    pub(crate) fn mark_3d_dirty(&mut self, state: &State, id: EntityId) {
        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            if self.world_3d.remove(&curr).is_some()
                && let Some(entity) = state.entities.get(&curr)
            {
                stack.extend(entity.children.iter().copied());
            }
        }
    }

    pub(crate) fn evict(&mut self, id: EntityId) {
        self.world_2d.remove(&id);
        self.world_3d.remove(&id);
    }

    pub(crate) fn world_2d(&mut self, state: &State, id: EntityId) -> Transform {
        if let Some(&cached) = self.world_2d.get(&id) {
            return cached;
        }
        let Some(start) = state.entities.get(&id) else {
            return Transform::IDENTITY;
        };
        if start.removing {
            let mut chain = Vec::new();
            let mut next = Some(id);
            while let Some(entity) = next.and_then(|eid| state.entities.get(&eid)) {
                chain.extend(local_transform(entity));
                next = entity.parent;
            }
            return chain
                .iter()
                .rev()
                .fold(Transform::IDENTITY, |world, local| world.then(local));
        }
        let mut chain = Vec::new();
        let mut base = Transform::IDENTITY;
        let mut next = Some(id);
        while let Some(curr) = next {
            if let Some(&cached) = self.world_2d.get(&curr) {
                base = cached;
                break;
            }
            let Some(entity) = state.entities.get(&curr) else {
                break;
            };
            chain.push(curr);
            next = entity.parent;
        }
        for curr in chain.into_iter().rev() {
            if let Some(entity) = state.entities.get(&curr)
                && let Some(local) = local_transform(entity)
            {
                base = base.then(&local);
            }
            self.world_2d.insert(curr, base);
        }
        base
    }

    pub(crate) fn world_3d(&mut self, state: &State, id: EntityId) -> (Mat4, Quat) {
        if let Some(&cached) = self.world_3d.get(&id) {
            return cached;
        }
        let Some(start) = state.entities.get(&id) else {
            return (Mat4::IDENTITY, Quat::IDENTITY);
        };
        if start.removing {
            let mut mat = Mat4::IDENTITY;
            let mut rot = Quat::IDENTITY;
            let mut next = Some(id);
            while let Some(entity) = next.and_then(|eid| state.entities.get(&eid)) {
                if let Some(local) = local_transform3d(entity) {
                    mat = local.matrix() * mat;
                    rot = (local.orientation() * rot).normalize();
                }
                next = entity.parent;
            }
            return (mat, rot);
        }
        let mut chain = Vec::new();
        let mut base_mat = Mat4::IDENTITY;
        let mut base_rot = Quat::IDENTITY;
        let mut next = Some(id);
        while let Some(curr) = next {
            if let Some(&cached) = self.world_3d.get(&curr) {
                base_mat = cached.0;
                base_rot = cached.1;
                break;
            }
            let Some(entity) = state.entities.get(&curr) else {
                break;
            };
            chain.push(curr);
            next = entity.parent;
        }
        for curr in chain.into_iter().rev() {
            if let Some(entity) = state.entities.get(&curr)
                && let Some(local) = local_transform3d(entity)
            {
                base_mat *= local.matrix();
                base_rot = (base_rot * local.orientation()).normalize();
            }
            self.world_3d.insert(curr, (base_mat, base_rot));
        }
        (base_mat, base_rot)
    }
}

fn subtree_has_spatial3d(state: &State, id: EntityId) -> bool {
    let mut stack = vec![id];
    while let Some(curr) = stack.pop() {
        let Some(entity) = state.entities.get(&curr) else {
            continue;
        };
        if entity.components.contains_key(COLLIDER3D)
            || entity.components.contains_key(WALK_SURFACE)
        {
            return true;
        }
        stack.extend(entity.children.iter().copied());
    }
    false
}

impl WorldCaches {
    pub(crate) fn invalidate_all(&mut self) {
        self.names_dirty = true;
        self.children_by_name.clear();
        self.named_singletons.clear();
        self.component_singletons.clear();
        self.transforms.clear();
        self.effective_flags.clear();
        self.spatial3d.clear();
    }

    pub(crate) fn mark_names_dirty(&mut self) {
        self.names_dirty = true;
    }

    pub(crate) fn mark_transform_2d_dirty(&mut self, state: &State, id: EntityId) {
        self.transforms.mark_2d_dirty(state, id);
    }

    pub(crate) fn mark_transform_3d_dirty(&mut self, state: &State, id: EntityId) {
        self.transforms.mark_3d_dirty(state, id);
        if subtree_has_spatial3d(state, id) {
            self.spatial3d.mark_dirty();
        }
    }

    pub(crate) fn mark_spatial3d_dirty(&mut self) {
        self.spatial3d.mark_dirty();
    }

    pub(crate) fn spatial3d_mut(&mut self) -> &mut Spatial3dCache {
        &mut self.spatial3d
    }

    pub(crate) fn mark_flags_dirty(&mut self, state: &State, id: EntityId) {
        let mut stack = vec![id];
        while let Some(curr) = stack.pop() {
            if self.effective_flags.remove(&curr).is_some()
                && let Some(entity) = state.entities.get(&curr)
            {
                stack.extend(entity.children.iter().copied());
            }
        }
    }

    pub(crate) fn evict_entity(&mut self, id: EntityId) {
        self.transforms.evict(id);
        self.effective_flags.remove(&id);
        self.spatial3d.mark_dirty();
    }

    fn ensure_names(&mut self, state: &State) {
        if !self.names_dirty {
            return;
        }
        self.children_by_name.clear();
        self.named_singletons.clear();
        self.component_singletons.clear();
        for (&id, entity) in &state.entities {
            if entity.removing {
                continue;
            }
            if !entity.children.is_empty() {
                let mut by_name = HashMap::new();
                for &child_id in &entity.children {
                    if let Some(child) = state.alive(child_id)
                        && let Some(ref child_name) = child.name
                    {
                        by_name.entry(child_name.clone()).or_insert(child_id);
                    }
                }
                if !by_name.is_empty() {
                    self.children_by_name.insert(id, by_name);
                }
            }
            if let Some(ref name) = entity.name {
                self.named_singletons
                    .entry(name.clone())
                    .and_modify(|existing| {
                        let existing_persistent = state
                            .entities
                            .get(existing)
                            .is_some_and(|e| e.persistent);
                        if entity.persistent && !existing_persistent {
                            *existing = id;
                        }
                    })
                    .or_insert(id);
            }
            for comp_name in entity.components.keys() {
                self.component_singletons
                    .entry(comp_name.clone())
                    .or_insert(id);
            }
        }
        self.names_dirty = false;
    }

    pub(crate) fn child_named(
        &mut self,
        state: &State,
        parent: EntityId,
        name: &str,
    ) -> Option<EntityId> {
        if name.is_empty() {
            return None;
        }
        state.alive(parent)?;
        self.ensure_names(state);
        self.children_by_name
            .get(&parent)
            .and_then(|children| children.get(name))
            .copied()
    }

    pub(crate) fn singleton(&mut self, state: &State, name: &str) -> Option<EntityId> {
        if name.is_empty() {
            return None;
        }
        self.ensure_names(state);
        self.named_singletons
            .get(name)
            .copied()
            .or_else(|| self.component_singletons.get(name).copied())
    }

    pub(crate) fn world_transform(&mut self, state: &State, id: EntityId) -> Transform {
        self.transforms.world_2d(state, id)
    }

    pub(crate) fn world_transform3d(&mut self, state: &State, id: EntityId) -> Mat4 {
        self.transforms.world_3d(state, id).0
    }

    pub(crate) fn world_position(&mut self, state: &State, id: EntityId) -> (f64, f64, f64) {
        let finite = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
        if is_3d_entity(state, id) {
            let (mat, _) = self.transforms.world_3d(state, id);
            let p = mat.w_axis;
            (finite(p.x), finite(p.y), finite(p.z))
        } else {
            let t = self.transforms.world_2d(state, id);
            (finite(t.position.x), finite(t.position.y), 0.0)
        }
    }

    pub(crate) fn world_rotation(&mut self, state: &State, id: EntityId) -> (f64, f64, f64) {
        let finite = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
        if is_3d_entity(state, id) {
            let (_, rot) = self.transforms.world_3d(state, id);
            let (x, y, z) = rot.to_euler(EulerRot::XYZ);
            (finite(x), finite(y), finite(z))
        } else {
            let t = self.transforms.world_2d(state, id);
            (0.0, 0.0, finite(t.rotation))
        }
    }

    fn effective(&mut self, state: &State, id: EntityId) -> (bool, bool) {
        if let Some(&cached) = self.effective_flags.get(&id) {
            return cached;
        }
        if state.alive(id).is_none() {
            return (false, false);
        }
        let mut chain = Vec::new();
        let mut base_vis = true;
        let mut base_en = true;
        let mut next = Some(id);
        while let Some(curr) = next {
            if let Some(&cached) = self.effective_flags.get(&curr) {
                base_vis = cached.0;
                base_en = cached.1;
                break;
            }
            let Some(entity) = state.alive(curr) else {
                base_vis = false;
                base_en = false;
                break;
            };
            chain.push(curr);
            next = entity.parent;
        }
        for curr in chain.into_iter().rev() {
            let Some(entity) = state.alive(curr) else {
                base_vis = false;
                base_en = false;
                continue;
            };
            base_en = base_en && entity.enabled;
            base_vis = base_vis && entity.visible && entity.enabled;
            self.effective_flags.insert(curr, (base_vis, base_en));
        }
        (base_vis, base_en)
    }

    pub(crate) fn effective_visible(&mut self, state: &State, id: EntityId) -> bool {
        self.effective(state, id).0
    }

    pub(crate) fn effective_enabled(&mut self, state: &State, id: EntityId) -> bool {
        self.effective(state, id).1
    }

    pub(crate) fn raycast3d(
        &mut self,
        state: &State,
        origin: (f64, f64, f64),
        dir: (f64, f64, f64),
        max_dist: f64,
        mask: i64,
    ) -> Raycast3dHit {
        self.spatial3d
            .ensure_fresh(state, &mut self.transforms, &mut self.effective_flags);
        self.spatial3d.raycast3d(origin, dir, max_dist, mask)
    }

    pub(crate) fn ground_height(
        &mut self,
        state: &State,
        x: f64,
        y: f64,
        z: f64,
        radius: f64,
        max_step_up: f64,
    ) -> GroundHit {
        self.spatial3d
            .ensure_fresh(state, &mut self.transforms, &mut self.effective_flags);
        self.spatial3d.ground_height(x, y, z, radius, max_step_up)
    }

    pub(crate) fn move_capsule(
        &mut self,
        state: &State,
        pos: (f64, f64, f64),
        delta: (f64, f64, f64),
        radius: f64,
        height: f64,
        mask: i64,
        step_up: f64,
    ) -> MoveCapsuleResult {
        self.spatial3d
            .ensure_fresh(state, &mut self.transforms, &mut self.effective_flags);
        self.spatial3d
            .move_capsule(pos, delta, radius, height, mask, step_up)
    }

    pub(crate) fn overlap_sphere(
        &mut self,
        state: &State,
        center: (f64, f64, f64),
        radius: f64,
        mask: i64,
    ) -> Vec<EntityId> {
        self.spatial3d
            .ensure_fresh(state, &mut self.transforms, &mut self.effective_flags);
        self.spatial3d.overlap_sphere(center, radius, mask)
    }
}

/// Deterministic BFS search for a live descendant of `root` matching `name`,
/// excluding `root` itself and removing entities.
pub(crate) fn find_descendant_in(state: &State, root: EntityId, name: &str) -> Option<EntityId> {
    if name.is_empty() {
        return None;
    }
    let start = state.alive(root)?;
    let mut queue: VecDeque<EntityId> = start.children.iter().copied().collect();
    while let Some(id) = queue.pop_front() {
        let Some(entity) = state.alive(id) else {
            continue;
        };
        if entity.name.as_deref() == Some(name) {
            return Some(id);
        }
        queue.extend(entity.children.iter().copied());
    }
    None
}

fn is_3d_entity(state: &State, id: EntityId) -> bool {
    let mut next = Some(id);
    while let Some(curr) = next {
        let Some(entity) = state.entities.get(&curr) else {
            break;
        };
        if entity.components.contains_key(TRANSFORM3D) {
            return true;
        }
        next = entity.parent;
    }
    false
}

/// Maximum number of one-shot sound cues kept in a world or carried in one
/// replication update.
pub const MAX_SOUND_CUES: usize = 64;

/// An ephemeral one-shot sound request queued during a step for the client
/// audio driver to play. Never serialized in snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundCue {
    /// Asset path relative to the content directory (e.g. `"audio/step.wav"`).
    pub clip: String,
    /// Optional 3D world position; `None` plays as non-positional 2D audio.
    pub position: Option<(f64, f64, f64)>,
    /// Attenuation radius in metres (used when `position` is `Some`).
    pub range: f64,
    /// Linear volume multiplier (`>= 0.0`).
    pub volume: f64,
}

/// Per-step work done in Rust. Systems run in the order they were added,
/// after the step's first event delivery. A system keeps its state in
/// components, like everything else. Systems are authority: a client world
/// does not run them.
pub trait System {
    fn run(&mut self, world: &mut World);
}

/// A running game: definitions, script instances and the entities.
pub struct World {
    pub(crate) defs: Definitions,
    pub(crate) scripts: Scripts,
    /// What every script of `scripts` and every eval snippet shares: see
    /// [`script::group`].
    pub(crate) group: InstanceGroup,
    pub(crate) state: State,
    pub(crate) caches: RefCell<WorldCaches>,
    pub(crate) role: Role,
    /// The player this process's own input belongs to: player 1 standalone,
    /// the number a server gave on a client, none on a server.
    pub(crate) local: Option<PlayerId>,
    pub(crate) systems: Vec<Box<dyn System>>,
    pub(crate) diagnostics: Diagnostics,
    /// Ephemeral one-shot sound cues queued for the client audio driver.
    pub(crate) sound_cues: Vec<SoundCue>,
    /// Leading cues in `sound_cues` that already survived a `step()` without
    /// being drained, cleared at the start of the next `step()`.
    pub(crate) sound_cues_stale: usize,
    /// The events of the step in progress, for reporting chains.
    pub(crate) chain: Vec<Link>,
    /// Events delivered so far in the step in progress.
    pub(crate) delivered: u32,
    /// The content files whose present text is not what is running, each
    /// with why. A reload tries them again.
    pub(crate) stale: BTreeMap<String, Vec<Diagnostic>>,
    /// Definitions whose files were deleted while still in use and are kept
    /// loaded until nothing uses them.
    pub(crate) pending_deletions: BTreeSet<(FileKind, String)>,
    /// Deleted prefabs whose last reload was blocked by live world state
    /// (live entities built from the prefab or a pending scene change).
    pub(crate) live_blocked_prefabs: BTreeSet<String>,
    /// The record of recent activity, while the app has it switched on.
    pub(crate) trace: Option<Trace>,
    /// The replicated state last sent, which the next delta is taken
    /// against. `None` until the world first replicates.
    pub(crate) baseline: Option<Baseline>,
    /// The number of the last replicated state sent.
    pub(crate) sequence: u64,
    /// The world is no longer what a delta from `baseline` could describe:
    /// the next update is a snapshot.
    pub(crate) resync: bool,
    /// On a client: the server state it holds, once it holds one.
    pub(crate) replica: Option<Replica>,
    /// On a client: why it cannot take a delta and waits for a snapshot.
    pub(crate) awaiting: Option<String>,
    /// Whether this world has run project startup (`load_project` or
    /// `boot_project`).
    pub(crate) booted: bool,
}

impl World {
    /// An empty standalone world: the engine's own declarations, a bare
    /// root entity and the local player. `seed` starts the random stream
    /// scripts draw from.
    pub fn new(seed: u64) -> Self {
        Self::with_role(seed, Role::Standalone)
    }

    /// An empty world for a process in `role`. A standalone world has the
    /// local player, player 1. A server has no player until one joins. A
    /// client has its own player, numbered 1 until a server gives it a
    /// number ([`World::begin_session`]), and no entity at all, not even
    /// the root: what it loads builds nothing, and its entities arrive
    /// with the server's state ([`World::apply_snapshot`]).
    pub fn with_role(seed: u64, role: Role) -> Self {
        let root = EntityId(1);
        let local = (role != Role::Server).then_some(PlayerId(1));
        let mut state = State {
            exports: BTreeMap::new(),
            entities: BTreeMap::new(),
            next_id: 2,
            root,
            scene: None,
            scene_name: None,
            pending_scene: None,
            tick: 0,
            rng: seed,
            queue: VecDeque::new(),
            players: local
                .into_iter()
                .map(|player| (player, Player::default()))
                .collect(),
            contacts: BTreeMap::new(),
        };
        if role.is_authority() {
            state.entities.insert(root, Entity::new(None));
        }
        let mut world = Self {
            defs: Definitions::engine(),
            scripts: BTreeMap::new(),
            group: script::group(),
            state,
            caches: RefCell::new(WorldCaches::default()),
            role,
            local,
            systems: Vec::new(),
            diagnostics: Diagnostics::default(),
            sound_cues: Vec::new(),
            sound_cues_stale: 0,
            chain: Vec::new(),
            delivered: 0,
            stale: BTreeMap::new(),
            pending_deletions: BTreeSet::new(),
            live_blocked_prefabs: BTreeSet::new(),
            trace: None,
            baseline: None,
            sequence: 0,
            resync: false,
            replica: None,
            awaiting: (role == Role::Client).then(|| crate::replication::NO_SNAPSHOT.to_string()),
            booted: false,
        };
        crate::builtins::install(&mut world);
        world
    }

    /// Declare a component from Rust. Do this before loading a project, so
    /// content can use it.
    pub fn declare_component(&mut self, def: RecordDef) -> Result<(), String> {
        if self.defs.components.contains_key(&def.name) {
            return Err(format!("component `{}` is already declared", def.name));
        }
        self.defs.components.insert(def.name.clone(), def);
        Ok(())
    }

    /// Declare an event from Rust. Do this before loading a project, so
    /// behaviours can handle it.
    pub fn declare_event(&mut self, def: RecordDef) -> Result<(), String> {
        if self.defs.events.contains_key(&def.name) {
            return Err(format!("event `{}` is already declared", def.name));
        }
        self.defs.events.insert(def.name.clone(), def);
        Ok(())
    }

    /// Current values of exported variables, by behaviour and variable name.
    pub fn exports(&self) -> &BTreeMap<String, BTreeMap<String, Value>> {
        &self.state.exports
    }

    /// Edit one exported variable in this world at a step boundary.
    pub fn set_export(
        &mut self,
        behaviour: &str,
        name: &str,
        value: &serde_json::Value,
    ) -> Result<(), String> {
        let def = self
            .defs
            .behaviours
            .get(behaviour)
            .ok_or_else(|| format!("unknown behaviour `{behaviour}`"))?;
        let export = def
            .exports
            .get(name)
            .ok_or_else(|| format!("behaviour `{behaviour}` has no export `{name}`"))?;
        let value = export
            .ty
            .value_from_json(value)
            .map_err(|err| format!("{behaviour}.{name}: {err}"))?;
        self.state
            .exports
            .get_mut(behaviour)
            .unwrap()
            .insert(name.to_string(), value);
        Ok(())
    }

    /// Install the variables of a successfully loaded behaviour. A live
    /// value keeps its name across edits as long as it fits the new type.
    pub(crate) fn adopt_exports(&mut self, behaviour: &str) {
        let mut old = self.state.exports.remove(behaviour).unwrap_or_default();
        let defs = &self.defs.behaviours[behaviour].exports;
        if !defs.is_empty() {
            let values = defs
                .iter()
                .map(|(name, def)| {
                    let value = old
                        .remove(name)
                        .and_then(|v| def.ty.check(v).ok())
                        .unwrap_or_else(|| def.default.clone());
                    (name.clone(), value)
                })
                .collect();
            self.state.exports.insert(behaviour.to_string(), values);
        }
    }

    /// The role this world was made for.
    pub fn role(&self) -> Role {
        self.role
    }

    /// Add a system to the end of the step's system slot.
    pub fn add_system(&mut self, system: Box<dyn System>) {
        self.systems.push(system);
    }

    /// Take every report made since the last call.
    pub fn drain_diagnostics(&mut self) -> Vec<Diagnostic> {
        self.diagnostics.drain()
    }

    /// Everything declared: settings, components, events, asks, modules,
    /// prefabs and behaviours.
    pub fn definitions(&self) -> &Definitions {
        &self.defs
    }

    /// Steps taken so far. On a client, the steps the server had taken when
    /// it sent the state the client holds.
    pub fn tick(&self) -> u64 {
        self.state.tick
    }

    /// The length of one step, in seconds.
    pub fn dt(&self) -> f64 {
        1.0 / f64::from(self.defs.settings.tick_rate)
    }

    /// Simulated seconds since the world began.
    pub fn time(&self) -> f64 {
        self.state.tick as f64 * self.dt()
    }

    /// The next value of the world's random stream, in `[0, 1)`.
    pub fn random(&mut self) -> f64 {
        crate::script::random_unit(&mut self.state.rng)
    }

    /// The entity that outlives scene changes.
    pub fn root(&self) -> EntityId {
        self.state.root
    }

    /// The entity the current scene was loaded as.
    pub fn scene(&self) -> Option<EntityId> {
        self.state.scene
    }

    /// The prefab name of the current scene.
    pub fn scene_name(&self) -> Option<&str> {
        self.state.scene_name.as_deref()
    }

    /// Every entity, in ascending id order.
    pub fn entities(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.state
            .entities
            .iter()
            .filter(|(_, entity)| !entity.removing)
            .map(|(id, _)| *id)
    }

    /// Every entity that has all of `components`, in ascending id order.
    pub fn entities_with<'a>(
        &'a self,
        components: &'a [&'a str],
    ) -> impl Iterator<Item = EntityId> + 'a {
        self.state
            .entities
            .iter()
            .filter(|(_, entity)| {
                !entity.removing
                    && components
                        .iter()
                        .all(|name| entity.components.contains_key(*name))
            })
            .map(|(id, _)| *id)
    }

    pub fn contains(&self, id: EntityId) -> bool {
        self.state.alive(id).is_some()
    }

    /// An entity's authored name, or `""` if unnamed or absent.
    pub fn entity_name(&self, id: EntityId) -> &str {
        self.state
            .alive(id)
            .and_then(|entity| entity.name.as_deref())
            .unwrap_or("")
    }

    /// The first direct live child of `parent` whose name is `name`.
    pub fn child_named(&self, parent: EntityId, name: &str) -> Option<EntityId> {
        self.caches.borrow_mut().child_named(&self.state, parent, name)
    }

    /// Deterministic breadth-first search for a live descendant of `root`
    /// named `name` (excluding `root` itself).
    pub fn find_descendant(&self, root: EntityId, name: &str) -> Option<EntityId> {
        find_descendant_in(&self.state, root, name)
    }

    /// Cached lookup for a singleton entity by `name`: first live entity with
    /// `entity.name == Some(name)` (preferring persistent, then lowest id),
    /// falling back to the lowest live entity carrying component `name`.
    pub fn singleton(&self, name: &str) -> Option<EntityId> {
        self.caches.borrow_mut().singleton(&self.state, name)
    }

    /// An entity's own local visibility flag (`false` if absent/removing).
    pub fn is_visible(&self, id: EntityId) -> bool {
        self.state.alive(id).is_some_and(|entity| entity.visible)
    }

    /// True iff `id` and all its ancestors are `visible && enabled` and live.
    pub fn effective_visible(&self, id: EntityId) -> bool {
        self.caches.borrow_mut().effective_visible(&self.state, id)
    }

    /// An entity's own local enabled flag (`false` if absent/removing).
    pub fn is_enabled(&self, id: EntityId) -> bool {
        self.state.alive(id).is_some_and(|entity| entity.enabled)
    }

    /// True iff `id` and all its ancestors are `enabled` and live.
    pub fn effective_enabled(&self, id: EntityId) -> bool {
        self.caches.borrow_mut().effective_enabled(&self.state, id)
    }

    /// Set an entity's local visibility flag. Refused on a client.
    pub fn set_visible(&mut self, id: EntityId, visible: bool) -> Result<(), String> {
        self.authority("change visibility")?;
        let entity = self
            .state
            .entities
            .get_mut(&id)
            .filter(|entity| !entity.removing)
            .ok_or_else(|| format!("no entity {id}"))?;
        if entity.visible != visible {
            entity.visible = visible;
            self.caches.borrow_mut().mark_flags_dirty(&self.state, id);
        }
        Ok(())
    }

    /// Set an entity's local enabled flag. Refused on a client.
    pub fn set_enabled(&mut self, id: EntityId, enabled: bool) -> Result<(), String> {
        self.authority("change enabled state")?;
        let entity = self
            .state
            .entities
            .get_mut(&id)
            .filter(|entity| !entity.removing)
            .ok_or_else(|| format!("no entity {id}"))?;
        if entity.enabled != enabled {
            entity.enabled = enabled;
            if !enabled {
                let mut disabled = Vec::new();
                let mut stack = vec![id];
                while let Some(curr) = stack.pop() {
                    disabled.push(curr);
                    if let Some(node) = self.state.entities.get(&curr) {
                        stack.extend(node.children.iter().copied());
                    }
                }
                self.state.prune_contacts(&disabled);
            }
            let mut caches = self.caches.borrow_mut();
            caches.mark_flags_dirty(&self.state, id);
            caches.mark_spatial3d_dirty();
        }
        Ok(())
    }

    pub(crate) fn invalidate_caches(&self) {
        self.caches.borrow_mut().invalidate_all();
    }

    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.state.alive(id)?.parent
    }

    /// An entity's children, in the order they were added.
    pub fn children(&self, id: EntityId) -> &[EntityId] {
        self.state
            .alive(id)
            .map_or(&[], |entity| entity.children.as_slice())
    }

    /// The behaviours attached to an entity, in attachment order.
    pub fn behaviours(&self, id: EntityId) -> &[String] {
        self.state
            .alive(id)
            .map_or(&[], |entity| entity.behaviours.as_slice())
    }

    pub fn component(&self, id: EntityId, component: &str) -> Option<Component<'_>> {
        let values = self.state.alive(id)?.components.get(component)?;
        let def = self.defs.components.get(component)?;
        Some(Component { def, values })
    }

    pub fn field(&self, id: EntityId, component: &str, field: &str) -> Option<&Value> {
        self.component(id, component)?.get(field)
    }

    /// Set one field, checked against the component's declaration. On a
    /// client, only of a component that is not replicated.
    pub fn set_field(
        &mut self,
        id: EntityId,
        component: &str,
        field: &str,
        value: Value,
    ) -> Result<(), String> {
        let def = self
            .defs
            .components
            .get(component)
            .ok_or_else(|| format!("unknown component `{component}`"))?;
        self.may_write(def)?;
        let index = def
            .field_index(field)
            .ok_or_else(|| format!("`{component}` has no field `{field}`"))?;
        let value = def.fields[index]
            .ty
            .check(value)
            .map_err(|problem| format!("{component}.{field}: {problem}"))?;
        let entity = self
            .state
            .entities
            .get_mut(&id)
            .filter(|entity| !entity.removing)
            .ok_or_else(|| format!("no entity {id}"))?;
        let values = entity
            .components
            .get_mut(component)
            .ok_or_else(|| format!("entity {id} has no `{component}`"))?;
        let changed = values[index] != value;
        values[index] = value;
        if !changed {
            return Ok(());
        }
        if component == TRANSFORM {
            self.caches
                .borrow_mut()
                .mark_transform_2d_dirty(&self.state, id);
        } else if component == TRANSFORM3D {
            self.caches
                .borrow_mut()
                .mark_transform_3d_dirty(&self.state, id);
        } else if component == COLLIDER3D || component == WALK_SURFACE {
            self.caches.borrow_mut().mark_spatial3d_dirty();
        }
        Ok(())
    }

    /// An entity's own transform, relative to its parent. `None` when it has
    /// no `transform` component.
    pub fn transform(&self, id: EntityId) -> Option<Transform> {
        local_transform(self.state.alive(id)?)
    }

    /// An entity's transform in world space: its own and every ancestor's,
    /// composed. An entity without a `transform` contributes nothing.
    pub fn world_transform(&self, id: EntityId) -> Transform {
        self.caches.borrow_mut().world_transform(&self.state, id)
    }

    /// The entity's local 3D transform, or `None` if it has none.
    pub fn transform3d(&self, id: EntityId) -> Option<Transform3d> {
        local_transform3d(self.state.alive(id)?)
    }

    /// Local-to-world matrix, including the entity and all ancestors with
    /// a `transform3d`. A matrix preserves shear from non-uniform scales.
    pub fn world_transform3d(&self, id: EntityId) -> Mat4 {
        self.caches.borrow_mut().world_transform3d(&self.state, id)
    }

    /// World position as `(x, y, z)`: extracted from the cached 3D world matrix
    /// for 3D entities, or `(pos.x, pos.y, 0.0)` for 2D entities.
    pub fn world_position(&self, id: EntityId) -> (f64, f64, f64) {
        self.caches.borrow_mut().world_position(&self.state, id)
    }

    /// World rotation as intrinsic XYZ Euler radians: extracted from cached 3D
    /// world orientation for 3D entities, or `(0.0, 0.0, rot)` for 2D entities.
    pub fn world_rotation(&self, id: EntityId) -> (f64, f64, f64) {
        self.caches.borrow_mut().world_rotation(&self.state, id)
    }

    /// Current 2D contacts for `id` after the latest movement step, sorted by
    /// ascending `other` entity id. Returns an empty slice when `id` does not
    /// exist, is being removed, is disabled, or has no current contacts.
    pub fn contacts(&self, id: EntityId) -> &[Contact2d] {
        if !self.effective_enabled(id) {
            return &[];
        }
        self.state.contacts.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Cast a 3D ray from `origin` along `dir` up to `max_dist` against active
    /// solid `collider3d` and `walk_surface` entities matching `mask` (`mask <= 0`
    /// matches all layers).
    pub fn raycast3d(
        &self,
        origin: (f64, f64, f64),
        dir: (f64, f64, f64),
        max_dist: f64,
        mask: i64,
    ) -> Raycast3dHit {
        self.caches
            .borrow_mut()
            .raycast3d(&self.state, origin, dir, max_dist, mask)
    }

    /// Query active `walk_surface` entities overlapping `(x, z)` within `radius`,
    /// and the walkable faces of mesh `collider3d`s under `(x, z)` (else under
    /// the rim `radius` out), for the highest walkable surface at or below
    /// `y + max_step_up`.
    pub fn ground_height(
        &self,
        x: f64,
        y: f64,
        z: f64,
        radius: f64,
        max_step_up: f64,
    ) -> GroundHit {
        self.caches
            .borrow_mut()
            .ground_height(&self.state, x, y, z, radius, max_step_up)
    }

    /// Sweep and slide a vertical capsule (foot at `pos`, `radius`, total `height`)
    /// by `delta` against active solid `collider3d` entities and `walk_surface`
    /// ceiling clearances matching `mask` (`mask <= 0` matches all layers).
    pub fn move_capsule(
        &self,
        pos: (f64, f64, f64),
        delta: (f64, f64, f64),
        radius: f64,
        height: f64,
        mask: i64,
    ) -> MoveCapsuleResult {
        self.move_capsule_with_step_up(pos, delta, radius, height, mask, 0.0)
    }

    /// Like [`World::move_capsule`], also climbing vertical steps up to
    /// `step_up` when moving horizontally along a floor (`step_up <= 0.0`
    /// disables step-up).
    pub fn move_capsule_with_step_up(
        &self,
        pos: (f64, f64, f64),
        delta: (f64, f64, f64),
        radius: f64,
        height: f64,
        mask: i64,
        step_up: f64,
    ) -> MoveCapsuleResult {
        self.caches
            .borrow_mut()
            .move_capsule(&self.state, pos, delta, radius, height, mask, step_up)
    }

    /// Return deterministically sorted entity ids of active `collider3d`
    /// (including triggers) and `walk_surface` entities overlapping the sphere
    /// at `center` of `radius` matching `mask` (`mask <= 0` matches all layers).
    pub fn overlap_sphere(
        &self,
        center: (f64, f64, f64),
        radius: f64,
        mask: i64,
    ) -> Vec<EntityId> {
        self.caches
            .borrow_mut()
            .overlap_sphere(&self.state, center, radius, mask)
    }

    /// Queue an ephemeral one-shot sound cue for the client audio driver.
    /// Cues beyond [`MAX_SOUND_CUES`] are dropped (evicting stale undrained
    /// cues from earlier steps first if present).
    pub fn push_sound_cue(&mut self, cue: SoundCue) {
        if self.sound_cues.len() >= MAX_SOUND_CUES {
            if self.sound_cues_stale > 0 {
                self.sound_cues.remove(0);
                self.sound_cues_stale -= 1;
            } else {
                return;
            }
        }
        self.sound_cues.push(cue);
    }

    /// Whether any one-shot sound cues are waiting to be drained.
    pub fn has_sound_cues(&self) -> bool {
        !self.sound_cues.is_empty()
    }

    /// Take every queued one-shot sound cue since the last call.
    pub fn drain_sound_cues(&mut self) -> Vec<SoundCue> {
        self.sound_cues_stale = 0;
        std::mem::take(&mut self.sound_cues)
    }

    pub(crate) fn clear_sound_cues(&mut self) {
        self.sound_cues.clear();
        self.sound_cues_stale = 0;
    }

    /// The lowest live entity id with a `camera3d` component.
    pub fn active_camera3d(&self) -> Option<EntityId> {
        self.entities_with(&["camera3d"]).next()
    }

    /// The lowest live `effective_enabled` entity carrying `audio_listener`
    /// with `active == true`, falling back to [`Self::active_camera3d`].
    pub fn active_audio_listener(&self) -> Option<EntityId> {
        self.entities_with(&["audio_listener"])
            .find(|&id| {
                self.effective_enabled(id)
                    && self.field(id, "audio_listener", "active") == Some(&Value::Bool(true))
            })
            .or_else(|| self.active_camera3d())
    }

    /// One entity as plain data.
    pub fn entity_info(&self, id: EntityId) -> Option<EntityInfo> {
        let entity = self.state.alive(id)?;
        let components = entity
            .components
            .iter()
            .filter_map(|(name, values)| {
                let def = self.defs.components.get(name)?;
                let fields = def
                    .fields
                    .iter()
                    .zip(values)
                    .map(|(field, value)| (field.name.clone(), value.clone()))
                    .collect();
                Some((name.clone(), fields))
            })
            .collect();
        Some(EntityInfo {
            id,
            name: entity.name.clone(),
            visible: entity.visible,
            enabled: entity.enabled,
            persistent: entity.persistent,
            parent: entity.parent,
            children: entity.children.clone(),
            prefab: entity.prefab.clone(),
            behaviours: entity.behaviours.clone(),
            components,
        })
    }

    /// Create an entity with no components. With no parent it stands apart
    /// from the scene and outlives scene changes. Refused on a client.
    pub fn create_entity(&mut self, parent: Option<EntityId>) -> Result<EntityId, String> {
        self.authority("create an entity")?;
        self.check_parent(parent)?;
        let id = self.state.allocate();
        self.state.insert(id, parent);
        self.caches.borrow_mut().mark_names_dirty();
        Ok(id)
    }

    /// Give an entity a component with its default values. Does nothing if
    /// the entity already has it. On a client, only a component that is not
    /// replicated.
    pub fn insert_component(&mut self, id: EntityId, component: &str) -> Result<(), String> {
        let def = self
            .defs
            .components
            .get(component)
            .ok_or_else(|| format!("unknown component `{component}`"))?;
        self.may_write(def)?;
        let entity = self
            .state
            .entities
            .get_mut(&id)
            .filter(|entity| !entity.removing)
            .ok_or_else(|| format!("no entity {id}"))?;
        let inserted = !entity.components.contains_key(component);
        entity
            .components
            .entry(component.to_string())
            .or_insert_with(|| def.defaults());
        if inserted {
            let mut caches = self.caches.borrow_mut();
            caches.mark_names_dirty();
            if component == TRANSFORM {
                caches.mark_transform_2d_dirty(&self.state, id);
            } else if component == TRANSFORM3D {
                caches.mark_transform_3d_dirty(&self.state, id);
            } else if component == COLLIDER3D || component == WALK_SURFACE {
                caches.mark_spatial3d_dirty();
            }
        }
        Ok(())
    }

    /// Build an entity from a prefab. With no parent it stands apart from
    /// the scene and outlives scene changes. Its `spawned` events are
    /// delivered in the next step. Refused on a client.
    pub fn spawn(&mut self, prefab: &str, parent: Option<EntityId>) -> Result<EntityId, String> {
        self.authority("spawn an entity")?;
        if !self.defs.prefabs.contains_key(prefab) {
            return Err(format!("unknown prefab `{prefab}`"));
        }
        self.check_parent(parent)?;
        let id = self.state.allocate();
        self.build(id, parent, prefab, &Vec::new(), None);
        Ok(id)
    }

    /// Remove an entity and its children. Returns whether it existed. The
    /// root entity cannot be removed, and a client removes nothing.
    pub fn remove(&mut self, id: EntityId) -> bool {
        if !self.role.is_authority() || id == self.state.root || !self.contains(id) {
            return false;
        }
        self.remove_tree(id, None);
        true
    }

    /// Replace the current scene with `prefab`, now. Scripts ask for this
    /// with `load_scene`, which takes effect when the next step starts.
    /// Refused on a client.
    pub fn load_scene(&mut self, prefab: &str) -> Result<(), String> {
        self.authority("change scene")?;
        if !self.defs.prefabs.contains_key(prefab) {
            return Err(format!("unknown prefab `{prefab}`"));
        }
        if let Some(old) = self.state.scene.take() {
            self.remove_tree(old, None);
        }
        self.clear_sound_cues();
        let id = self.state.allocate();
        self.state.scene = Some(id);
        self.state.scene_name = Some(prefab.to_string());
        let root = self.state.root;
        self.state.insert(id, Some(root));
        self.build_onto_inner(id, prefab, &Vec::new(), None, Some(root));
        self.invalidate_caches();
        let payload = vec![Value::Str(prefab.to_string())];
        self.enqueue(crate::defs::SCENE_LOADED, Target::Broadcast, payload, None);
        Ok(())
    }

    /// Refuse to `do_what` on a client, whose entities are the server's.
    fn authority(&self, do_what: &str) -> Result<(), String> {
        match self.role.is_authority() {
            true => Ok(()),
            false => Err(format!(
                "a client cannot {do_what}: its entities are the server's"
            )),
        }
    }

    /// Refuse a write to a replicated component on a client.
    fn may_write(&self, component: &RecordDef) -> Result<(), String> {
        match self.role.is_authority() || !component.replicated {
            true => Ok(()),
            false => Err(format!(
                "`{}` is replicated: on a client only the server changes it",
                component.name
            )),
        }
    }

    fn check_parent(&self, parent: Option<EntityId>) -> Result<(), String> {
        match parent {
            Some(id) if !self.contains(id) => Err(format!("no entity {id}")),
            _ => Ok(()),
        }
    }

    /// Create entity `id` from `prefab` with `overrides` on top, then send
    /// `spawned` to each entity created. `cause` is the event whose handler
    /// asked for it, if one did.
    pub(crate) fn build(
        &mut self,
        id: EntityId,
        parent: Option<EntityId>,
        prefab: &str,
        overrides: &Overrides,
        cause: Option<Cause<'_>>,
    ) {
        let effective_parent = if self
            .defs
            .prefabs
            .get(prefab)
            .and_then(|def| expand(&self.defs, &def.name))
            .is_some_and(|(authored, _)| authored.persistent)
        {
            Some(self.state.root)
        } else {
            parent
        };
        self.state.insert(id, effective_parent);
        let root = self.state.root;
        self.build_onto_inner(id, prefab, overrides, cause, Some(root));
    }

    /// As [`Self::build`], for an entity that already exists.
    pub(crate) fn build_onto(
        &mut self,
        id: EntityId,
        prefab: &str,
        overrides: &Overrides,
        cause: Option<Cause<'_>>,
    ) {
        self.build_onto_inner(id, prefab, overrides, cause, None);
    }

    fn build_onto_inner(
        &mut self,
        id: EntityId,
        prefab: &str,
        overrides: &Overrides,
        cause: Option<Cause<'_>>,
        hoist_persistent_to: Option<EntityId>,
    ) {
        let Some((authored, too_deep)) = expand(&self.defs, prefab) else {
            return;
        };
        let mut created = vec![id];
        let origin = Origin {
            root: id,
            path: Vec::new(),
        };
        self.state
            .instantiate(id, &authored, &origin, &mut created, hoist_persistent_to);
        if let Some(entity) = self.state.entities.get_mut(&id) {
            apply_components(&self.defs, &mut entity.components, overrides);
        }
        {
            let mut caches = self.caches.borrow_mut();
            caches.mark_names_dirty();
            caches.mark_transform_2d_dirty(&self.state, id);
            caches.mark_transform_3d_dirty(&self.state, id);
            caches.mark_flags_dirty(&self.state, id);
        }
        if too_deep {
            let file = self
                .defs
                .prefabs
                .get(prefab)
                .map_or("", |def| def.file.as_str());
            self.diagnostics.push(
                crate::DiagnosticKind::Content,
                file,
                None,
                format!(
                    "prefab `{prefab}` nests entities deeper than {MAX_PREFAB_DEPTH} levels; the deeper ones were not created"
                ),
            );
        }
        for id in created {
            if self.handles(id, SPAWNED) {
                self.enqueue(SPAWNED, Target::Entity(id), Vec::new(), cause);
            }
        }
    }

    /// Mark `id` and everything below it as removed, and send `removed` to
    /// each, children first.
    pub(crate) fn remove_tree(&mut self, id: EntityId, cause: Option<Cause<'_>>) {
        let mut order = Vec::new();
        self.state.mark_removing(id, &mut order);
        self.state.prune_contacts(&order);
        {
            let mut caches = self.caches.borrow_mut();
            caches.mark_names_dirty();
            for &removed_id in &order {
                caches.evict_entity(removed_id);
            }
        }
        for id in order {
            if self.handles(id, REMOVED) {
                self.enqueue(REMOVED, Target::Entity(id), Vec::new(), cause);
            }
        }
    }

    /// Whether a behaviour attached to `id` handles `event` in this
    /// world's role.
    pub(crate) fn handles(&self, id: EntityId, event: &str) -> bool {
        self.state.entities.get(&id).is_some_and(|entity| {
            entity.behaviours.iter().any(|name| {
                self.defs.behaviours.get(name).is_some_and(|behaviour| {
                    self.role.runs(behaviour.side) && behaviour.events.contains(event)
                })
            })
        })
    }

    /// Delete the entities removed during the step.
    pub(crate) fn finish_removals(&mut self) {
        let removed: Vec<EntityId> = self
            .state
            .entities
            .iter()
            .filter(|(_, entity)| entity.removing)
            .map(|(id, _)| *id)
            .collect();
        for id in &removed {
            let Some(entity) = self.state.entities.remove(id) else {
                continue;
            };
            if let Some(parent) = entity
                .parent
                .and_then(|id| self.state.entities.get_mut(&id))
            {
                parent.children.retain(|child| child != id);
            }
            if self.state.scene == Some(*id) {
                self.state.scene = None;
                self.state.scene_name = None;
            }
        }
        if !removed.is_empty() {
            self.state.prune_contacts(&removed);
            let mut caches = self.caches.borrow_mut();
            caches.mark_names_dirty();
            for id in removed {
                caches.evict_entity(id);
            }
        }
    }
}

/// The handler call an effect came from: the event being handled, and the
/// entity, behaviour and script line that asked.
#[derive(Clone, Copy)]
pub(crate) struct Cause<'a> {
    pub link: usize,
    pub entity: EntityId,
    pub behaviour: &'a str,
    pub line: u32,
}

impl Entity {
    pub(crate) fn new(parent: Option<EntityId>) -> Self {
        Self {
            parent,
            children: Vec::new(),
            name: None,
            visible: true,
            enabled: true,
            persistent: false,
            prefab: None,
            origin: None,
            behaviours: Vec::new(),
            components: BTreeMap::new(),
            removing: false,
        }
    }
}

impl State {
    pub fn allocate(&mut self) -> EntityId {
        let id = EntityId(self.next_id);
        self.next_id += 1;
        id
    }

    pub(crate) fn insert(&mut self, id: EntityId, parent: Option<EntityId>) {
        if let Some(parent) = parent.and_then(|id| self.entities.get_mut(&id)) {
            parent.children.push(id);
        }
        self.entities.insert(id, Entity::new(parent));
    }

    fn has_live_persistent(&self, name: &str) -> bool {
        self.entities.values().any(|entity| {
            !entity.removing && entity.persistent && entity.name.as_deref() == Some(name)
        })
    }

    fn has_live_persistent_unnamed(&self, prefab: Option<&str>, path: &[OriginStep]) -> bool {
        self.entities.values().any(|entity| {
            !entity.removing
                && entity.persistent
                && entity.name.is_none()
                && entity.prefab.as_deref() == prefab
                && entity
                    .origin
                    .as_ref()
                    .is_some_and(|origin| origin.path.as_slice() == path)
        })
    }

    /// Make `id` the entity `authored` describes, creating its children
    /// below it. Every entity created is added to `created`, parent before
    /// child. When `hoist_persistent_to` is `Some(root)`, `persistent: true`
    /// children are attached directly under `root` and deduplicated by `name`
    /// against already-living persistent entities.
    pub(crate) fn instantiate(
        &mut self,
        id: EntityId,
        authored: &Authored,
        origin: &Origin,
        created: &mut Vec<EntityId>,
        hoist_persistent_to: Option<EntityId>,
    ) {
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.prefab = authored.prefab.clone();
            entity.name = authored.name.clone();
            entity.visible = authored.visible;
            entity.enabled = authored.enabled;
            entity.persistent = authored.persistent;
            entity.origin = Some(origin.clone());
            entity.components.extend(authored.components.clone());
            for behaviour in &authored.behaviours {
                if !entity.behaviours.contains(behaviour) {
                    entity.behaviours.push(behaviour.clone());
                }
            }
        }
        for (step, child) in child_steps(&authored.children) {
            let child_path = origin.child(step);
            if child.persistent
                && let Some(persist_parent) = hoist_persistent_to
            {
                if let Some(ref name) = child.name {
                    if self.has_live_persistent(name) {
                        continue;
                    }
                } else if self.has_live_persistent_unnamed(child.prefab.as_deref(), &child_path.path)
                {
                    continue;
                }
                let child_id = self.allocate();
                self.insert(child_id, Some(persist_parent));
                created.push(child_id);
                let child_origin = if child.prefab.is_some() {
                    Origin {
                        root: child_id,
                        path: child_path.path,
                    }
                } else {
                    child_path
                };
                self.instantiate(child_id, child, &child_origin, created, None);
            } else {
                let child_id = self.allocate();
                self.insert(child_id, Some(id));
                created.push(child_id);
                self.instantiate(child_id, child, &child_path, created, hoist_persistent_to);
            }
        }
    }

    /// Mark `id` and its descendants, listing each newly marked entity after
    /// its children. A removed entity is hidden at once, so its parent stops
    /// listing it now; it keeps its own parent, for its place in the world
    /// while it handles `removed`.
    pub(crate) fn mark_removing(&mut self, id: EntityId, order: &mut Vec<EntityId>) {
        if let Some(parent) = self.alive(id).and_then(|entity| entity.parent)
            && let Some(parent) = self.entities.get_mut(&parent)
        {
            parent.children.retain(|child| *child != id);
        }
        let mut stack = vec![(id, false)];
        while let Some((id, children_done)) = stack.pop() {
            let Some(entity) = self.entities.get_mut(&id).filter(|entity| !entity.removing) else {
                continue;
            };
            if children_done {
                entity.removing = true;
                order.push(id);
            } else {
                stack.push((id, true));
                stack.extend(entity.children.iter().rev().map(|child| (*child, false)));
            }
        }
    }

    /// Remove any stored 2D contacts belonging to or pointing at an entity in `ids`.
    pub(crate) fn prune_contacts(&mut self, ids: &[EntityId]) {
        if ids.is_empty() || self.contacts.is_empty() {
            return;
        }
        for id in ids {
            self.contacts.remove(id);
        }
        self.contacts.retain(|_, list| {
            list.retain(|contact| !ids.contains(&contact.other));
            !list.is_empty()
        });
    }
}

fn local_transform(entity: &Entity) -> Option<Transform> {
    // The engine declares `transform` as position, rotation, scale.
    let values = entity.components.get(TRANSFORM)?;
    let (px, py) = values.first()?.as_vec2()?;
    let rotation = values.get(1)?.as_f64()?;
    let (sx, sy) = values.get(2)?.as_vec2()?;
    Some(Transform {
        position: Vec2::new(px as f32, py as f32),
        rotation: rotation as f32,
        scale: Vec2::new(sx as f32, sy as f32),
    })
}

fn local_transform3d(entity: &Entity) -> Option<Transform3d> {
    let values = entity.components.get(TRANSFORM3D)?;
    let vector = |index| {
        let value: &Value = values.get(index)?;
        let (x, y, z) = value.as_vec3()?;
        Some(Vec3::new(x as f32, y as f32, z as f32))
    };
    Some(Transform3d {
        position: vector(0)?,
        rotation: vector(1)?,
        scale: vector(2)?,
    })
}

impl Origin {
    /// The place of this entity's child at `step`.
    pub(crate) fn child(&self, step: OriginStep) -> Origin {
        let mut path = self.path.clone();
        path.push(step);
        Origin {
            root: self.root,
            path,
        }
    }
}

/// Pair each child in `children` with its [`OriginStep`], in authored order.
///
/// Keyed children use [`OriginStep::Key`]. Unkeyed children use
/// [`OriginStep::Index`] counting `0, 1, 2, ...` among unkeyed siblings only,
/// so adding, removing, or reordering keyed siblings does not shift unkeyed
/// siblings, and prefabs without keys match by array index identically.
pub(crate) fn child_steps(children: &[Authored]) -> Vec<(OriginStep, &Authored)> {
    let mut out = Vec::with_capacity(children.len());
    let mut seen_keys = BTreeSet::new();
    let mut unkeyed = 0u32;
    for child in children {
        let step = match &child.key {
            Some(key) if seen_keys.insert(key.as_str()) => OriginStep::Key(key.clone()),
            _ => {
                let index = unkeyed;
                unkeyed += 1;
                OriginStep::Index(index)
            }
        };
        out.push((step, child));
    }
    out
}

/// The entity a prefab describes once every prefab it names has been
/// applied: what its files say it is, before the game changes anything.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Authored {
    /// Optional sibling key for stable hot-reload matching.
    pub key: Option<String>,
    /// The outermost prefab applied to this entity.
    pub prefab: Option<String>,
    pub name: Option<String>,
    pub visible: bool,
    pub enabled: bool,
    pub persistent: bool,
    /// Component name to field values, in the declaration's field order.
    pub components: BTreeMap<String, Vec<Value>>,
    /// Behaviours, in attachment order.
    pub behaviours: Vec<String>,
    pub children: Vec<Authored>,
}

impl Default for Authored {
    fn default() -> Self {
        Self {
            key: None,
            prefab: None,
            name: None,
            visible: true,
            enabled: true,
            persistent: false,
            components: BTreeMap::new(),
            behaviours: Vec::new(),
            children: Vec::new(),
        }
    }
}

/// Work out the entity `prefab` describes, and whether it nests entities
/// too deep for all of them to be included. `None` for an unknown prefab.
pub(crate) fn expand(defs: &Definitions, prefab: &str) -> Option<(Authored, bool)> {
    let (name, _) = defs.prefabs.get_key_value(prefab)?;
    let mut expander = Expander {
        defs,
        path: Vec::new(),
        too_deep: false,
    };
    let mut authored = Authored::default();
    expander.apply_prefab(&mut authored, name, 0);
    Some((authored, expander.too_deep))
}

/// Lay component values over a set of components: each named component is
/// added with its defaults if absent, then each field given is set.
pub(crate) fn apply_components(
    defs: &Definitions,
    components: &mut BTreeMap<String, Vec<Value>>,
    given: &Overrides,
) {
    for (name, fields) in given {
        let Some(def) = defs.components.get(name) else {
            continue;
        };
        let values = components
            .entry(name.clone())
            .or_insert_with(|| def.defaults());
        for (index, value) in fields {
            if let Some(slot) = values.get_mut(*index) {
                *slot = value.clone();
            }
        }
    }
}

/// Turns prefab nodes into authored entities.
struct Expander<'a> {
    defs: &'a Definitions,
    /// The prefabs being applied, outermost first, to stop a prefab that
    /// contains itself.
    path: Vec<&'a str>,
    too_deep: bool,
}

impl<'a> Expander<'a> {
    fn apply_prefab(&mut self, out: &mut Authored, prefab: &'a str, depth: u32) {
        let Some(def) = self.defs.prefabs.get(prefab) else {
            return;
        };
        if self.path.contains(&prefab) {
            return;
        }
        self.path.push(prefab);
        self.apply_node(out, &def.root, depth);
        self.path.pop();
        out.prefab = Some(prefab.to_string());
    }

    fn apply_node(&mut self, out: &mut Authored, node: &'a PrefabNode, depth: u32) {
        if depth > MAX_PREFAB_DEPTH {
            self.too_deep = true;
            return;
        }
        if let Some(prefab) = &node.prefab {
            self.apply_prefab(out, prefab, depth + 1);
        }
        if let Some(key) = &node.key {
            out.key = Some(key.clone());
        }
        if let Some(name) = &node.name {
            out.name = Some(name.clone());
        }
        if let Some(visible) = node.visible {
            out.visible = visible;
        }
        if let Some(enabled) = node.enabled {
            out.enabled = enabled;
        }
        if let Some(persistent) = node.persistent {
            out.persistent = persistent;
        }
        apply_components(self.defs, &mut out.components, &node.components);
        for behaviour in &node.behaviours {
            self.attach(out, behaviour);
        }
        for child in &node.children {
            let mut authored = Authored::default();
            self.apply_node(&mut authored, child, depth + 1);
            out.children.push(authored);
        }
    }

    /// Attach a behaviour, giving the entity any component the behaviour
    /// needs and the entity lacks. A behaviour that is not loaded is not
    /// attached: an entity never names one. When it loads, a reload finds
    /// the prefab describing more than its entities have, and attaches it.
    fn attach(&mut self, out: &mut Authored, behaviour: &str) {
        if out.behaviours.iter().any(|name| name == behaviour) {
            return;
        }
        let Some(def) = self.defs.behaviours.get(behaviour) else {
            return;
        };
        out.behaviours.push(behaviour.to_string());
        for component in &def.components {
            if let Some(component_def) = self.defs.components.get(component) {
                out.components
                    .entry(component.clone())
                    .or_insert_with(|| component_def.defaults());
            }
        }
    }
}
