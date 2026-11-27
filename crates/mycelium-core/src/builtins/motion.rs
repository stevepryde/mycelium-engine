//! Movement and collision: `motion` moves an entity, `collider` gives it a
//! shape, and one system separates starting overlaps, sweeps each moving
//! entity through a deterministic 2D broadphase (pushing movable solids in its
//! path), and reports touching and post-movement contacts for all colliders.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::shapes::{self, Aabb, Body, Shape, V};
use crate::defs::TRANSFORM;
use crate::{EntityId, FieldType, RecordDef, System, Target, Value, World};

/// One current 2D contact after the latest movement step.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contact2d {
    /// The other entity in contact.
    pub other: EntityId,
    /// Unit normal pointing from `other` towards this entity (e.g. `(0.0, -1.0)` when standing on a floor).
    pub normal: (f64, f64),
    /// Whether `other`'s collider is a trigger.
    pub trigger: bool,
}

pub(crate) const MOTION: &str = "motion";
pub(crate) const COLLIDER: &str = "collider";
pub(crate) const COLLISION: &str = "collision";

/// Gap left between a blocked entity and what blocked it, so the next sweep
/// starts clear of the surface.
const SKIN: f64 = 0.01;
/// Shapes this close count as touching.
const TOUCH: f64 = 2.0 * SKIN;
/// Contacts one entity may resolve in one step; time left after the last is
/// not travelled.
const MAX_CONTACTS: usize = 4;
/// Maximum passes for separating starting solid overlaps at the beginning of a step.
const MAX_SEPARATION_PASSES: usize = 4;
/// Maximum recursive chain depth when one moving solid pushes another.
const MAX_PUSH_DEPTH: usize = 4;

pub(crate) fn install(world: &mut World) {
    let defs = [
        RecordDef::builtin(
            MOTION,
            "Moves the entity by `velocity` every step: canvas units per second, in world space. With a solid `collider`, the move stops at or bounces off static solids and can push other solid colliders that have `motion`.",
            vec![("velocity", FieldType::Vec2, Value::Vec2(0.0, 0.0))],
        ),
        RecordDef::builtin(
            COLLIDER,
            "A shape that touches other colliders, centred on the entity, rotated by its world rotation and scaled by its world scale. A circle when `radius` is above 0, otherwise an oriented box of `size`. A shape with no size, such as one scaled to 0, touches nothing. A collider that is not a `trigger` is solid: an entity with `motion` cannot pass through it, separates from starting overlaps, and (when `bounce` is false) can push other solid colliders that have `motion`. A `trigger` blocks nothing and is never blocked. `bounce`: when this entity's motion hits a solid, its velocity is reflected off the surface; otherwise it stops at the surface and slides along it, keeping its velocity. `touching` is kept by the engine: the colliders touching this one, by ascending id.",
            vec![
                ("size", FieldType::Vec2, Value::Vec2(16.0, 16.0)),
                ("radius", FieldType::Float, Value::Float(0.0)),
                ("trigger", FieldType::Bool, Value::Bool(false)),
                ("bounce", FieldType::Bool, Value::Bool(false)),
                (
                    "touching",
                    FieldType::List(Box::new(FieldType::Entity)),
                    Value::List(Vec::new()),
                ),
            ],
        ),
    ];
    for def in defs {
        world
            .declare_component(def)
            .expect("built-in motion components are valid and declared once");
    }
    world
        .declare_event(RecordDef::builtin(
            COLLISION,
            "This entity started touching `other`. Sent to both entities, once per contact, after the step's movement. `normal` is the unit direction from `other` towards this entity at the contact.",
            vec![
                ("other", FieldType::Entity, Value::Entity(None)),
                ("normal", FieldType::Vec2, Value::Vec2(0.0, 0.0)),
            ],
        ))
        .expect("the built-in collision event is valid and declared once");
    world.add_system(Box::new(Movement));
}

struct Movement;

/// Built-in component field indices resolved once per step so the collision
/// inner loops never perform string-keyed field scans.
#[derive(Clone, Copy)]
struct FieldIndices {
    transform_position: usize,
    transform_rotation: usize,
    transform_scale: usize,
    motion_velocity: usize,
    collider_size: usize,
    collider_radius: usize,
    collider_trigger: usize,
    collider_bounce: usize,
    collider_touching: usize,
}

impl FieldIndices {
    fn resolve(world: &World) -> Option<Self> {
        let comps = &world.defs.components;
        let transform = comps.get(TRANSFORM)?;
        let motion = comps.get(MOTION)?;
        let collider = comps.get(COLLIDER)?;
        Some(Self {
            transform_position: transform.field_index("position")?,
            transform_rotation: transform.field_index("rotation")?,
            transform_scale: transform.field_index("scale")?,
            motion_velocity: motion.field_index("velocity")?,
            collider_size: collider.field_index("size")?,
            collider_radius: collider.field_index("radius")?,
            collider_trigger: collider.field_index("trigger")?,
            collider_bounce: collider.field_index("bounce")?,
            collider_touching: collider.field_index("touching")?,
        })
    }
}

