//! Zero-steady-state-allocation `NavAgent3d` path caching and steering (`NAV-3`, `ARCH-4`).

use glam::Vec2;
use mycelium_api::{
    Component, Mover3d, NavAgent3d, NavQueryBackend, WorldHost, WorldPos3d, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{EntityFlags, EntityId};

use crate::interpolation::resolve_component_id;
use crate::movers::write_component_in_place;

/// Per-entity-slot cached navigation path state inside [`NavSteeringCache`].
#[derive(Clone, Debug, Default)]
pub struct NavSlotState {
    pub generation: u32,
    pub has_cached_path: bool,
    pub cached_goal: WorldPos3d,
    pub cached_profile_id: u32,
    pub cached_nav_gen: u64,
    pub waypoints: Vec<WorldPos3d>,
    pub cursor: usize,
}

impl NavSlotState {
    fn invalidate(&mut self) {
        self.has_cached_path = false;
        self.cached_nav_gen = 0;
        self.cursor = 0;
        self.waypoints.clear();
    }
}

#[derive(Clone, Copy, Debug)]
struct NavAgentRow {
    entity: EntityId,
    transform: WorldTransform3d,
    agent: NavAgent3d,
    mover: Mover3d,
}

/// Dense slot-indexed waypoint cache and reusable scratch buffer for `NavAgent3d` steering (`NAV-3`, `ARCH-4`, `NET-9`).
#[derive(Clone, Debug, Default)]
pub struct NavSteeringCache {
    slots: Vec<NavSlotState>,
    local_slots: Vec<NavSlotState>,
    agent_rows: Vec<NavAgentRow>,
}

impl NavSteeringCache {
    /// Pre-allocate authoritative slot storage and waypoint capacity to avoid runtime allocations.
    pub fn reserve_slots(&mut self, total_slots: usize, waypoint_capacity: usize) {
        if self.slots.len() < total_slots {
            self.slots.resize_with(total_slots, || NavSlotState {
                waypoints: Vec::with_capacity(waypoint_capacity),
                ..NavSlotState::default()
            });
        }
        self.agent_rows.reserve(total_slots);
    }

    /// Pre-allocate client-local (`LOCAL_SLOT_BIT`) slot storage and waypoint capacity.
    pub fn reserve_local_slots(&mut self, local_total_slots: usize, waypoint_capacity: usize) {
        if self.local_slots.len() < local_total_slots {
            self.local_slots
                .resize_with(local_total_slots, || NavSlotState {
                    waypoints: Vec::with_capacity(waypoint_capacity),
                    ..NavSlotState::default()
                });
        }
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.generation = 0;
            slot.invalidate();
        }
        for slot in &mut self.local_slots {
            slot.generation = 0;
            slot.invalidate();
        }
        self.agent_rows.clear();
    }

    /// Inspect cached path state for `entity` if generation matches.
    #[must_use]
    pub fn slot_state(&self, entity: EntityId) -> Option<&NavSlotState> {
        let bank = if entity.is_local() {
            &self.local_slots
        } else {
            &self.slots
        };
        let slot = bank.get(entity.table_slot() as usize)?;
        (slot.generation == entity.generation()).then_some(slot)
    }
}

