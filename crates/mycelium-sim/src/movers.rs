//! Deterministic 3D & 2D kinematic mover steppers (`PHYS-4`, `ARCH-4`, `ARCH-5`).

use glam::{Vec2, Vec3};
use mycelium_api::{
    CollisionEvent3d, Component, Event, Mover2d, Mover3d, Transform2d, WorldHost, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ComponentId, EntityFlags, EntityId, PodEntityId};
use sgl_physics::Contacts;

use crate::interpolation::resolve_component_id;

/// Cached 3D mover row collected for deterministic ascending `EntityId` stepping.
#[derive(Clone, Copy, Debug)]
pub struct ActorRow3d {
    pub entity: EntityId,
    pub transform: WorldTransform3d,
    pub mover: Mover3d,
}

/// Cached 2D mover row collected for deterministic ascending `EntityId` stepping.
#[derive(Clone, Copy, Debug)]
pub struct ActorRow2d {
    pub entity: EntityId,
    pub transform: Transform2d,
    pub mover: Mover2d,
}

/// Pre-allocated scratch buffers for zero-steady-state-allocation mover stepping (`ARCH-4`).
#[derive(Clone, Debug, Default)]
pub struct MoverScratch {
    pub actor_rows_3d: Vec<ActorRow3d>,
    pub actor_rows_2d: Vec<ActorRow2d>,
    pub contacts_3d: Vec<(EntityId, Contacts<Vec3>)>,
    pub contacts_2d: Vec<(EntityId, Contacts<Vec2>)>,
    pub collision_events: Vec<CollisionEvent3d>,
    soft_offsets_3d: Vec<Vec3>,
}

impl MoverScratch {
    /// Pre-reserve capacities to eliminate warmup allocations.
    pub fn reserve(&mut self, actors_3d: usize, actors_2d: usize) {
        self.actor_rows_3d.reserve(actors_3d);
        self.soft_offsets_3d.reserve(actors_3d);
        self.contacts_3d.reserve(actors_3d);
        self.collision_events.reserve(actors_3d * 2);
        self.actor_rows_2d.reserve(actors_2d);
        self.contacts_2d.reserve(actors_2d);
    }

    /// Clear per-tick scratch vectors while keeping all allocated heap capacities.
    pub fn clear(&mut self) {
        self.actor_rows_3d.clear();
        self.actor_rows_2d.clear();
        self.contacts_3d.clear();
        self.contacts_2d.clear();
        self.collision_events.clear();
        self.soft_offsets_3d.clear();
    }
}

/// Step all active 3D kinematic movers (`WorldTransform3d` + `Mover3d`) deterministically in
/// ascending `EntityId` order (`PHYS-4`, `ARCH-4`, `ARCH-5`).
pub fn step_movers_3d(
    world: &mut World,
    spatial: &dyn mycelium_api::SpatialQueryBackend,
    scratch: &mut MoverScratch,
) {
    scratch.actor_rows_3d.clear();
    scratch.contacts_3d.clear();
    scratch.collision_events.clear();
    scratch.soft_offsets_3d.clear();

    let (Some(wt_id), Some(mover_id)) = (
        resolve_component_id::<WorldTransform3d>(world),
        resolve_component_id::<Mover3d>(world),
    ) else {
        return;
    };

    let wt_sz = core::mem::size_of::<WorldTransform3d>();
    let mover_sz = core::mem::size_of::<Mover3d>();
    let dt = WorldHost::fixed_dt(world);
    let chunk_size = spatial.chunk_size();

    {
        let entities = world.entities();
        let rows = &mut scratch.actor_rows_3d;
        WorldHost::for_each_read_pages(world, &[wt_id, mover_id], &[], &mut |ids, cols| {
            let (wt_col, mover_col) = (cols[0], cols[1]);
            for (i, &eid) in ids.iter().enumerate() {
                let Some(slot) = entities.get(eid) else {
                    continue;
                };
                if !slot.flags.contains(EntityFlags::ENABLED)
                    || slot.flags.contains(EntityFlags::STATIC)
                {
                    continue;
                }
                let transform =
                    WorldTransform3d::read_component_bytes(&wt_col[i * wt_sz..(i + 1) * wt_sz]);
                let mover =
                    Mover3d::read_component_bytes(&mover_col[i * mover_sz..(i + 1) * mover_sz]);
                rows.push(ActorRow3d {
                    entity: eid,
                    transform,
                    mover,
                });
            }
        });
    }

    if scratch.actor_rows_3d.is_empty() {
        return;
    }

    scratch
        .actor_rows_3d
        .sort_unstable_by_key(|row| row.entity.raw());

    compute_soft_crowd_separation_3d(
        &scratch.actor_rows_3d,
        chunk_size,
        &mut scratch.soft_offsets_3d,
    );

    let mut row_contacts = Contacts::default();
    for idx in 0..scratch.actor_rows_3d.len() {
        let mut row = scratch.actor_rows_3d[idx];
        let soft_nudge = scratch.soft_offsets_3d[idx];
        if soft_nudge != Vec3::ZERO {
            row.transform.local_position += soft_nudge;
            row.transform.normalize(chunk_size);
        }

        if let Ok(state) = spatial.step_mover3d(
            row.transform.chunk,
            row.transform.local_position,
            &row.mover,
            dt,
            row.entity.raw(),
            &mut row_contacts,
        ) {
            row.transform.local_position = state.position;
            row.transform.normalize(chunk_size);
            row.mover.velocity = state.velocity;
            row.mover.grounded = state.floor.is_some();
            if let Some(floor) = state.floor {
                row.mover.floor_normal = floor.normal;
                row.mover.floor_entity =
                    EntityId::from_raw(floor.id).map_or(PodEntityId::NONE, PodEntityId::some);
            } else {
                row.mover.floor_normal = Vec3::Y;
                row.mover.floor_entity = PodEntityId::NONE;
            }

            write_component_in_place(world, row.entity, wt_id, &row.transform);
            write_component_in_place(world, row.entity, mover_id, &row.mover);

            scratch.contacts_3d.push((row.entity, row_contacts));
        }
    }

    emit_collision_events_3d(world, &scratch.contacts_3d, &mut scratch.collision_events);
}