/// Cached world-space collider entry stored in a flat array sorted by ascending
/// `EntityId` (so array index order equals `EntityId` order).
struct Entry {
    id: EntityId,
    body: Body,
    aabb: Aabb,
    trigger: bool,
    bounce: bool,
    has_motion: bool,
    velocity: V,
    velocity_dirty: bool,
    /// World-space translation applied directly to this entity during the step.
    world_delta: V,
    parent_rotation: f64,
    parent_scale: V,
    /// Indices of descendant entries in `entries` (empty for leaf entities).
    descendants: Vec<usize>,
}

/// One enabled entity carrying `motion` + `transform`, in ascending `EntityId`
/// order.
enum Mover {
    Collider(usize),
    Bodyless {
        id: EntityId,
        velocity: V,
        parent_rotation: f64,
        parent_scale: V,
        descendants: Vec<usize>,
    },
}

/// Contacts found this step: each pair once, lower id first, with the
/// normal pointing towards the lower id.
type Contacts = BTreeMap<(EntityId, EntityId), V>;

fn record(contacts: &mut Contacts, me: EntityId, other: EntityId, normal: V) {
    let (key, normal) = if me < other {
        ((me, other), normal)
    } else {
        ((other, me), -normal)
    };
    contacts.entry(key).or_insert(normal);
}

fn clean_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

/// A transform in `f64`.
#[derive(Clone, Copy)]
struct Place {
    position: V,
    rotation: f64,
    scale: V,
}

impl Place {
    const IDENTITY: Place = Place {
        position: V::ZERO,
        rotation: 0.0,
        scale: V { x: 1.0, y: 1.0 },
    };

    /// `child`, relative to `self`, in the space `self` is in.
    fn then(&self, child: &Place) -> Place {
        let offset = V::new(
            child.position.x * self.scale.x,
            child.position.y * self.scale.y,
        );
        Place {
            position: self.position + offset.rotated(self.rotation),
            rotation: self.rotation + child.rotation,
            scale: V::new(self.scale.x * child.scale.x, self.scale.y * child.scale.y),
        }
    }
}

/// Cached flat item for the 2D X-axis sweep-and-prune broadphase.
#[derive(Clone, Copy)]
struct SapItem {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    idx: usize,
}

impl SapItem {
    #[inline]
    fn from_aabb(aabb: Aabb, idx: usize) -> Self {
        Self {
            min_x: aabb.min_x,
            max_x: aabb.max_x,
            min_y: aabb.min_y,
            max_y: aabb.max_y,
            idx,
        }
    }
}

#[inline]
fn cmp_sap(a: &SapItem, b: &SapItem) -> Ordering {
    a.min_x.total_cmp(&b.min_x).then_with(|| a.idx.cmp(&b.idx))
}

#[derive(Clone, Copy)]
enum SapLoc {
    Regular(usize),
    Large(usize),
}

/// Deterministic 2D sweep-and-prune broadphase on the X axis with Y-interval
/// rejection and a separate bucket for unusually wide obstacles (such as arena
/// walls) so single-entity queries stay tightly bounded.
struct Broadphase {
    /// Regular-span colliders sorted by `(min_x, idx)`.
    regular: Vec<SapItem>,
    /// Unusually wide colliders (span > 4x median) checked directly.
    large: Vec<SapItem>,
    /// Upper bound on X-span among `regular` items (inflated slightly against
    /// floating-point rounding) for O(log N + k) range queries.
    max_regular_span: f64,
    /// Where each entry index lives in `regular` or `large`.
    loc: Vec<SapLoc>,
}

impl Broadphase {
    fn build(entries: &[Entry]) -> Self {
        let n = entries.len();
        if n == 0 {
            return Self {
                regular: Vec::new(),
                large: Vec::new(),
                max_regular_span: 0.0,
                loc: Vec::new(),
            };
        }

        let mut spans: Vec<f64> = entries
            .iter()
            .map(|e| (e.aabb.max_x - e.aabb.min_x).max(0.0))
            .collect();
        let mid = n / 2;
        let median = *spans.select_nth_unstable_by(mid, f64::total_cmp).1;
        let threshold = if median > 0.0 {
            median * 4.0
        } else {
            f64::INFINITY
        };

        let mut regular = Vec::with_capacity(n);
        let mut large = Vec::new();
        let mut max_span = 0.0f64;

        for (idx, entry) in entries.iter().enumerate() {
            let span = (entry.aabb.max_x - entry.aabb.min_x).max(0.0);
            let item = SapItem::from_aabb(entry.aabb, idx);
            if span > threshold {
                large.push(item);
            } else {
                if span > max_span {
                    max_span = span;
                }
                regular.push(item);
            }
        }

        regular.sort_unstable_by(cmp_sap);
        let mut loc = vec![SapLoc::Regular(0); n];
        for (pos, item) in regular.iter().enumerate() {
            loc[item.idx] = SapLoc::Regular(pos);
        }
        for (pos, item) in large.iter().enumerate() {
            loc[item.idx] = SapLoc::Large(pos);
        }

        Self {
            regular,
            large,
            max_regular_span: max_span * (1.0 + 1e-9) + 1e-9,
            loc,
        }
    }

