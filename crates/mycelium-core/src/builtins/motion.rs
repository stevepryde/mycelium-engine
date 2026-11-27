//! Movement and collision: `motion` moves an entity, `collider` gives it a
//! shape, and one system separates starting overlaps, sweeps each moving
//! entity through `sgl-physics`'s 2D spatial broadphase (pushing movable
//! solids in its path), and reports touching and post-movement contacts for
//! all colliders.

use std::collections::{BTreeMap, HashMap};
use std::ops::{Add, Mul, Neg, Sub};

use serde::{Deserialize, Serialize};
use sgl_core::math::Vec2;
use sgl_physics::planar;
use sgl_physics::{
    ALL_LAYERS, Collider, ColliderKind, ColliderSet, Convex, MoverConfig, MoverSettings, Shape,
    Unanswered, World as PhysicsWorld, cast, distance, move_and_collide,
};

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
/// Direct trigger scan threshold for non-trigger movers before falling back to
/// a full `ColliderSet` grid query.
const DIRECT_TRIGGER_SCAN_LIMIT: usize = 16;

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

/// Lightweight 2D `f64` vector for Mycelium's world transforms, velocities,
/// and reflection math.
#[derive(Clone, Copy, Debug, PartialEq)]
struct V2 {
    x: f64,
    y: f64,
}

impl V2 {
    const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    fn from_vec2(v: Vec2) -> Self {
        Self {
            x: f64::from(v.x),
            y: f64::from(v.y),
        }
    }

    #[inline]
    fn to_vec2(self) -> Vec2 {
        Vec2::new(self.x as f32, self.y as f32)
    }

    #[inline]
    fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    #[inline]
    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    #[inline]
    fn unit(self) -> Option<Self> {
        let len = self.length();
        if len == 0.0 || !len.is_finite() {
            return None;
        }
        let u = Self::new(self.x / len, self.y / len);
        u.is_finite().then_some(u)
    }

    /// Rotated by `angle` radians (clockwise on screen with +x right, +y down).
    #[inline]
    fn rotated(self, angle: f64) -> Self {
        if angle == 0.0 {
            return self;
        }
        let (sin, cos) = angle.sin_cos();
        Self::new(self.x * cos - self.y * sin, self.x * sin + self.y * cos)
    }
}

impl Add for V2 {
    type Output = Self;
    #[inline]
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y)
    }
}

impl Sub for V2 {
    type Output = Self;
    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y)
    }
}

impl Mul<f64> for V2 {
    type Output = Self;
    #[inline]
    fn mul(self, factor: f64) -> Self {
        Self::new(self.x * factor, self.y * factor)
    }
}

impl Neg for V2 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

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
    center: V2,
    shape: Shape<Vec2>,
    half_extents: Vec2,
    trigger: bool,
    bounce: bool,
    has_motion: bool,
    velocity: V2,
    velocity_dirty: bool,
    /// World-space translation applied directly to this entity during the step.
    world_delta: V2,
    parent_rotation: f64,
    parent_scale: V2,
    /// Indices of descendant entries in `entries` (empty for leaf entities).
    descendants: Vec<usize>,
}

/// One enabled entity carrying `motion` + `transform`, in ascending `EntityId`
/// order.
enum Mover {
    Collider(usize),
    Bodyless {
        id: EntityId,
        velocity: V2,
        parent_rotation: f64,
        parent_scale: V2,
        descendants: Vec<usize>,
    },
}

/// Contacts found this step: each pair once, lower id first, with the
/// normal pointing towards the lower id.
type Contacts = BTreeMap<(EntityId, EntityId), V2>;

fn record(contacts: &mut Contacts, me: EntityId, other: EntityId, normal: V2) {
    let (key, normal) = if me < other {
        ((me, other), normal)
    } else {
        ((other, me), -normal)
    };
    contacts.entry(key).or_insert(normal);
}

#[inline]
fn clean_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

#[inline]
fn unit_from_f32(v: Vec2, fallback: V2) -> V2 {
    V2::from_vec2(v).unit().unwrap_or(fallback)
}

#[inline]
fn mover_config() -> MoverConfig<Vec2> {
    MoverConfig::new(MoverSettings {
        up: Vec2::NEG_Y,
        skin: SKIN as f32,
        snap_distance: 0.0,
        normal_threshold: 0.7,
        block_epsilon: 1e-4,
    })
}

