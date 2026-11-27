//! Movement and collision: `motion` moves an entity, `collider` gives it a
//! shape, and one system sweeps each moving entity through the others so
//! nothing passes through a solid however fast it goes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::shapes::{self, Body, Shape, V};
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

pub(crate) fn install(world: &mut World) {
    let defs = [
        RecordDef::builtin(
            MOTION,
            "Moves the entity by `velocity` every step: canvas units per second, in world space. With a solid `collider`, the move stops at or bounces off other solid colliders in the way.",
            vec![("velocity", FieldType::Vec2, Value::Vec2(0.0, 0.0))],
        ),
        RecordDef::builtin(
            COLLIDER,
            "A shape that touches other colliders, centred on the entity and scaled by its world scale. Rotation is ignored. A circle when `radius` is above 0, otherwise a box of `size`. A shape with no size, such as one scaled to 0, touches nothing. A collider that is not a `trigger` is solid: an entity with `motion` cannot move into it. A `trigger` blocks nothing and is never blocked. `bounce`: when this entity's motion hits a solid, its velocity is reflected off the surface; otherwise it stops at the surface and slides along it, keeping its velocity. `touching` is kept by the engine: the colliders touching this one, by ascending id.",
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

/// One collider as it is now.
#[derive(Clone, Copy)]
struct Collider {
    body: Body,
    trigger: bool,
    bounce: bool,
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

impl System for Movement {
    fn run(&mut self, world: &mut World) {
        let dt = world.dt();
        let movers: Vec<EntityId> = world
            .entities_with(&[MOTION, "transform"])
            .filter(|id| world.effective_enabled(*id))
            .collect();
        let mut contacts = Contacts::new();
        for id in movers {
            move_entity(world, id, dt, &mut contacts);
        }
        update_touching(world, &contacts);
        update_resting_contacts(world);
    }
}

fn clean_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

/// Recompute current post-movement 2D contacts for every enabled collider pair
/// where at least one entity has `motion`.
fn update_resting_contacts(world: &mut World) {
    let all: Vec<(EntityId, Collider, bool)> = world
        .entities_with(&[COLLIDER, "transform"])
        .filter(|id| world.effective_enabled(*id))
        .filter_map(|id| {
            let col = collider(world, id)?;
            let has_motion = world.component(id, MOTION).is_some();
            Some((id, col, has_motion))
        })
        .collect();

    let mut resting: BTreeMap<EntityId, Vec<Contact2d>> = BTreeMap::new();
    for &(id_a, col_a, has_motion_a) in &all {
        if !has_motion_a {
            continue;
        }
        for &(id_b, col_b, has_motion_b) in &all {
            if id_b == id_a || (has_motion_b && id_b < id_a) {
                continue;
            }
            let (low, low_col, high, high_col) = if id_a < id_b {
                (id_a, col_a, id_b, col_b)
            } else {
                (id_b, col_b, id_a, col_a)
            };
            if let Some(normal) = shapes::resting_contact(&low_col.body, &high_col.body, TOUCH) {
                resting.entry(low).or_default().push(Contact2d {
                    other: high,
                    normal: (clean_zero(normal.x), clean_zero(normal.y)),
                    trigger: high_col.trigger,
                });
                resting.entry(high).or_default().push(Contact2d {
                    other: low,
                    normal: (clean_zero(-normal.x), clean_zero(-normal.y)),
                    trigger: low_col.trigger,
                });
            }
        }
    }
    for list in resting.values_mut() {
        list.sort_by_key(|contact| contact.other);
    }
    world.state.contacts = resting;
}

fn move_entity(world: &mut World, id: EntityId, dt: f64, contacts: &mut Contacts) {
    let velocity = vec2(world, id, MOTION, "velocity");
    let Some(me) = collider(world, id) else {
        if velocity != V::ZERO {
            translate(world, id, velocity * dt);
        }
        return;
    };
    let others: Vec<(EntityId, Collider)> = world
        .entities_with(&[COLLIDER, "transform"])
        .filter(|other| *other != id && world.effective_enabled(*other))
        .filter_map(|other| Some((other, collider(world, other)?)))
        .collect();

    let start = me.body.center;
    let mut body = me.body;
    // `path` is the velocity the rest of this step is travelled at;
    // `velocity` is what the entity keeps.
    let mut path = velocity;
    let mut velocity = velocity;
    let mut time = dt;
    for _ in 0..MAX_CONTACTS {
        let delta = path * time;
        if delta == V::ZERO || !delta.is_finite() {
            break;
        }
        let mut block: Option<(f64, V, EntityId)> = None;
        if !me.trigger {
            for (other, collider) in others.iter().filter(|(_, c)| !c.trigger) {
                let hit = if shapes::gap(&body, &collider.body) < 0.0 {
                    // Already inside: blocked only when moving deeper.
                    let normal = shapes::normal(&body, &collider.body);
                    (delta.dot(normal) < 0.0).then_some((0.0, normal))
                } else {
                    shapes::sweep(&body, delta, &collider.body)
                };
                if let Some((t, normal)) = hit
                    && block.is_none_or(|(first, ..)| t < first)
                {
                    block = Some((t, normal, *other));
                }
            }
        }
        let travelled = delta * block.map_or(1.0, |(t, ..)| t);
        for (other, collider) in others.iter().filter(|(_, c)| me.trigger || c.trigger) {
            let normal = if shapes::gap(&body, &collider.body) <= TOUCH {
                Some(shapes::normal(&body, &collider.body))
            } else {
                shapes::sweep(&body, travelled, &collider.body).map(|(_, normal)| normal)
            };
            if let Some(normal) = normal {
                record(contacts, id, *other, normal);
            }
        }
        let Some((t, normal, other)) = block else {
            body.center = body.center + delta;
            break;
        };
        record(contacts, id, other, normal);
        body.center = body.center + travelled + normal * SKIN;
        let into = path.dot(normal);
        if me.bounce {
            path = path - normal * (2.0 * into);
            velocity = path;
        } else {
            path = path - normal * into;
        }
        time *= 1.0 - t;
    }
    for (other, collider) in &others {
        if shapes::gap(&body, &collider.body) <= TOUCH {
            record(contacts, id, *other, shapes::normal(&body, &collider.body));
        }
    }

    if body.center != start {
        translate(world, id, body.center - start);
    }
    if me.bounce {
        set(world, id, MOTION, "velocity", velocity);
    }
}

/// Rewrite each collider's `touching` and send `collision` for each pair
/// that was not touching before.
fn update_touching(world: &mut World, contacts: &Contacts) {
    let mut touching: BTreeMap<EntityId, Vec<Value>> = world
        .entities_with(&[COLLIDER])
        .filter(|id| world.effective_enabled(*id))
        .map(|id| (id, Vec::new()))
        .collect();
    for &(low, high) in contacts.keys() {
        for (id, other) in [(low, high), (high, low)] {
            if let Some(list) = touching.get_mut(&id) {
                list.push(Value::Entity(Some(other)));
            }
        }
    }
    for (&(low, high), &normal) in contacts {
        let was_touching = world
            .field(low, COLLIDER, "touching")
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
                        ("normal", Value::Vec2(normal.x, normal.y)),
                    ],
                )
                .expect("the collision payload matches its declaration");
        }
    }
    for (id, mut list) in touching {
        list.sort_by_key(|value| value.as_entity());
        let list = Value::List(list);
        if world.field(id, COLLIDER, "touching") != Some(&list) {
            world
                .set_field(id, COLLIDER, "touching", list)
                .expect("the entity has a collider");
        }
    }
}

/// An entity's collider in world space, if it has one with a size, and a
/// transform.
fn collider(world: &World, id: EntityId) -> Option<Collider> {
    world.component(id, COLLIDER)?;
    world.component(id, "transform")?;
    let place = place(world, id);
    let scale = V::new(place.scale.x.abs(), place.scale.y.abs());
    let radius = float(world, id, COLLIDER, "radius");
    let shape = if radius > 0.0 {
        Shape::Circle {
            radius: radius * scale.x.max(scale.y),
        }
    } else {
        let size = vec2(world, id, COLLIDER, "size");
        Shape::Box {
            half: V::new(size.x.abs() * scale.x, size.y.abs() * scale.y) * 0.5,
        }
    };
    // A point has no surface to touch, and a contact with it no direction.
    let sized = match shape {
        Shape::Circle { radius } => radius > 0.0,
        Shape::Box { half } => half != V::ZERO,
    };
    if !sized {
        return None;
    }
    Some(Collider {
        body: Body {
            center: place.position,
            shape,
        },
        trigger: flag(world, id, COLLIDER, "trigger"),
        bounce: flag(world, id, COLLIDER, "bounce"),
    })
}

/// A transform in `f64`.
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

/// An entity's own transform; identity when it has none.
fn local(world: &World, id: EntityId) -> Place {
    if world.component(id, "transform").is_none() {
        return Place::IDENTITY;
    }
    Place {
        position: vec2(world, id, "transform", "position"),
        rotation: float(world, id, "transform", "rotation"),
        scale: vec2(world, id, "transform", "scale"),
    }
}

/// An entity's transform in world space, as `World::world_transform`
/// composes it.
fn place(world: &World, id: EntityId) -> Place {
    let mut chain = vec![local(world, id)];
    let mut next = world.parent(id);
    while let Some(parent) = next {
        chain.push(local(world, parent));
        next = world.parent(parent);
    }
    chain
        .iter()
        .rev()
        .fold(Place::IDENTITY, |world, local| world.then(local))
}

/// Move an entity by `delta` in world space.
fn translate(world: &mut World, id: EntityId, delta: V) {
    let parent = world
        .parent(id)
        .map_or(Place::IDENTITY, |parent| place(world, parent));
    let turned = delta.rotated(-parent.rotation);
    let local_delta = V::new(turned.x / parent.scale.x, turned.y / parent.scale.y);
    if !local_delta.is_finite() {
        return;
    }
    let position = vec2(world, id, "transform", "position") + local_delta;
    set(world, id, "transform", "position", position);
}

fn vec2(world: &World, id: EntityId, component: &str, field: &str) -> V {
    let (x, y) = world
        .field(id, component, field)
        .and_then(Value::as_vec2)
        .unwrap_or_default();
    V::new(x, y)
}

fn float(world: &World, id: EntityId, component: &str, field: &str) -> f64 {
    world
        .field(id, component, field)
        .and_then(Value::as_f64)
        .unwrap_or_default()
}

fn flag(world: &World, id: EntityId, component: &str, field: &str) -> bool {
    world
        .field(id, component, field)
        .and_then(Value::as_bool)
        .unwrap_or_default()
}

fn set(world: &mut World, id: EntityId, component: &str, field: &str, value: V) {
    // A non-finite value is refused by the world and the field keeps its
    // old value.
    let _ = world.set_field(id, component, field, Value::Vec2(value.x, value.y));
}