    /// Update one entry's AABB after a pure translation (its X-span is
    /// unchanged, so its regular/large membership stays valid) and locally
    /// restore sorted `min_x` order via insertion steps.
    fn update(&mut self, idx: usize, aabb: Aabb) {
        let item = SapItem::from_aabb(aabb, idx);
        match self.loc[idx] {
            SapLoc::Large(pos) => {
                self.large[pos] = item;
            }
            SapLoc::Regular(mut pos) => {
                let span = (aabb.max_x - aabb.min_x).max(0.0);
                let bound = span * (1.0 + 1e-9) + 1e-9;
                if bound > self.max_regular_span {
                    self.max_regular_span = bound;
                }
                self.regular[pos] = item;
                while pos > 0 && cmp_sap(&self.regular[pos], &self.regular[pos - 1]).is_lt() {
                    self.regular.swap(pos, pos - 1);
                    self.loc[self.regular[pos].idx] = SapLoc::Regular(pos);
                    pos -= 1;
                }
                while pos + 1 < self.regular.len()
                    && cmp_sap(&self.regular[pos + 1], &self.regular[pos]).is_lt()
                {
                    self.regular.swap(pos, pos + 1);
                    self.loc[self.regular[pos].idx] = SapLoc::Regular(pos);
                    pos += 1;
                }
                self.loc[idx] = SapLoc::Regular(pos);
            }
        }
    }

    /// Collect all entry indices (except `exclude`) whose AABB overlaps `q`,
    /// sorted by ascending index (`EntityId` order).
    fn query(&self, q: Aabb, exclude: usize, out: &mut Vec<usize>) {
        out.clear();
        let min_start = q.min_x - self.max_regular_span;
        let lo = self.regular.partition_point(|it| it.min_x < min_start);
        let hi = self.regular.partition_point(|it| it.min_x <= q.max_x);
        for it in &self.regular[lo..hi] {
            if it.idx != exclude
                && it.max_x >= q.min_x
                && it.min_y <= q.max_y
                && q.min_y <= it.max_y
            {
                out.push(it.idx);
            }
        }
        for it in &self.large {
            if it.idx != exclude
                && it.min_x <= q.max_x
                && it.max_x >= q.min_x
                && it.min_y <= q.max_y
                && q.min_y <= it.max_y
            {
                out.push(it.idx);
            }
        }
        out.sort_unstable();
    }

    /// Collect all overlapping `(low_idx, high_idx)` pairs within `margin`,
    /// sorted deterministically by `(low_idx, high_idx)`.
    fn all_pairs(&self, margin: f64, out: &mut Vec<(usize, usize)>) {
        out.clear();
        let reg = &self.regular;
        for i in 0..reg.len() {
            let a = reg[i];
            let limit_x = a.max_x + margin;
            let a_min_y = a.min_y - margin;
            let a_max_y = a.max_y + margin;
            for b in &reg[(i + 1)..] {
                if b.min_x > limit_x {
                    break;
                }
                if b.min_y <= a_max_y && a_min_y <= b.max_y {
                    let pair = if a.idx < b.idx {
                        (a.idx, b.idx)
                    } else {
                        (b.idx, a.idx)
                    };
                    out.push(pair);
                }
            }
        }
        for a in &self.large {
            let q = Aabb {
                min_x: a.min_x - margin,
                min_y: a.min_y - margin,
                max_x: a.max_x + margin,
                max_y: a.max_y + margin,
            };
            let min_start = q.min_x - self.max_regular_span;
            let lo = reg.partition_point(|it| it.min_x < min_start);
            let hi = reg.partition_point(|it| it.min_x <= q.max_x);
            for b in &reg[lo..hi] {
                if b.max_x >= q.min_x && b.min_y <= q.max_y && q.min_y <= b.max_y {
                    let pair = if a.idx < b.idx {
                        (a.idx, b.idx)
                    } else {
                        (b.idx, a.idx)
                    };
                    out.push(pair);
                }
            }
        }
        for i in 0..self.large.len() {
            let a = self.large[i];
            let a_min_x = a.min_x - margin;
            let a_max_x = a.max_x + margin;
            let a_min_y = a.min_y - margin;
            let a_max_y = a.max_y + margin;
            for b in &self.large[(i + 1)..] {
                if b.min_x <= a_max_x
                    && a_min_x <= b.max_x
                    && b.min_y <= a_max_y
                    && a_min_y <= b.max_y
                {
                    let pair = if a.idx < b.idx {
                        (a.idx, b.idx)
                    } else {
                        (b.idx, a.idx)
                    };
                    out.push(pair);
                }
            }
        }
        out.sort_unstable();
    }
}

/// Shift entry `idx` by world-space `delta`, updating its cached body, AABB,
/// broadphase slot, and any descendant collider entries.
fn shift_entry(entries: &mut [Entry], broadphase: &mut Broadphase, idx: usize, delta: V) {
    if delta == V::ZERO || !delta.is_finite() {
        return;
    }
    let e = &mut entries[idx];
    e.world_delta = e.world_delta + delta;
    e.body.center = e.body.center + delta;
    e.aabb = e.aabb.translated(delta);
    let aabb = e.aabb;
    broadphase.update(idx, aabb);

    if !entries[idx].descendants.is_empty() {
        let count = entries[idx].descendants.len();
        for k in 0..count {
            let desc = entries[idx].descendants[k];
            let de = &mut entries[desc];
            de.body.center = de.body.center + delta;
            de.aabb = de.aabb.translated(delta);
            let daabb = de.aabb;
            broadphase.update(desc, daabb);
        }
    }
}

