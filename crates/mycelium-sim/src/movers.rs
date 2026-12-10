//! Deterministic 3D & 2D kinematic mover steppers (`PHYS-4`, `ARCH-4`, `ARCH-5`).

use glam::{Quat, Vec2, Vec3};
use mycelium_api::{
    Collider3d, CollisionEvent3d, Component, CrushEvent3d, Event, Mover2d, Mover3d, Transform2d,
    WorldHost, WorldPos3d, WorldTransform3d,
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

/// Dense slot-indexed per-tick kinematic platform pose delta used for rotational turntable carry
/// and fast-platform / mock-backend fallback carry (`PHYS-4`, `ARCH-4`).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformMotionSlot {
    generation: u32,
    last_tick: u64,
    initialized: bool,
    prev_pos: WorldPos3d,
    prev_rot: Quat,
    cur_pos: WorldPos3d,
    cur_rot: Quat,
    linear_delta: Vec3,
    delta_rot: Quat,
    has_motion: bool,
}

/// Pre-allocated scratch buffers for zero-steady-state-allocation mover stepping (`ARCH-4`).
#[derive(Clone, Debug, Default)]
pub struct MoverScratch {
    pub actor_rows_3d: Vec<ActorRow3d>,
    pub actor_rows_2d: Vec<ActorRow2d>,
    pub contacts_3d: Vec<(EntityId, PodEntityId, Contacts<Vec3>)>,
    pub contacts_2d: Vec<(EntityId, Contacts<Vec2>)>,
    pub collision_events: Vec<CollisionEvent3d>,
    pub crush_events: Vec<CrushEvent3d>,
    soft_offsets_3d: Vec<Vec3>,
    platform_slots: Vec<PlatformMotionSlot>,
}

impl MoverScratch {
    /// Pre-reserve capacities to eliminate warmup allocations.
    pub fn reserve(&mut self, actors_3d: usize, actors_2d: usize) {
        self.actor_rows_3d.reserve(actors_3d);
        self.soft_offsets_3d.reserve(actors_3d);
        self.contacts_3d.reserve(actors_3d);
        self.collision_events.reserve(actors_3d * 2);
        self.crush_events.reserve(actors_3d);
        self.platform_slots.reserve(actors_3d);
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
        self.crush_events.clear();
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
    scratch.crush_events.clear();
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
    let inv_dt = if dt > 1e-6 { 1.0 / dt } else { 0.0 };
    let chunk_size = spatial.chunk_size();

    let tick = capture_platform_motions_3d(world, wt_id, chunk_size, scratch);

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

        let prior_floor_entity = row.mover.floor_entity;
        let carrier_plat = if row.mover.grounded {
            prior_floor_entity
                .get()
                .filter(|ent| !ent.is_local())
                .and_then(|ent| {
                    let slot = scratch.platform_slots.get(ent.table_slot() as usize)?;
                    (slot.initialized
                        && slot.generation == ent.generation()
                        && slot.last_tick == tick
                        && slot.has_motion)
                        .then_some(*slot)
                })
        } else {
            None
        };

        let mut rot_delta = Vec3::ZERO;
        if let Some(plat) = carrier_plat
            && plat.delta_rot.angle_between(Quat::IDENTITY) > 1e-5
        {
            let mover_pos = WorldPos3d::new(row.transform.chunk, row.transform.local_position);
            let rel_arm = plat.prev_pos.delta_to(mover_pos, chunk_size);
            rot_delta = (plat.delta_rot * rel_arm) - rel_arm;
            if rot_delta != Vec3::ZERO {
                row.transform.local_position += rot_delta;
                row.transform.normalize(chunk_size);
            }
            let fwd = plat.delta_rot * Vec3::NEG_Z;
            let yaw = (-fwd.x).atan2(-fwd.z);
            if yaw.is_finite() && yaw.abs() > 1e-6 {
                row.transform.rotation =
                    (Quat::from_rotation_y(yaw) * row.transform.rotation).normalize();
            }
        }

        let Ok(mut state) = spatial.step_mover3d(
            row.transform.chunk,
            row.transform.local_position,
            &row.mover,
            dt,
            row.entity.raw(),
            &mut row_contacts,
        ) else {
            continue;
        };

        let mut manual_linear_carry = false;
        if let Some(plat) = carrier_plat
            && plat.linear_delta != Vec3::ZERO
            && row_contacts.carried_by.is_none()
            && !row_contacts.crushed
        {
            let mut carried_tf = row.transform;
            carried_tf.local_position += plat.linear_delta;
            carried_tf.normalize(chunk_size);
            let mover_no_floor_id = Mover3d {
                floor_entity: PodEntityId::NONE,
                ..row.mover
            };
            let mut fallback_contacts = Contacts::default();
            if let Ok(fallback_state) = spatial.step_mover3d(
                carried_tf.chunk,
                carried_tf.local_position,
                &mover_no_floor_id,
                dt,
                row.entity.raw(),
                &mut fallback_contacts,
            ) {
                row.transform = carried_tf;
                state = fallback_state;
                row_contacts = fallback_contacts;
                manual_linear_carry = true;
            }
        }

        if state.floor.is_none() && !row_contacts.wall && !row_contacts.crushed {
            if rot_delta != Vec3::ZERO {
                state.velocity += rot_delta * inv_dt;
            }
            if manual_linear_carry && let Some(plat) = carrier_plat {
                state.velocity += plat.linear_delta * inv_dt;
            }
        }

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

        scratch
            .contacts_3d
            .push((row.entity, prior_floor_entity, row_contacts));
    }