/// Step all active 2D kinematic movers (`Transform2d` + `Mover2d`) deterministically in
/// ascending `EntityId` order (`PHYS-4`, `ARCH-4`, `ARCH-5`).
pub fn step_movers_2d(
    world: &mut World,
    spatial: &dyn mycelium_api::SpatialQueryBackend,
    scratch: &mut MoverScratch,
) {
    scratch.actor_rows_2d.clear();
    scratch.contacts_2d.clear();

    let (Some(t2_id), Some(mover_id)) = (
        resolve_component_id::<Transform2d>(world),
        resolve_component_id::<Mover2d>(world),
    ) else {
        return;
    };

    let t2_sz = core::mem::size_of::<Transform2d>();
    let mover_sz = core::mem::size_of::<Mover2d>();
    let dt = WorldHost::fixed_dt(world);

    {
        let entities = world.entities();
        let rows = &mut scratch.actor_rows_2d;
        WorldHost::for_each_read_pages(world, &[t2_id, mover_id], &[], &mut |ids, cols| {
            let (t2_col, mover_col) = (cols[0], cols[1]);
            for (i, &eid) in ids.iter().enumerate() {
                let Some(slot) = entities.get(eid) else {
                    continue;
                };
                if !slot.flags.contains(EntityFlags::ENABLED)
                    || slot.flags.contains(EntityFlags::STATIC)
                {
                    continue;
                }
                let transform =
                    Transform2d::read_component_bytes(&t2_col[i * t2_sz..(i + 1) * t2_sz]);
                let mover =
                    Mover2d::read_component_bytes(&mover_col[i * mover_sz..(i + 1) * mover_sz]);
                rows.push(ActorRow2d {
                    entity: eid,
                    transform,
                    mover,
                });
            }
        });
    }

    if scratch.actor_rows_2d.is_empty() {
        return;
    }

    scratch
        .actor_rows_2d
        .sort_unstable_by_key(|row| row.entity.raw());

    let mut row_contacts = Contacts::default();
    for idx in 0..scratch.actor_rows_2d.len() {
        let mut row = scratch.actor_rows_2d[idx];
        if let Ok(state) = spatial.step_mover2d(
            row.transform.position,
            &row.mover,
            dt,
            row.entity.raw(),
            &mut row_contacts,
        ) {
            row.transform.position = state.position;
            row.mover.velocity = state.velocity;
            row.mover.grounded = state.floor.is_some();

            write_component_in_place(world, row.entity, t2_id, &row.transform);
            write_component_in_place(world, row.entity, mover_id, &row.mover);

            scratch.contacts_2d.push((row.entity, row_contacts));
        }
    }
}