impl System for Movement {
    fn run(&mut self, world: &mut World) {
        let Some(fields) = FieldIndices::resolve(world) else {
            return;
        };
        let dt = world.dt();

        // 1. Gather enabled colliders and movers in ascending EntityId order,
        //    memoizing world transforms once per entity.
        let mut places: HashMap<EntityId, Place> = HashMap::new();
        let mut all_collider_ids: Vec<EntityId> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        let mut id_to_entry: HashMap<EntityId, usize> = HashMap::new();
        let mut mover_entities: Vec<(EntityId, V, Place)> = Vec::new();
        let mut has_any_hierarchy_children = false;

        {
            let mut caches = world.caches.borrow_mut();
            for (&id, entity) in &world.state.entities {
                if entity.removing || !caches.effective_enabled(&world.state, id) {
                    continue;
                }
                let has_collider = entity.components.contains_key(COLLIDER);
                if has_collider {
                    all_collider_ids.push(id);
                }
                let has_transform = entity.components.contains_key(TRANSFORM);
                let motion_values = entity.components.get(MOTION);
                let has_motion = motion_values.is_some();

                if !has_transform || (!has_collider && !has_motion) {
                    continue;
                }

                let parent_place = entity
                    .parent
                    .map_or(Place::IDENTITY, |p| cached_place(world, p, fields, &mut places));
                let own_place = local_place_from_entity(entity, fields);
                let world_place = parent_place.then(&own_place);
                places.insert(id, world_place);

                let velocity = motion_values
                    .and_then(|vals| vals.get(fields.motion_velocity))
                    .and_then(Value::as_vec2)
                    .map_or(V::ZERO, |(x, y)| V::new(x, y));

                if has_motion {
                    mover_entities.push((id, velocity, parent_place));
                    if !entity.children.is_empty() {
                        has_any_hierarchy_children = true;
                    }
                }

                if has_collider
                    && let Some(col_vals) = entity.components.get(COLLIDER)
                    && let Some(entry) = build_entry(
                        id,
                        world_place,
                        parent_place,
                        col_vals,
                        has_motion,
                        velocity,
                        fields,
                    )
                {
                    let idx = entries.len();
                    entries.push(entry);
                    id_to_entry.insert(id, idx);
                    if !entity.children.is_empty() {
                        has_any_hierarchy_children = true;
                    }
                }
            }
        }

        // Populate descendant collider indices only when a moving/colliding
        // entity actually has children (zero cost for flat scenes).
        if has_any_hierarchy_children && !entries.is_empty() {
            for entry in &mut entries {
                if world
                    .state
                    .entities
                    .get(&entry.id)
                    .is_some_and(|e| !e.children.is_empty())
                {
                    entry.descendants = collect_descendant_entries(world, entry.id, &id_to_entry);
                }
            }
        }

        let movers: Vec<Mover> = mover_entities
            .into_iter()
            .map(|(id, velocity, parent_place)| {
                if let Some(&idx) = id_to_entry.get(&id) {
                    Mover::Collider(idx)
                } else {
                    let descendants = if has_any_hierarchy_children
                        && world
                            .state
                            .entities
                            .get(&id)
                            .is_some_and(|e| !e.children.is_empty())
                    {
                        collect_descendant_entries(world, id, &id_to_entry)
                    } else {
                        Vec::new()
                    };
                    Mover::Bodyless {
                        id,
                        velocity,
                        parent_rotation: parent_place.rotation,
                        parent_scale: parent_place.scale,
                        descendants,
                    }
                }
            })
            .collect();

        let mut broadphase = Broadphase::build(&entries);
        let mut contacts = Contacts::new();
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        let mut candidates: Vec<usize> = Vec::new();

        // 2. Separate starting overlaps between solid colliders where at least
        //    one entity carries `motion`. Static-static and trigger pairs are
        //    never separated.
        separate_starting_overlaps(&mut entries, &mut broadphase, &mut contacts, &mut pairs);

        // 3. Sweep each mover in ascending EntityId order.
        let mut bodyless_moves: Vec<(EntityId, V, f64, V)> = Vec::new();
        for mover in movers {
            match mover {
                Mover::Collider(idx) => {
                    move_entry(
                        &mut entries,
                        &mut broadphase,
                        idx,
                        dt,
                        &mut contacts,
                        &mut candidates,
                    );
                }
                Mover::Bodyless {
                    id,
                    velocity,
                    parent_rotation,
                    parent_scale,
                    descendants,
                } => {
                    let delta = velocity * dt;
                    if delta != V::ZERO && delta.is_finite() {
                        bodyless_moves.push((id, delta, parent_rotation, parent_scale));
                        for desc in descendants {
                            let de = &mut entries[desc];
                            de.body.center = de.body.center + delta;
                            de.aabb = de.aabb.translated(delta);
                            let daabb = de.aabb;
                            broadphase.update(desc, daabb);
                        }
                    }
                }
            }
        }

        // 4. Flush world-space translations and bounced velocities back to `World`.
        for (id, delta, parent_rotation, parent_scale) in bodyless_moves {
            apply_translation(world, id, delta, parent_rotation, parent_scale, fields);
        }
        for entry in &entries {
            if entry.world_delta != V::ZERO {
                apply_translation(
                    world,
                    entry.id,
                    entry.world_delta,
                    entry.parent_rotation,
                    entry.parent_scale,
                    fields,
                );
            }
            if entry.velocity_dirty {
                set_velocity(world, entry.id, entry.velocity, fields);
            }
        }

        // 5. Post-movement broadphase pass over ALL enabled colliders (including
        //    static-static pairs): populates `world.state.contacts` (`contacts(id)`)
        //    and ensures all resting contacts (including static-static and pushed
        //    solids) are reflected in `collider.touching` and `collision` events.
        let mut resting: BTreeMap<EntityId, Vec<Contact2d>> = BTreeMap::new();
        broadphase.all_pairs(TOUCH, &mut pairs);
        for &(i, j) in &pairs {
            if let Some(normal) = shapes::resting_contact(&entries[i].body, &entries[j].body, TOUCH)
            {
                let low = entries[i].id;
                let high = entries[j].id;
                record(&mut contacts, low, high, normal);
                resting.entry(low).or_default().push(Contact2d {
                    other: high,
                    normal: (clean_zero(normal.x), clean_zero(normal.y)),
                    trigger: entries[j].trigger,
                });
                resting.entry(high).or_default().push(Contact2d {
                    other: low,
                    normal: (clean_zero(-normal.x), clean_zero(-normal.y)),
                    trigger: entries[i].trigger,
                });
            }
        }
        for list in resting.values_mut() {
            list.sort_by_key(|contact| contact.other);
        }
        world.state.contacts = resting;

        // 6. Update `collider.touching` and send `collision` for newly started pairs.
        update_touching(world, &all_collider_ids, &contacts, fields);
    }
}