    emit_collision_events_3d(
        world,
        &scratch.contacts_3d,
        &mut scratch.collision_events,
        &mut scratch.crush_events,
    );
}

fn capture_platform_motions_3d(
    world: &World,
    wt_id: ComponentId,
    chunk_size: f32,
    scratch: &mut MoverScratch,
) -> u64 {
    let tick = world.tick();
    let total_slots = world.entities().total_slots() as usize;
    if total_slots > scratch.platform_slots.len() {
        scratch
            .platform_slots
            .resize(total_slots, PlatformMotionSlot::default());
    }
    let Some(col_id) = resolve_component_id::<Collider3d>(world) else {
        return tick;
    };
    let wt_sz = core::mem::size_of::<WorldTransform3d>();
    let col_sz = core::mem::size_of::<Collider3d>();
    let max_delta_sq = chunk_size * chunk_size;
    let entities = world.entities();
    let slots = &mut scratch.platform_slots;

    WorldHost::for_each_read_pages(world, &[wt_id, col_id], &[], &mut |ids, cols| {
        let (wt_col, c3_col) = (cols[0], cols[1]);
        for (i, &eid) in ids.iter().enumerate() {
            if eid.is_local() {
                continue;
            }
            let Some(eslot) = entities.get(eid) else {
                continue;
            };
            if !eslot.flags.contains(EntityFlags::ENABLED)
                || eslot.flags.contains(EntityFlags::STATIC)
            {
                continue;
            }
            let col = Collider3d::read_component_bytes(&c3_col[i * col_sz..(i + 1) * col_sz]);
            if !col.active || col.is_sensor {
                continue;
            }
            let mut wt =
                WorldTransform3d::read_component_bytes(&wt_col[i * wt_sz..(i + 1) * wt_sz]);
            wt.normalize(chunk_size);
            let cur_rot = if wt.rotation.length_squared() > 1e-12 {
                wt.rotation.normalize()
            } else {
                Quat::IDENTITY
            };
            // Track the offset collider center `C = pos + rot * (offset * |scale|)` so `linear_delta`
            // matches `PhysicsPartition`'s synthesized `Collider::velocity` and rotational carry
            // around `C` never double-carries offset hinged platforms.
            let collider_local = wt.local_position + cur_rot * (col.offset * wt.scale.abs());
            let cur_pos =
                WorldPos3d::from_chunk_and_local_normalized(wt.chunk, collider_local, chunk_size);

            let slot_idx = eid.table_slot() as usize;
            if slot_idx >= slots.len() {
                continue;
            }
            let pslot = &mut slots[slot_idx];
            if pslot.initialized
                && pslot.generation == eid.generation()
                && pslot.last_tick.checked_add(1) == Some(tick)
            {
                let linear_delta = pslot.cur_pos.delta_to(cur_pos, chunk_size);
                let delta_rot = (cur_rot * pslot.cur_rot.inverse()).normalize();
                let valid =
                    linear_delta.is_finite() && linear_delta.length_squared() <= max_delta_sq;
                pslot.prev_pos = pslot.cur_pos;
                pslot.prev_rot = pslot.cur_rot;
                pslot.cur_pos = cur_pos;
                pslot.cur_rot = cur_rot;
                pslot.linear_delta = if valid { linear_delta } else { Vec3::ZERO };
                pslot.delta_rot = if valid { delta_rot } else { Quat::IDENTITY };
                pslot.has_motion = valid
                    && (pslot.linear_delta != Vec3::ZERO
                        || pslot.delta_rot.angle_between(Quat::IDENTITY) > 1e-5);
                pslot.last_tick = tick;
            } else {
                *pslot = PlatformMotionSlot {
                    generation: eid.generation(),
                    last_tick: tick,
                    initialized: true,
                    prev_pos: cur_pos,
                    prev_rot: cur_rot,
                    cur_pos,
                    cur_rot,
                    linear_delta: Vec3::ZERO,
                    delta_rot: Quat::IDENTITY,
                    has_motion: false,
                };
            }
        }
    });

    tick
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
    contacts: &[(EntityId, PodEntityId, Contacts<Vec3>)],
    out_events: &mut Vec<CollisionEvent3d>,
    out_crush_events: &mut Vec<CrushEvent3d>,
) {
    for &(entity, prior_floor_entity, ref c) in contacts {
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
        if c.crushed {
            push_and_emit_crush3d(
                world,
                out_crush_events,
                CrushEvent3d {
                    victim: entity_a,
                    crusher: pod_from_raw_opt(c.pushed_by),
                    support_entity: prior_floor_entity,
                    press_translation: c.effective,
                    from_carrier: c.carried_by.is_some() && c.carried_by == c.pushed_by,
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
fn push_and_emit_crush3d(world: &mut World, out_events: &mut Vec<CrushEvent3d>, ev: CrushEvent3d) {
    out_events.push(ev);
    let sz = core::mem::size_of::<CrushEvent3d>();
    let mut stack = [0u8; 64];
    debug_assert!(sz <= stack.len());
    ev.write_event_bytes(&mut stack[..sz]);
    WorldHost::emit_event_raw(world, CrushEvent3d::SCHEMA.slug_hash, &stack[..sz]);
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