/// Jacobi-style deterministic `Push::Soft` horizontal crowd separation computed in exact
/// chunk-relative coordinates so results match across world coordinates and spawn orders.
fn compute_soft_crowd_separation_3d(
    rows: &[ActorRow3d],
    chunk_size: f32,
    out_offsets: &mut Vec<Vec3>,
) {
    out_offsets.clear();
    out_offsets.resize(rows.len(), Vec3::ZERO);

    for (i, a) in rows.iter().enumerate() {
        if !(a.mover.soft_push_limit > 0.0 && a.mover.soft_push_limit.is_finite()) {
            continue;
        }
        let pos_a = WorldPos3d::new(a.transform.chunk, a.transform.local_position);
        let mut offset = Vec3::ZERO;

        for (j, b) in rows.iter().enumerate() {
            if i == j {
                continue;
            }
            if !(b.mover.soft_push_limit > 0.0 && b.mover.soft_push_limit.is_finite()) {
                continue;
            }
            if (a.mover.collision_mask & b.mover.collision_mask) == 0 {
                continue;
            }

            let pos_b = WorldPos3d::new(b.transform.chunk, b.transform.local_position);
            let delta = pos_b.delta_to(pos_a, chunk_size);
            let min_y =
                (a.mover.half_height + a.mover.radius) + (b.mover.half_height + b.mover.radius);
            if delta.y.abs() >= min_y {
                continue;
            }

            let horiz = Vec3::new(delta.x, 0.0, delta.z);
            let min_r = a.mover.radius + b.mover.radius;
            let dist_sq = horiz.length_squared();
            if dist_sq >= min_r * min_r {
                continue;
            }

            let (dir, dist) = if dist_sq > 1e-12 {
                let d = dist_sq.sqrt();
                (horiz / d, d)
            } else {
                let sign = if a.entity.raw() < b.entity.raw() {
                    -1.0
                } else {
                    1.0
                };
                (Vec3::new(sign, 0.0, 0.0), 0.0)
            };

            let push = (min_r - dist) * 0.5;
            offset += dir * push;
        }

        let max_push = a.mover.soft_push_limit;
        let len_sq = offset.length_squared();
        if len_sq > max_push * max_push {
            offset *= max_push / len_sq.sqrt();
        }
        out_offsets[i] = offset;
    }
}

fn emit_collision_events_3d(
    world: &mut World,
    contacts: &[(EntityId, Contacts<Vec3>)],
    out_events: &mut Vec<CollisionEvent3d>,
) {
    for &(entity, ref c) in contacts {
        let entity_a = PodEntityId::some(entity);
        if c.floor {
            push_and_emit_collision3d(
                world,
                out_events,
                CollisionEvent3d {
                    entity_a,
                    entity_b: pod_from_raw_opt(c.last_floor_id),
                    normal: c.last_floor_normal,
                    is_sensor: false,
                },
            );
        }
        if c.wall {
            push_and_emit_collision3d(
                world,
                out_events,
                CollisionEvent3d {
                    entity_a,
                    entity_b: pod_from_raw_opt(c.last_wall_id),
                    normal: c.last_wall_normal,
                    is_sensor: false,
                },
            );
        }
        if c.ceiling {
            push_and_emit_collision3d(
                world,
                out_events,
                CollisionEvent3d {
                    entity_a,
                    entity_b: pod_from_raw_opt(c.last_ceiling_id),
                    normal: c.last_ceiling_normal,
                    is_sensor: false,
                },
            );
        }
    }
}

#[inline]
fn pod_from_raw_opt(id: Option<u64>) -> PodEntityId {
    id.and_then(EntityId::from_raw)
        .map_or(PodEntityId::NONE, PodEntityId::some)
}

#[inline]
fn push_and_emit_collision3d(
    world: &mut World,
    out_events: &mut Vec<CollisionEvent3d>,
    ev: CollisionEvent3d,
) {
    out_events.push(ev);
    let sz = core::mem::size_of::<CollisionEvent3d>();
    let mut stack = [0u8; 64];
    debug_assert!(sz <= stack.len());
    ev.write_event_bytes(&mut stack[..sz]);
    WorldHost::emit_event_raw(world, CollisionEvent3d::SCHEMA.slug_hash, &stack[..sz]);
}

#[inline]
pub(crate) fn write_component_in_place<C: Component>(
    world: &mut World,
    entity: EntityId,
    comp: ComponentId,
    value: &C,
) {
    let sz = core::mem::size_of::<C>();
    let mut stack = [0u8; 256];
    debug_assert!(sz <= stack.len());
    value.write_component_bytes(&mut stack[..sz]);
    let _ = world.insert_raw(entity, comp, &stack[..sz]);
}