/// Whether `a` is an ancestor or descendant of `b` in the entity hierarchy.
#[inline]
fn is_ancestor_or_descendant(entries: &[Entry], a: usize, b: usize) -> bool {
    entries[a].descendants.contains(&b) || entries[b].descendants.contains(&a)
}

/// Resolve starting solid-solid overlaps before movement sweeps.
fn separate_starting_overlaps(
    entries: &mut [Entry],
    broadphase: &mut Broadphase,
    contacts: &mut Contacts,
    pairs: &mut Vec<(usize, usize)>,
) {
    for _ in 0..MAX_SEPARATION_PASSES {
        broadphase.all_pairs(0.0, pairs);
        let mut separated_any = false;
        for &(i, j) in pairs.iter() {
            if entries[i].trigger || entries[j].trigger {
                continue;
            }
            if is_ancestor_or_descendant(entries, i, j) {
                continue;
            }
            let mot_i = entries[i].has_motion;
            let mot_j = entries[j].has_motion;
            if !mot_i && !mot_j {
                continue;
            }
            let g = shapes::gap(&entries[i].body, &entries[j].body);
            if g >= 0.0 {
                continue;
            }
            let normal = shapes::normal(&entries[i].body, &entries[j].body);
            let push_total = -g + SKIN;
            record(contacts, entries[i].id, entries[j].id, normal);
            match (mot_i, mot_j) {
                (true, false) => {
                    shift_entry(entries, broadphase, i, normal * push_total);
                }
                (false, true) => {
                    shift_entry(entries, broadphase, j, -normal * push_total);
                }
                (true, true) => {
                    let half = push_total * 0.5;
                    shift_entry(entries, broadphase, i, normal * half);
                    shift_entry(entries, broadphase, j, -normal * half);
                }
                (false, false) => unreachable!(),
            }
            separated_any = true;
        }
        if !separated_any {
            break;
        }
    }
}