/// Update `Mover3d` horizontal desired velocity (`velocity.x`, `velocity.z`) for all active
/// `(WorldTransform3d, NavAgent3d, Mover3d)` entities in ascending `EntityId` order (`NAV-3`, `ARCH-4`).
///
/// Preserves `mover.velocity.y` for gravity/jumping and allocates zero heap bytes in steady state
/// once active agents have cached their paths.
pub fn step_nav_agents_3d(
    world: &mut World,
    nav: &dyn NavQueryBackend,
    chunk_size: f32,
    cache: &mut NavSteeringCache,
) {
    cache.agent_rows.clear();

    let (Some(wt_id), Some(nav_id), Some(mover_id)) = (
        resolve_component_id::<WorldTransform3d>(world),
        resolve_component_id::<NavAgent3d>(world),
        resolve_component_id::<Mover3d>(world),
    ) else {
        return;
    };

    let total_slots = world.entities().total_slots() as usize;
    if cache.slots.len() < total_slots {
        cache.slots.resize_with(total_slots, NavSlotState::default);
    }
    let local_total_slots = world.entities().local_total_slots() as usize;
    if cache.local_slots.len() < local_total_slots {
        cache
            .local_slots
            .resize_with(local_total_slots, NavSlotState::default);
    }

    let wt_sz = core::mem::size_of::<WorldTransform3d>();
    let nav_sz = core::mem::size_of::<NavAgent3d>();
    let mover_sz = core::mem::size_of::<Mover3d>();

    {
        let entities = world.entities();
        let rows = &mut cache.agent_rows;
        WorldHost::for_each_read_pages(world, &[wt_id, nav_id, mover_id], &[], &mut |ids, cols| {
            let (wt_col, nav_col, mover_col) = (cols[0], cols[1], cols[2]);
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
                let agent =
                    NavAgent3d::read_component_bytes(&nav_col[i * nav_sz..(i + 1) * nav_sz]);
                let mover =
                    Mover3d::read_component_bytes(&mover_col[i * mover_sz..(i + 1) * mover_sz]);
                rows.push(NavAgentRow {
                    entity: eid,
                    transform,
                    agent,
                    mover,
                });
            }
        });
    }

    if cache.agent_rows.is_empty() {
        return;
    }

    cache
        .agent_rows
        .sort_unstable_by_key(|row| row.entity.raw());

    let nav_gen = nav.nav_generation();

    for idx in 0..cache.agent_rows.len() {
        let row = cache.agent_rows[idx];
        let s_idx = row.entity.table_slot() as usize;
        let slot_state = if row.entity.is_local() {
            &mut cache.local_slots[s_idx]
        } else {
            &mut cache.slots[s_idx]
        };

        if slot_state.generation != row.entity.generation() {
            slot_state.generation = row.entity.generation();
            slot_state.invalidate();
        }

        let mut agent = row.agent;
        let mut mover = row.mover;

        if !agent.has_goal {
            slot_state.invalidate();
            continue;
        }

        let current_pos = WorldPos3d::new(row.transform.chunk, row.transform.local_position);
        let raw_goal = WorldPos3d::new(agent.goal_chunk, agent.goal_local);
        let mut norm_goal = raw_goal;
        norm_goal.normalize(chunk_size);

        let to_goal = current_pos.delta_to(norm_goal, chunk_size);
        let horiz_dist_sq = to_goal.x * to_goal.x + to_goal.z * to_goal.z;
        let arrival_r = agent.arrival_radius.max(0.0);
        let vertical_tol = (mover.half_height + mover.radius)
            .mul_add(2.0, arrival_r)
            .max(2.0);

        if horiz_dist_sq <= arrival_r * arrival_r && to_goal.y.abs() <= vertical_tol {
            agent.reached_goal = true;
            agent.has_goal = false;
            agent.path_blocked = false;
            mover.velocity.x = 0.0;
            mover.velocity.z = 0.0;
            slot_state.invalidate();
            write_component_in_place(world, row.entity, nav_id, &agent);
            write_component_in_place(world, row.entity, mover_id, &mover);
            continue;
        }

        agent.reached_goal = false;

        let need_query = !slot_state.has_cached_path
            || slot_state.cached_goal != raw_goal
            || slot_state.cached_profile_id != agent.profile_id
            || slot_state.cached_nav_gen != nav_gen;

        if need_query {
            let found = nav.find_path(
                agent.profile_id,
                current_pos,
                norm_goal,
                &mut slot_state.waypoints,
            );
            slot_state.cached_goal = raw_goal;
            slot_state.cached_profile_id = agent.profile_id;
            slot_state.cached_nav_gen = nav_gen;
            if !found || slot_state.waypoints.is_empty() {
                slot_state.has_cached_path = false;
                slot_state.cursor = 0;
                agent.path_blocked = true;
                mover.velocity.x = 0.0;
                mover.velocity.z = 0.0;
                write_component_in_place(world, row.entity, nav_id, &agent);
                write_component_in_place(world, row.entity, mover_id, &mover);
                continue;
            }
            slot_state.has_cached_path = true;
            slot_state.cursor = 0;
            agent.path_blocked = false;
        }

        while slot_state.cursor < slot_state.waypoints.len() {
            let wp = slot_state.waypoints[slot_state.cursor];
            let delta = current_pos.delta_to(wp, chunk_size);
            let wp_horiz_sq = delta.x * delta.x + delta.z * delta.z;
            let is_last = slot_state.cursor + 1 == slot_state.waypoints.len();
            let reach = if is_last {
                arrival_r
            } else {
                arrival_r.max(0.25)
            };
            if wp_horiz_sq <= reach * reach {
                slot_state.cursor += 1;
            } else {
                break;
            }
        }

        let target = if slot_state.cursor < slot_state.waypoints.len() {
            slot_state.waypoints[slot_state.cursor]
        } else {
            norm_goal
        };

        let to_target = current_pos.delta_to(target, chunk_size);
        let horiz = Vec2::new(to_target.x, to_target.z);
        let len = horiz.length();
        if len > 1e-5 {
            let dir = horiz / len;
            mover.velocity.x = dir.x * agent.max_speed;
            mover.velocity.z = dir.y * agent.max_speed;
        } else {
            mover.velocity.x = 0.0;
            mover.velocity.z = 0.0;
        }

        write_component_in_place(world, row.entity, nav_id, &agent);
        write_component_in_place(world, row.entity, mover_id, &mover);
    }
}