#[inline]
fn planar_body(entry: &Entry) -> planar::Body {
    planar::Body {
        id: entry.id.0,
        shape: entry.shape,
        position: entry.center.to_vec2(),
        // Rotated boxes are already pre-rotated in `Shape::Convex`, so heading stays identity.
        heading: Vec2::X,
        velocity: Vec2::ZERO,
        spin: 0.0,
        inverse_mass: 0.0,
        inverse_inertia: 0.0,
    }
}

#[inline]
fn aabb_overlaps(min_a: Vec2, max_a: Vec2, min_b: Vec2, max_b: Vec2) -> bool {
    min_a.x <= max_b.x && max_a.x >= min_b.x && min_a.y <= max_b.y && max_a.y >= min_b.y
}

/// Zero-allocation [`sgl_physics::World`] adapter filtering out self,
/// ancestor/descendant entries, and sensors.
struct FilteredWorld<'a> {
    set: &'a ColliderSet<Vec2>,
    entries: &'a [Entry],
    exclude: usize,
}

impl PhysicsWorld<Vec2> for FilteredWorld<'_> {
    fn colliders_near(
        &self,
        min: Vec2,
        max: Vec2,
        visit: &mut dyn FnMut(&Collider<Vec2>),
    ) -> Result<(), Unanswered> {
        self.set.colliders_near(min, max, &mut |collider| {
            if collider.kind == ColliderKind::Sensor {
                return;
            }
            let other = collider.id as usize;
            if other == self.exclude || is_ancestor_or_descendant(self.entries, self.exclude, other)
            {
                return;
            }
            visit(collider);
        })
    }
}

/// A transform in `f64`.
#[derive(Clone, Copy)]
struct Place {
    position: V2,
    rotation: f64,
    scale: V2,
}

impl Place {
    const IDENTITY: Place = Place {
        position: V2::ZERO,
        rotation: 0.0,
        scale: V2 { x: 1.0, y: 1.0 },
    };

    /// `child`, relative to `self`, in the space `self` is in.
    fn then(&self, child: &Place) -> Place {
        let offset = V2::new(
            child.position.x * self.scale.x,
            child.position.y * self.scale.y,
        );
        Place {
            position: self.position + offset.rotated(self.rotation),
            rotation: self.rotation + child.rotation,
            scale: V2::new(self.scale.x * child.scale.x, self.scale.y * child.scale.y),
        }
    }
}

/// Build an `sgl_physics::ColliderSet<Vec2>` sized from the scene's median
/// collider extent.
fn build_collider_set(entries: &[Entry]) -> ColliderSet<Vec2> {
    let cell_size = if entries.is_empty() {
        32.0
    } else {
        let mut extents: Vec<f32> = entries
            .iter()
            .map(|e| e.half_extents.x.max(e.half_extents.y))
            .collect();
        let mid = extents.len() / 2;
        let median = *extents.select_nth_unstable_by(mid, f32::total_cmp).1;
        let size = (median * 4.0).max(32.0);
        if size.is_finite() && size > 0.0 {
            size
        } else {
            32.0
        }
    };
    let mut set = ColliderSet::new(cell_size);
    for (idx, entry) in entries.iter().enumerate() {
        let kind = if entry.trigger {
            ColliderKind::Sensor
        } else {
            ColliderKind::Solid
        };
        set.insert(Collider::new(idx as u64, entry.shape, entry.center.to_vec2()).with_kind(kind));
    }
    set
}

/// Shift entry `idx` by world-space `delta`, updating its cached center,
/// `ColliderSet` position, and any descendant collider entries.
fn shift_entry(
    entries: &mut [Entry],
    collider_set: &mut ColliderSet<Vec2>,
    idx: usize,
    delta: V2,
) {
    if delta == V2::ZERO || !delta.is_finite() {
        return;
    }
    let e = &mut entries[idx];
    e.world_delta = e.world_delta + delta;
    e.center = e.center + delta;
    let pos = e.center.to_vec2();
    collider_set.set_position(idx as u64, pos);

    if !entries[idx].descendants.is_empty() {
        let count = entries[idx].descendants.len();
        for k in 0..count {
            let desc = entries[idx].descendants[k];
            let de = &mut entries[desc];
            de.center = de.center + delta;
            let dpos = de.center.to_vec2();
            collider_set.set_position(desc as u64, dpos);
        }
    }
}

/// Exact `f64` entry fraction for a point at `p` moving by `delta` into a
/// circle of `radius` at the origin.
fn ray_circle_f64(p: V2, delta: V2, radius: f64) -> Option<f64> {
    let a = delta.dot(delta);
    let b = p.dot(delta);
    let c = p.dot(p) - radius * radius;
    if a == 0.0 || c < 0.0 || b >= 0.0 {
        return None;
    }
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    (0.0..=1.0).contains(&t).then_some(t.max(0.0))
}