/// Move one collider entry for `dt`, pushing other movable solids when
/// non-bouncing, reflecting on `bounce: true`, sliding otherwise, and recording
/// all crossed triggers and solid contacts.
fn move_entry(
    entries: &mut [Entry],
    broadphase: &mut Broadphase,
    idx: usize,
    dt: f64,
    contacts: &mut Contacts,
    candidates: &mut Vec<usize>,
) {
    let initial_velocity = entries[idx].velocity;
    let me_trigger = entries[idx].trigger;
    let me_bounce = entries[idx].bounce;
    let me_id = entries[idx].id;

    let mut path = initial_velocity;
    let mut velocity = initial_velocity;
    let mut time = dt;
    let mut moved = false;

    for _ in 0..MAX_CONTACTS {
        let delta = path * time;
        if delta == V::ZERO || !delta.is_finite() {
            break;
        }
        let query_aabb = entries[idx].aabb.swept(delta).expanded(TOUCH);
        broadphase.query(query_aabb, idx, candidates);

        let body = entries[idx].body;
        let mut block: Option<(f64, V, usize, bool)> = None;
        if !me_trigger {
            for &other_idx in candidates.iter() {
                if entries[other_idx].trigger || is_ancestor_or_descendant(entries, idx, other_idx)
                {
                    continue;
                }
                let other_body = &entries[other_idx].body;
                let (hit, started_inside) = if shapes::gap(&body, other_body) < 0.0 {
                    let normal = shapes::normal(&body, other_body);
                    ((delta.dot(normal) < 0.0).then_some((0.0, normal)), true)
                } else {
                    (shapes::sweep(&body, delta, other_body), false)
                };
                if let Some((t, normal)) = hit
                    && block.is_none_or(|(first, ..)| t < first)
                {
                    block = Some((t, normal, other_idx, started_inside));
                }
            }
        }

        let travelled = delta * block.map_or(1.0, |(t, ..)| t);
        record_triggers(entries, idx, travelled, candidates, contacts);

        let Some((t, normal, other_idx, started_inside)) = block else {
            shift_entry(entries, broadphase, idx, delta);
            moved = true;
            break;
        };

        record(contacts, me_id, entries[other_idx].id, normal);

        // When a non-bouncing solid sweeps into another solid with `motion`,
        // try to push the other solid out of the way along `-normal`.
        if !me_bounce && !started_inside && entries[other_idx].has_motion {
            let remaining = delta * (1.0 - t);
            let into_dist = (-remaining.dot(normal)).max(0.0);
            if into_dist > 0.0 {
                let push_dir = -normal;
                let mut chain = [usize::MAX; MAX_PUSH_DEPTH + 1];
                chain[0] = idx;
                let pushed = push_entry(
                    entries,
                    broadphase,
                    other_idx,
                    push_dir,
                    into_dist + SKIN,
                    0,
                    &mut chain,
                    contacts,
                );
                if pushed > SKIN {
                    if travelled != V::ZERO {
                        shift_entry(entries, broadphase, idx, travelled);
                        moved = true;
                    }
                    time *= 1.0 - t;
                    continue;
                } else if pushed > 0.0 {
                    // Partial push smaller than `SKIN`: advance up to `SKIN`
                    // clearance behind the pushed solid, then slide.
                    let step_delta = travelled + normal * (SKIN - pushed);
                    if step_delta != V::ZERO {
                        shift_entry(entries, broadphase, idx, step_delta);
                        moved = true;
                    }
                    let into = path.dot(normal);
                    path = path - normal * into;
                    time *= 1.0 - t;
                    continue;
                }
            }
        }

        let step_delta = travelled + normal * SKIN;
        if step_delta != V::ZERO {
            shift_entry(entries, broadphase, idx, step_delta);
            moved = true;
        }
        let into = path.dot(normal);
        if me_bounce {
            path = path - normal * (2.0 * into);
            velocity = path;
        } else {
            path = path - normal * into;
        }
        time *= 1.0 - t;
    }

    if moved {
        let touch_aabb = entries[idx].aabb.expanded(TOUCH);
        broadphase.query(touch_aabb, idx, candidates);
        let body = entries[idx].body;
        for &other_idx in candidates.iter() {
            if shapes::gap(&body, &entries[other_idx].body) <= TOUCH {
                let normal = shapes::normal(&body, &entries[other_idx].body);
                record(contacts, me_id, entries[other_idx].id, normal);
            }
        }
    }

    if me_bounce && velocity != initial_velocity {
        entries[idx].velocity = velocity;
        entries[idx].velocity_dirty = true;
    }
}

/// Push movable solid `idx` along unit direction `dir` by up to `dist`,
/// recursively pushing any movable solids in its path up to `MAX_PUSH_DEPTH`
/// and stopping cleanly against static solids or cycles. Returns the net
/// distance moved along `dir` (`>= 0.0`).
#[allow(clippy::too_many_arguments)]
fn push_entry(
    entries: &mut [Entry],
    broadphase: &mut Broadphase,
    idx: usize,
    dir: V,
    dist: f64,
    depth: usize,
    chain: &mut [usize; MAX_PUSH_DEPTH + 1],
    contacts: &mut Contacts,
) -> f64 {
    if depth >= MAX_PUSH_DEPTH || dist <= 0.0 || !dist.is_finite() || !dir.is_finite() {
        return 0.0;
    }
    chain[depth + 1] = idx;
    let start = entries[idx].body.center;
    let my_id = entries[idx].id;
    let mut remaining_dist = dist;
    let mut local_candidates: Vec<usize> = Vec::new();

    for _ in 0..MAX_CONTACTS {
        if remaining_dist <= 0.0 {
            break;
        }
        let delta = dir * remaining_dist;
        let query_aabb = entries[idx].aabb.swept(delta).expanded(TOUCH);
        broadphase.query(query_aabb, idx, &mut local_candidates);

        let body = entries[idx].body;
        let mut block: Option<(f64, V, usize, bool)> = None;
        for &other_idx in &local_candidates {
            if entries[other_idx].trigger || is_ancestor_or_descendant(entries, idx, other_idx) {
                continue;
            }
            let other_body = &entries[other_idx].body;
            let (hit, started_inside) = if shapes::gap(&body, other_body) < 0.0 {
                let normal = shapes::normal(&body, other_body);
                ((delta.dot(normal) < 0.0).then_some((0.0, normal)), true)
            } else {
                (shapes::sweep(&body, delta, other_body), false)
            };
            if let Some((t, normal)) = hit
                && block.is_none_or(|(first, ..)| t < first)
            {
                block = Some((t, normal, other_idx, started_inside));
            }
        }

        let travelled = delta * block.map_or(1.0, |(t, ..)| t);
        record_triggers(entries, idx, travelled, &local_candidates, contacts);

        let Some((t, normal, obs_idx, started_inside)) = block else {
            shift_entry(entries, broadphase, idx, delta);
            break;
        };

        record(contacts, my_id, entries[obs_idx].id, normal);

        let in_chain = chain[..=(depth + 1)].contains(&obs_idx);
        if !started_inside && !in_chain && entries[obs_idx].has_motion && depth + 1 < MAX_PUSH_DEPTH
        {
            let rem_vec = delta * (1.0 - t);
            let into_obs = (-rem_vec.dot(normal)).max(0.0);
            if into_obs > 0.0 {
                let obs_pushed = push_entry(
                    entries,
                    broadphase,
                    obs_idx,
                    -normal,
                    into_obs + SKIN,
                    depth + 1,
                    chain,
                    contacts,
                );
                if obs_pushed > SKIN {
                    if travelled != V::ZERO {
                        shift_entry(entries, broadphase, idx, travelled);
                    }
                    remaining_dist *= 1.0 - t;
                    continue;
                } else if obs_pushed > 0.0 {
                    let step_delta = travelled + normal * (SKIN - obs_pushed);
                    if step_delta.dot(dir) > 0.0 {
                        shift_entry(entries, broadphase, idx, step_delta);
                    }
                    break;
                }
            }
        }

        let step_delta = travelled + normal * SKIN;
        if step_delta.dot(dir) > 0.0 {
            shift_entry(entries, broadphase, idx, step_delta);
        }
        break;
    }

    chain[depth + 1] = usize::MAX;
    (entries[idx].body.center - start).dot(dir).max(0.0)
}

fn record_triggers(
    entries: &[Entry],
    idx: usize,
    travelled: V,
    candidates: &[usize],
    contacts: &mut Contacts,
) {
    let me_trigger = entries[idx].trigger;
    let me_id = entries[idx].id;
    let body = &entries[idx].body;
    for &other_idx in candidates {
        if !(me_trigger || entries[other_idx].trigger) {
            continue;
        }
        let other_body = &entries[other_idx].body;
        let normal = if shapes::gap(body, other_body) <= TOUCH {
            Some(shapes::normal(body, other_body))
        } else {
            shapes::sweep(body, travelled, other_body).map(|(_, normal)| normal)
        };
        if let Some(normal) = normal {
            record(contacts, me_id, entries[other_idx].id, normal);
        }
    }
}

/// Rewrite each collider's `touching` and send `collision` for each pair
/// that was not touching before.
fn update_touching(
    world: &mut World,
    all_collider_ids: &[EntityId],
    contacts: &Contacts,
    fields: FieldIndices,
) {
    let mut touching_lists: HashMap<EntityId, Vec<Value>> = HashMap::new();
    for &(low, high) in contacts.keys() {
        touching_lists
            .entry(low)
            .or_default()
            .push(Value::Entity(Some(high)));
        touching_lists
            .entry(high)
            .or_default()
            .push(Value::Entity(Some(low)));
    }

    for (&(low, high), &normal) in contacts {
        let was_touching = world
            .state
            .entities
            .get(&low)
            .and_then(|e| e.components.get(COLLIDER))
            .and_then(|v| v.get(fields.collider_touching))
            .and_then(Value::as_list)
            .is_some_and(|list| list.contains(&Value::Entity(Some(high))));
        if was_touching {
            continue;
        }
        for (id, other, normal) in [(low, high, normal), (high, low, -normal)] {
            world
                .send(
                    COLLISION,
                    Target::Entity(id),
                    &[
                        ("other", Value::Entity(Some(other))),
                        (
                            "normal",
                            Value::Vec2(clean_zero(normal.x), clean_zero(normal.y)),
                        ),
                    ],
                )
                .expect("the collision payload matches its declaration");
        }
    }

    for &id in all_collider_ids {
        let new_list = touching_lists.remove(&id);
        let Some(entity) = world.state.entities.get_mut(&id) else {
            continue;
        };
        let Some(col_vals) = entity.components.get_mut(COLLIDER) else {
            continue;
        };
        let Some(slot) = col_vals.get_mut(fields.collider_touching) else {
            continue;
        };
        match new_list {
            None => {
                if let Value::List(existing) = slot
                    && !existing.is_empty()
                {
                    existing.clear();
                }
            }
            Some(mut list) => {
                list.sort_by_key(|value| value.as_entity());
                let wrapped = Value::List(list);
                if *slot != wrapped {
                    *slot = wrapped;
                }
            }
        }
    }
}