/// Refine the contact normal (and `t`) to `f64` precision for a winning
/// `sgl-physics` hit involving a curved ball-vs-ball or ball-vs-corner pair,
/// where `sgl-physics`'s `f32` GJK slop slightly tilts curved normals.
fn refine_round_contact(
    me: &Entry,
    other: &Entry,
    delta: V2,
    t: f64,
    normal: V2,
) -> (f64, V2) {
    match (me.shape, other.shape) {
        (Shape::Ball { radius: r1 }, Shape::Ball { radius: r2 }) => {
            let p = me.center - other.center;
            let reach = f64::from(r1) + f64::from(r2);
            if let Some(exact_t) = ray_circle_f64(p, delta, reach)
                && let Some(exact_n) = (p + delta * exact_t).unit()
            {
                return (exact_t, exact_n);
            }
        }
        (Shape::Ball { radius }, Shape::Box { half })
            if normal.x.abs() > 1e-4 && normal.y.abs() > 1e-4 =>
        {
            // Flat box faces already have exact axis-aligned normals; only refine corner hits.
            let hit_rel = (me.center + delta * t) - other.center;
            let corner = V2::new(
                f64::from(half.x).copysign(hit_rel.x),
                f64::from(half.y).copysign(hit_rel.y),
            );
            let from = (me.center - other.center) - corner;
            if let Some(exact_t) = ray_circle_f64(from, delta, f64::from(radius))
                && let Some(exact_n) = (from + delta * exact_t).unit()
                && exact_n.x * corner.x >= 0.0
                && exact_n.y * corner.y >= 0.0
            {
                return (exact_t, exact_n);
            }
        }
        (Shape::Box { half }, Shape::Ball { radius })
            if normal.x.abs() > 1e-4 && normal.y.abs() > 1e-4 =>
        {
            let hit_rel = other.center - (me.center + delta * t);
            let corner = V2::new(
                f64::from(half.x).copysign(hit_rel.x),
                f64::from(half.y).copysign(hit_rel.y),
            );
            let from = (other.center - me.center) - corner;
            if let Some(exact_t) = ray_circle_f64(from, -delta, f64::from(radius))
                && let Some(exact_n) = (from - delta * exact_t).unit()
                && exact_n.x * corner.x >= 0.0
                && exact_n.y * corner.y >= 0.0
            {
                return (exact_t, -exact_n);
            }
        }
        _ => {}
    }
    (t, normal)
}

/// Unit contact normal pointing from `other` (`j`) towards `me` (`i`) when
/// `me` and `other` are within `touch`, or `None` if separated.
///
/// When `require_box_face_overlap` is true, two axis-aligned boxes must
/// overlap strictly along at least one axis so diagonally separated corner
/// neighbours (or a ledge a box has walked past) do not report phantom
/// contacts.
fn contact_normal_within(
    me: &Entry,
    other: &Entry,
    other_collider: &Collider<Vec2>,
    touch: f64,
    require_box_face_overlap: bool,
) -> Option<V2> {
    let sep = distance(&me.shape, me.center.to_vec2(), other_collider)?;
    if f64::from(sep.distance) > touch {
        return None;
    }
    if require_box_face_overlap
        && let (Shape::Box { half: ha }, Shape::Box { half: hb }) = (me.shape, other.shape)
    {
        let d = me.center - other.center;
        let gx = d.x.abs() - (f64::from(ha.x) + f64::from(hb.x));
        let gy = d.y.abs() - (f64::from(ha.y) + f64::from(hb.y));
        if gx >= 0.0 && gy >= 0.0 {
            return None;
        }
    }
    let fallback = (me.center - other.center)
        .unit()
        .unwrap_or(V2::new(0.0, 1.0));
    if sep.distance > 0.0 {
        return Some(unit_from_f32(sep.normal, fallback));
    }
    // Touching or overlapping: use `planar::manifold` from `other` toward `me`.
    if let Some(m) = planar::manifold(&planar_body(other), &planar_body(me)) {
        return Some(unit_from_f32(m.normal, fallback));
    }
    Some(fallback)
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
        let mut trigger_indices: Vec<usize> = Vec::new();
        let mut mover_entities: Vec<(EntityId, V2, Place)> = Vec::new();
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
                    .map_or(V2::ZERO, |(x, y)| V2::new(x, y));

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
                    if entry.trigger {
                        trigger_indices.push(idx);
                    }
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

        let mut collider_set = build_collider_set(&entries);
        let mut contacts = Contacts::new();
        let mut scratch: Vec<usize> = Vec::new();

        // 2. Separate starting overlaps between solid colliders where at least
        //    one entity carries `motion`. Static-static and trigger pairs are
        //    never separated.
        separate_starting_overlaps(&mut entries, &mut collider_set, &mut contacts, &mut scratch);

        // 3. Sweep each mover in ascending EntityId order.
        let mover_count = movers.len();
        let mut bodyless_moves: Vec<(EntityId, V2, f64, V2)> = Vec::new();
        for (mover_pos, mover) in movers.into_iter().enumerate() {
            let has_later_movers = mover_pos + 1 < mover_count;
            match mover {
                Mover::Collider(idx) => {
                    move_entry(
                        &mut entries,
                        &mut collider_set,
                        &trigger_indices,
                        idx,
                        dt,
                        has_later_movers,
                        &mut contacts,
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
                    if delta != V2::ZERO && delta.is_finite() {
                        bodyless_moves.push((id, delta, parent_rotation, parent_scale));
                        for desc in descendants {
                            let de = &mut entries[desc];
                            de.center = de.center + delta;
                            let dpos = de.center.to_vec2();
                            collider_set.set_position(desc as u64, dpos);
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
            if entry.world_delta != V2::ZERO {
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
        let touch_pad = Vec2::splat(TOUCH as f32);
        for i in 0..entries.len() {
            let pos_i = entries[i].center.to_vec2();
            let half_i = entries[i].half_extents;
            let q_min = pos_i - half_i - touch_pad;
            let q_max = pos_i + half_i + touch_pad;
            let _ = collider_set.colliders_near(q_min, q_max, &mut |col_j| {
                let j = col_j.id as usize;
                if j <= i {
                    return;
                }
                let half_j = entries[j].half_extents;
                if !aabb_overlaps(
                    q_min,
                    q_max,
                    col_j.position - half_j,
                    col_j.position + half_j,
                ) {
                    return;
                }
                if let Some(normal) =
                    contact_normal_within(&entries[i], &entries[j], col_j, TOUCH, true)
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
            });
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
    collider_set: &mut ColliderSet<Vec2>,
    contacts: &mut Contacts,
    candidates: &mut Vec<usize>,
) {
    let n = entries.len();
    for _ in 0..MAX_SEPARATION_PASSES {
        let mut separated_any = false;
        for i in 0..n {
            if entries[i].trigger || !entries[i].has_motion {
                continue;
            }
            let pos_i = entries[i].center.to_vec2();
            let half_i = entries[i].half_extents;
            let min_i = pos_i - half_i;
            let max_i = pos_i + half_i;

            candidates.clear();
            let _ = collider_set.colliders_near(min_i, max_i, &mut |col_j| {
                if col_j.kind == ColliderKind::Sensor {
                    return;
                }
                let j = col_j.id as usize;
                if j == i || (entries[j].has_motion && j < i) {
                    return;
                }
                let half_j = entries[j].half_extents;
                if !aabb_overlaps(
                    min_i,
                    max_i,
                    col_j.position - half_j,
                    col_j.position + half_j,
                ) {
                    return;
                }
                if is_ancestor_or_descendant(entries, i, j) {
                    return;
                }
                candidates.push(j);
            });

            for &j in candidates.iter() {
                let Some(manifold) =
                    planar::manifold(&planar_body(&entries[j]), &planar_body(&entries[i]))
                else {
                    continue;
                };
                if manifold.depth <= 0.0 || !manifold.depth.is_finite() {
                    continue;
                }
                let fallback = (entries[i].center - entries[j].center)
                    .unit()
                    .unwrap_or(V2::new(0.0, 1.0));
                let normal = unit_from_f32(manifold.normal, fallback);
                let push_total = f64::from(manifold.depth) + SKIN;
                record(contacts, entries[i].id, entries[j].id, normal);
                if entries[j].has_motion {
                    let half = push_total * 0.5;
                    shift_entry(entries, collider_set, i, normal * half);
                    shift_entry(entries, collider_set, j, -normal * half);
                } else {
                    shift_entry(entries, collider_set, i, normal * push_total);
                }
                separated_any = true;
            }
        }
        if !separated_any {
            break;
        }
    }
}

/// Move one collider entry for `dt`, pushing other movable solids when
/// non-bouncing, reflecting on `bounce: true`, sliding otherwise, and recording
/// all crossed triggers and solid contacts.
#[allow(clippy::too_many_arguments)]
fn move_entry(
    entries: &mut [Entry],
    collider_set: &mut ColliderSet<Vec2>,
    trigger_indices: &[usize],
    idx: usize,
    dt: f64,
    has_later_movers: bool,
    contacts: &mut Contacts,
) {
    let initial_velocity = entries[idx].velocity;
    let me_trigger = entries[idx].trigger;
    let me_bounce = entries[idx].bounce;
    let me_id = entries[idx].id;

    let mut path = initial_velocity;
    let mut velocity = initial_velocity;
    let mut time = dt;
    let mut moved = false;

    if me_trigger {
        let delta = path * time;
        if delta != V2::ZERO && delta.is_finite() {
            record_triggers(entries, collider_set, trigger_indices, idx, delta, contacts);
            shift_entry(entries, collider_set, idx, delta);
            moved = true;
        }
    } else {
        let config = mover_config();
        for _ in 0..MAX_CONTACTS {
            let delta = path * time;
            if delta == V2::ZERO || !delta.is_finite() {
                break;
            }
            let pos_f = entries[idx].center.to_vec2();
            let delta_f = delta.to_vec2();
            if !pos_f.is_finite() || !delta_f.is_finite() || !(pos_f + delta_f).is_finite() {
                break;
            }
            let shape = entries[idx].shape;
            let (moved_f, hit) = {
                let filter = FilteredWorld {
                    set: collider_set,
                    entries,
                    exclude: idx,
                };
                match move_and_collide(&shape, pos_f, delta_f, &filter, ALL_LAYERS, &config) {
                    Ok(result) => result,
                    Err(_) => break,
                }
            };

            let Some(hit) = hit else {
                if delta_f != Vec2::ZERO && moved_f == Vec2::ZERO {
                    break;
                }
                record_triggers(entries, collider_set, trigger_indices, idx, delta, contacts);
                shift_entry(entries, collider_set, idx, delta);
                moved = true;
                break;
            };

            let other_idx = hit.id as usize;
            let fallback = (-delta).unit().unwrap_or(V2::new(0.0, 1.0));
            let raw_t = f64::from(hit.t).clamp(0.0, 1.0);
            let raw_normal = unit_from_f32(hit.normal, fallback);
            let (t, normal) =
                refine_round_contact(&entries[idx], &entries[other_idx], delta, raw_t, raw_normal);
            let travelled = delta * t;

            record_triggers(
                entries,
                collider_set,
                trigger_indices,
                idx,
                travelled,
                contacts,
            );
            record(contacts, me_id, entries[other_idx].id, normal);

            let started_inside = hit.t == 0.0
                && planar::manifold(&planar_body(&entries[other_idx]), &planar_body(&entries[idx]))
                    .is_some_and(|m| m.depth > 0.0);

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
                        collider_set,
                        trigger_indices,
                        other_idx,
                        push_dir,
                        into_dist + SKIN,
                        0,
                        &mut chain,
                        contacts,
                    );
                    if pushed > SKIN {
                        if travelled != V2::ZERO {
                            shift_entry(entries, collider_set, idx, travelled);
                            moved = true;
                        }
                        time *= 1.0 - t;
                        continue;
                    } else if pushed > 0.0 {
                        // Partial push smaller than `SKIN`: advance up to `SKIN`
                        // clearance behind the pushed solid, then slide.
                        let step_delta = travelled + normal * (SKIN - pushed);
                        if step_delta != V2::ZERO {
                            shift_entry(entries, collider_set, idx, step_delta);
                            moved = true;
                        }
                        let into = path.dot(normal);
                        path = path - normal * into;
                        time *= 1.0 - t;
                        continue;
                    }
                }
            }

            let step_delta = V2::from_vec2(moved_f);
            let delta_len_sq = delta.dot(delta);
            let t_used = if delta_len_sq > 0.0 {
                (step_delta.dot(delta) / delta_len_sq).clamp(0.0, 1.0)
            } else {
                t
            };
            if step_delta != V2::ZERO {
                shift_entry(entries, collider_set, idx, step_delta);
                moved = true;
            }
            let into = path.dot(normal);
            if me_bounce {
                path = path - normal * (2.0 * into);
                velocity = path;
            } else {
                path = path - normal * into;
            }
            time *= 1.0 - t_used;
        }
    }

    // Record contacts with other movers before later movers in the step move away.
    // Static neighbours are captured by the post-movement resting pass in Step 5.
    if moved && has_later_movers {
        let pos_i = entries[idx].center.to_vec2();
        let half_i = entries[idx].half_extents;
        let touch_pad = Vec2::splat(TOUCH as f32);
        let q_min = pos_i - half_i - touch_pad;
        let q_max = pos_i + half_i + touch_pad;
        let _ = collider_set.colliders_near(q_min, q_max, &mut |col_other| {
            let other_idx = col_other.id as usize;
            if other_idx == idx || !entries[other_idx].has_motion {
                return;
            }
            let half_j = entries[other_idx].half_extents;
            if !aabb_overlaps(
                q_min,
                q_max,
                col_other.position - half_j,
                col_other.position + half_j,
            ) {
                return;
            }
            if let Some(normal) =
                contact_normal_within(&entries[idx], &entries[other_idx], col_other, TOUCH, true)
            {
                record(contacts, me_id, entries[other_idx].id, normal);
            }
        });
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
    collider_set: &mut ColliderSet<Vec2>,
    trigger_indices: &[usize],
    idx: usize,
    dir: V2,
    dist: f64,
    depth: usize,
    chain: &mut [usize; MAX_PUSH_DEPTH + 1],
    contacts: &mut Contacts,
) -> f64 {
    if depth >= MAX_PUSH_DEPTH || dist <= 0.0 || !dist.is_finite() || !dir.is_finite() {
        return 0.0;
    }
    chain[depth + 1] = idx;
    let start = entries[idx].center;
    let my_id = entries[idx].id;
    let mut remaining_dist = dist;
    let config = mover_config();

    for _ in 0..MAX_CONTACTS {
        if remaining_dist <= 0.0 {
            break;
        }
        let delta = dir * remaining_dist;
        let pos_f = entries[idx].center.to_vec2();
        let delta_f = delta.to_vec2();
        if !pos_f.is_finite() || !delta_f.is_finite() || !(pos_f + delta_f).is_finite() {
            break;
        }
        let shape = entries[idx].shape;
        let (moved_f, hit) = {
            let filter = FilteredWorld {
                set: collider_set,
                entries,
                exclude: idx,
            };
            match move_and_collide(&shape, pos_f, delta_f, &filter, ALL_LAYERS, &config) {
                Ok(result) => result,
                Err(_) => break,
            }
        };

        let Some(hit) = hit else {
            if delta_f != Vec2::ZERO && moved_f == Vec2::ZERO {
                break;
            }
            record_triggers(entries, collider_set, trigger_indices, idx, delta, contacts);
            shift_entry(entries, collider_set, idx, delta);
            break;
        };

        let obs_idx = hit.id as usize;
        let fallback = (-delta).unit().unwrap_or(V2::new(0.0, 1.0));
        let raw_t = f64::from(hit.t).clamp(0.0, 1.0);
        let raw_normal = unit_from_f32(hit.normal, fallback);
        let (t, normal) =
            refine_round_contact(&entries[idx], &entries[obs_idx], delta, raw_t, raw_normal);
        let travelled = delta * t;

        record_triggers(
            entries,
            collider_set,
            trigger_indices,
            idx,
            travelled,
            contacts,
        );
        record(contacts, my_id, entries[obs_idx].id, normal);

        let started_inside = hit.t == 0.0
            && planar::manifold(&planar_body(&entries[obs_idx]), &planar_body(&entries[idx]))
                .is_some_and(|m| m.depth > 0.0);

        let in_chain = chain[..=(depth + 1)].contains(&obs_idx);
        if !started_inside
            && !in_chain
            && entries[obs_idx].has_motion
            && depth + 1 < MAX_PUSH_DEPTH
        {
            let rem_vec = delta * (1.0 - t);
            let into_obs = (-rem_vec.dot(normal)).max(0.0);
            if into_obs > 0.0 {
                let obs_pushed = push_entry(
                    entries,
                    collider_set,
                    trigger_indices,
                    obs_idx,
                    -normal,
                    into_obs + SKIN,
                    depth + 1,
                    chain,
                    contacts,
                );
                if obs_pushed > SKIN {
                    if travelled != V2::ZERO {
                        shift_entry(entries, collider_set, idx, travelled);
                    }
                    remaining_dist *= 1.0 - t;
                    continue;
                } else if obs_pushed > 0.0 {
                    let step_delta = travelled + normal * (SKIN - obs_pushed);
                    if step_delta.dot(dir) > 0.0 {
                        shift_entry(entries, collider_set, idx, step_delta);
                    }
                    break;
                }
            }
        }

        let step_delta = V2::from_vec2(moved_f);
        if step_delta.dot(dir) > 0.0 {
            shift_entry(entries, collider_set, idx, step_delta);
        }
        break;
    }

    chain[depth + 1] = usize::MAX;
    (entries[idx].center - start).dot(dir).max(0.0)
}

fn check_trigger_pair(
    entries: &[Entry],
    idx: usize,
    other_idx: usize,
    col_other: &Collider<Vec2>,
    travelled: V2,
    travelled_f: Vec2,
    contacts: &mut Contacts,
) {
    let me_id = entries[idx].id;
    if let Some(normal) =
        contact_normal_within(&entries[idx], &entries[other_idx], col_other, TOUCH, false)
    {
        record(contacts, me_id, entries[other_idx].id, normal);
        return;
    }
    if travelled_f != Vec2::ZERO {
        let solid_sensor = [Collider {
            kind: ColliderKind::Solid,
            ..*col_other
        }];
        if let Ok(Some(hit)) = cast(
            &entries[idx].shape,
            entries[idx].center.to_vec2(),
            travelled_f,
            &solid_sensor[..],
            ALL_LAYERS,
        ) {
            let fallback = (-travelled).unit().unwrap_or(V2::new(0.0, 1.0));
            record(
                contacts,
                me_id,
                entries[other_idx].id,
                unit_from_f32(hit.normal, fallback),
            );
        }
    }
}

fn record_triggers(
    entries: &[Entry],
    collider_set: &ColliderSet<Vec2>,
    trigger_indices: &[usize],
    idx: usize,
    travelled: V2,
    contacts: &mut Contacts,
) {
    let me_trigger = entries[idx].trigger;
    if !me_trigger && trigger_indices.is_empty() {
        return;
    }
    let pos_f = entries[idx].center.to_vec2();
    let half = entries[idx].half_extents;
    let travelled_f = travelled.to_vec2();
    let pad = Vec2::splat(TOUCH as f32);
    let start_min = pos_f - half;
    let start_max = pos_f + half;
    let query_min = start_min.min(start_min + travelled_f) - pad;
    let query_max = start_max.max(start_max + travelled_f) + pad;

    if !me_trigger && trigger_indices.len() <= DIRECT_TRIGGER_SCAN_LIMIT {
        for &other_idx in trigger_indices {
            if other_idx == idx {
                continue;
            }
            let other = &entries[other_idx];
            let other_pos = other.center.to_vec2();
            if !aabb_overlaps(
                query_min,
                query_max,
                other_pos - other.half_extents,
                other_pos + other.half_extents,
            ) {
                continue;
            }
            let col_other = Collider::new(other_idx as u64, other.shape, other_pos)
                .with_kind(ColliderKind::Sensor);
            check_trigger_pair(
                entries,
                idx,
                other_idx,
                &col_other,
                travelled,
                travelled_f,
                contacts,
            );
        }
        return;
    }

    let _ = collider_set.colliders_near(query_min, query_max, &mut |col_other| {
        let other_idx = col_other.id as usize;
        if other_idx == idx || !(me_trigger || entries[other_idx].trigger) {
            return;
        }
        let half_j = entries[other_idx].half_extents;
        if !aabb_overlaps(
            query_min,
            query_max,
            col_other.position - half_j,
            col_other.position + half_j,
        ) {
            return;
        }
        check_trigger_pair(
            entries,
            idx,
            other_idx,
            col_other,
            travelled,
            travelled_f,
            contacts,
        );
    });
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

/// Pre-check that the rotated rectangle passes `sgl_physics::Convex::polygon`'s
/// strict counter-clockwise convexity validation in `f32` so degenerate or
/// ultra-thin rotated boxes never panic.
fn is_strictly_convex_rotated_rect(hx: f32, hy: f32, cos: f32, sin: f32) -> bool {
    if !(hx > 0.0 && hy > 0.0 && hx.is_finite() && hy.is_finite()) {
        return false;
    }
    let scale = cos.abs().max(sin.abs());
    if scale == 0.0 || !scale.is_finite() {
        return false;
    }
    let (nc, ns) = (cos / scale, sin / scale);
    let len = (nc * nc + ns * ns).sqrt();
    if len == 0.0 || !len.is_finite() {
        return false;
    }
    let (c, s) = (nc / len, ns / len);
    let raw = [
        Vec2::new(-hx, -hy),
        Vec2::new(hx, -hy),
        Vec2::new(hx, hy),
        Vec2::new(-hx, hy),
    ];
    let mut pts = [Vec2::ZERO; 4];
    for (dst, p) in pts.iter_mut().zip(raw) {
        let turned = Vec2::new(c * p.x - s * p.y, s * p.x + c * p.y);
        if !turned.is_finite() {
            return false;
        }
        *dst = turned;
    }
    (0..4).all(|i| {
        let a = pts[i];
        let b = pts[(i + 1) % 4];
        let edge = b - a;
        (0..4).filter(|&j| j != i && j != (i + 1) % 4).all(|j| {
            let to = pts[j] - a;
            edge.x * to.y - edge.y * to.x > 0.0
        })
    })
}

fn build_entry(
    id: EntityId,
    world_place: Place,
    parent_place: Place,
    col_vals: &[Value],
    has_motion: bool,
    velocity: V2,
    fields: FieldIndices,
) -> Option<Entry> {
    if !world_place.position.is_finite() || !world_place.position.to_vec2().is_finite() {
        return None;
    }
    let scale = V2::new(world_place.scale.x.abs(), world_place.scale.y.abs());
    let radius = col_vals
        .get(fields.collider_radius)
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let shape = if radius > 0.0 {
        let r = (radius * scale.x.max(scale.y)) as f32;
        if !(r > 0.0 && r.is_finite()) {
            return None;
        }
        Shape::Ball { radius: r }
    } else {
        let (sx, sy) = col_vals
            .get(fields.collider_size)
            .and_then(Value::as_vec2)
            .unwrap_or_default();
        let hx = (sx.abs() * scale.x * 0.5) as f32;
        let hy = (sy.abs() * scale.y * 0.5) as f32;
        if !hx.is_finite() || !hy.is_finite() || (hx <= 0.0 && hy <= 0.0) {
            return None;
        }
        let rot = if world_place.rotation.is_finite() {
            world_place.rotation
        } else {
            0.0
        };
        if rot == 0.0 {
            Shape::Box {
                half: Vec2::new(hx, hy),
            }
        } else {
            let (sin64, cos64) = rot.sin_cos();
            let (cos, sin) = (cos64 as f32, sin64 as f32);
            if is_strictly_convex_rotated_rect(hx, hy, cos, sin) {
                let corners = [
                    Vec2::new(-hx, -hy),
                    Vec2::new(hx, -hy),
                    Vec2::new(hx, hy),
                    Vec2::new(-hx, hy),
                ];
                Shape::Convex(Convex::polygon(&corners, cos, sin))
            } else {
                Shape::Box {
                    half: Vec2::new(hx, hy),
                }
            }
        }
    };
    let half_extents = shape.half_extents();
    if !half_extents.is_finite() {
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
        center: world_place.position,
        shape,
        half_extents,
        trigger,
        bounce,
        has_motion,
        velocity,
        velocity_dirty: false,
        world_delta: V2::ZERO,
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
        .map_or(V2::ZERO, |(x, y)| V2::new(x, y));
    let rotation = vals
        .get(fields.transform_rotation)
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let scale = vals
        .get(fields.transform_scale)
        .and_then(Value::as_vec2)
        .map_or(V2::new(1.0, 1.0), |(x, y)| V2::new(x, y));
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
    delta: V2,
    parent_rotation: f64,
    parent_scale: V2,
    fields: FieldIndices,
) {
    let turned = delta.rotated(-parent_rotation);
    let local_delta = V2::new(turned.x / parent_scale.x, turned.y / parent_scale.y);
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

fn set_velocity(world: &mut World, id: EntityId, velocity: V2, fields: FieldIndices) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_rect_convexity_guard_rejects_degenerate_and_accepts_valid_obbs() {
        let (sin, cos) = std::f32::consts::FRAC_PI_4.sin_cos();
        assert!(is_strictly_convex_rotated_rect(10.0, 4.0, cos, sin));
        assert!(!is_strictly_convex_rotated_rect(0.0, 4.0, cos, sin));
        assert!(!is_strictly_convex_rotated_rect(10.0, 0.0, cos, sin));
        assert!(!is_strictly_convex_rotated_rect(1e-25, 1e-25, cos, sin));
        assert!(!is_strictly_convex_rotated_rect(10.0, 4.0, 0.0, 0.0));
        assert!(!is_strictly_convex_rotated_rect(f32::NAN, 4.0, cos, sin));
    }
}