fn build_entry(
    id: EntityId,
    world_place: Place,
    parent_place: Place,
    col_vals: &[Value],
    has_motion: bool,
    velocity: V,
    fields: FieldIndices,
) -> Option<Entry> {
    let scale = V::new(world_place.scale.x.abs(), world_place.scale.y.abs());
    let radius = col_vals
        .get(fields.collider_radius)
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let shape = if radius > 0.0 {
        Shape::Circle {
            radius: radius * scale.x.max(scale.y),
        }
    } else {
        let (sx, sy) = col_vals
            .get(fields.collider_size)
            .and_then(Value::as_vec2)
            .unwrap_or_default();
        Shape::box_with_rotation(
            V::new(sx.abs() * scale.x, sy.abs() * scale.y) * 0.5,
            world_place.rotation,
        )
    };
    let sized = match shape {
        Shape::Circle { radius } => radius > 0.0 && radius.is_finite(),
        Shape::Box { half, .. } => half != V::ZERO && half.is_finite(),
    };
    if !sized {
        return None;
    }
    let body = Body {
        center: world_place.position,
        shape,
    };
    let aabb = Aabb::from_body(&body);
    if !aabb.is_finite() {
        return None;
    }
    let trigger = col_vals
        .get(fields.collider_trigger)
        .and_then(Value::as_bool)
        .unwrap_or_default();
    let bounce = col_vals
        .get(fields.collider_bounce)
        .and_then(Value::as_bool)
        .unwrap_or_default();
    Some(Entry {
        id,
        body,
        aabb,
        trigger,
        bounce,
        has_motion,
        velocity,
        velocity_dirty: false,
        world_delta: V::ZERO,
        parent_rotation: parent_place.rotation,
        parent_scale: parent_place.scale,
        descendants: Vec::new(),
    })
}

fn local_place_from_entity(entity: &crate::world::Entity, fields: FieldIndices) -> Place {
    let Some(vals) = entity.components.get(TRANSFORM) else {
        return Place::IDENTITY;
    };
    let position = vals
        .get(fields.transform_position)
        .and_then(Value::as_vec2)
        .map_or(V::ZERO, |(x, y)| V::new(x, y));
    let rotation = vals
        .get(fields.transform_rotation)
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let scale = vals
        .get(fields.transform_scale)
        .and_then(Value::as_vec2)
        .map_or(V::new(1.0, 1.0), |(x, y)| V::new(x, y));
    Place {
        position,
        rotation,
        scale,
    }
}

fn cached_place(
    world: &World,
    id: EntityId,
    fields: FieldIndices,
    memo: &mut HashMap<EntityId, Place>,
) -> Place {
    if let Some(&place) = memo.get(&id) {
        return place;
    }
    let mut chain = Vec::new();
    let mut base = Place::IDENTITY;
    let mut next = Some(id);
    while let Some(curr) = next {
        if let Some(&place) = memo.get(&curr) {
            base = place;
            break;
        }
        let Some(entity) = world.state.entities.get(&curr) else {
            break;
        };
        chain.push(curr);
        next = entity.parent;
    }
    for curr in chain.into_iter().rev() {
        if let Some(entity) = world.state.entities.get(&curr) {
            let local = local_place_from_entity(entity, fields);
            base = base.then(&local);
        }
        memo.insert(curr, base);
    }
    base
}

fn collect_descendant_entries(
    world: &World,
    root: EntityId,
    id_to_entry: &HashMap<EntityId, usize>,
) -> Vec<usize> {
    let mut out = Vec::new();
    let Some(start) = world.state.entities.get(&root) else {
        return out;
    };
    let mut stack: Vec<EntityId> = start.children.clone();
    while let Some(curr) = stack.pop() {
        if let Some(&entry_idx) = id_to_entry.get(&curr) {
            out.push(entry_idx);
        }
        if let Some(entity) = world.state.entities.get(&curr)
            && !entity.removing
        {
            stack.extend(entity.children.iter().copied());
        }
    }
    out
}

fn apply_translation(
    world: &mut World,
    id: EntityId,
    delta: V,
    parent_rotation: f64,
    parent_scale: V,
    fields: FieldIndices,
) {
    let turned = delta.rotated(-parent_rotation);
    let local_delta = V::new(turned.x / parent_scale.x, turned.y / parent_scale.y);
    if !local_delta.is_finite() {
        return;
    }
    let Some(entity) = world
        .state
        .entities
        .get_mut(&id)
        .filter(|entity| !entity.removing)
    else {
        return;
    };
    let Some(vals) = entity.components.get_mut(TRANSFORM) else {
        return;
    };
    let Some(slot) = vals.get_mut(fields.transform_position) else {
        return;
    };
    let Some((x, y)) = slot.as_vec2() else {
        return;
    };
    let nx = x + local_delta.x;
    let ny = y + local_delta.y;
    if !nx.is_finite() || !ny.is_finite() {
        return;
    }
    let next = Value::Vec2(nx, ny);
    if *slot != next {
        *slot = next;
        world
            .caches
            .borrow_mut()
            .mark_transform_2d_dirty(&world.state, id);
    }
}

fn set_velocity(world: &mut World, id: EntityId, velocity: V, fields: FieldIndices) {
    if !velocity.is_finite() {
        return;
    }
    let Some(entity) = world
        .state
        .entities
        .get_mut(&id)
        .filter(|entity| !entity.removing)
    else {
        return;
    };
    let Some(vals) = entity.components.get_mut(MOTION) else {
        return;
    };
    if let Some(slot) = vals.get_mut(fields.motion_velocity) {
        *slot = Value::Vec2(velocity.x, velocity.y);
    }
}
