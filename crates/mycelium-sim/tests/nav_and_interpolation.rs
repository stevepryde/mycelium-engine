//! Multi-waypoint `NavAgent3d` steering across chunk boundaries, unreachable path handling,
//! and `PrevTransformCache` chunk-relative `alpha` interpolation tests (`NAV-3`, `REN-3`).

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use glam::{Quat, Vec3};
use mycelium_api::prelude::*;
use mycelium_api::{EmptySpatialNavBackend, NavQueryBackend, WorldPos3d};
use mycelium_ecs::World;

use mycelium_sim::{PrevPose3d, PrevTransformCache, SimRunner};

const CHUNK_SIZE: f32 = 32.0;

struct MockMultiWaypointNav {
    waypoints: Vec<WorldPos3d>,
    reachable: bool,
}

impl NavQueryBackend for MockMultiWaypointNav {
    fn find_path(
        &self,
        _profile_id: u32,
        _start: WorldPos3d,
        _goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        out_waypoints.clear();
        if !self.reachable {
            return false;
        }
        out_waypoints.extend_from_slice(&self.waypoints);
        true
    }

    fn find_path_slice(
        &self,
        _profile_id: u32,
        _start: WorldPos3d,
        _goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        if !self.reachable || out_waypoints.is_empty() || self.waypoints.is_empty() {
            return None;
        }
        let n = self.waypoints.len().min(out_waypoints.len());
        out_waypoints[..n].copy_from_slice(&self.waypoints[..n]);
        Some(n)
    }

    fn closest_nav_point(
        &self,
        _profile_id: u32,
        pos: WorldPos3d,
        _search_radius: f32,
    ) -> Option<WorldPos3d> {
        self.reachable.then_some(pos)
    }

    fn is_reachable(&self, _profile_id: u32, _start: WorldPos3d, _goal: WorldPos3d) -> bool {
        self.reachable
    }
}

#[test]
fn nav_agent_follows_multi_waypoint_path_across_chunk_boundary_and_preserves_y_velocity() {
    let mut world = World::new(10, 60, SimRole::Standalone);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = MockMultiWaypointNav {
        reachable: true,
        waypoints: vec![
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(28.0, 0.0, 10.0)),
            WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(1.0, 0.0, 10.0)),
            WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(6.0, 0.0, 18.0)),
        ],
    };
    let mut runner = SimRunner::new(60.0);

    let agent_ent = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            agent_ent,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(28.0, 0.9, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            agent_ent,
            Mover3d {
                velocity: Vec3::new(0.0, -3.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            agent_ent,
            NavAgent3d {
                goal_chunk: ChunkCoord::new(1, 0, 0),
                goal_local: Vec3::new(6.0, 0.0, 18.0),
                max_speed: 6.0,
                arrival_radius: 0.4,
                profile_id: 0,
                has_goal: true,
                reached_goal: false,
                path_blocked: false,
            },
        )
        .unwrap();

    // Step 1: verify steering preserves vertical velocity while accelerating horizontally toward wp1
    runner.step_tick(&mut world, &spatial, &nav, false);
    let mv_step1 = world.get_component::<Mover3d>(agent_ent).unwrap();
    assert!(
        (mv_step1.velocity.y - (-3.5)).abs() < 1e-5,
        "nav steering must preserve vertical velocity"
    );
    assert!(
        mv_step1.velocity.x > 5.9,
        "must steer along +X toward chunk 1, got {:?}",
        mv_step1.velocity
    );

    // Zero vertical velocity so the agent doesn't drift vertically in empty-space backend, and continue
    world
        .insert_component(
            agent_ent,
            Mover3d {
                velocity: Vec3::ZERO,
                ..mv_step1
            },
        )
        .unwrap();

    for _ in 0..240 {
        runner.step_tick(&mut world, &spatial, &nav, false);
        if world
            .get_component::<NavAgent3d>(agent_ent)
            .unwrap()
            .reached_goal
        {
            break;
        }
    }

    let final_nav = world.get_component::<NavAgent3d>(agent_ent).unwrap();
    let final_mv = world.get_component::<Mover3d>(agent_ent).unwrap();
    let final_wt = world.get_component::<WorldTransform3d>(agent_ent).unwrap();

    assert!(final_nav.reached_goal);
    assert!(!final_nav.has_goal);
    assert!(!final_nav.path_blocked);
    assert_eq!(final_mv.velocity.x, 0.0);
    assert_eq!(final_mv.velocity.z, 0.0);
    assert_eq!(final_wt.chunk, ChunkCoord::new(1, 0, 0));
    let dist_xz = Vec2::new(
        final_wt.local_position.x - 6.0,
        final_wt.local_position.z - 18.0,
    )
    .length();
    assert!(
        dist_xz <= 0.4,
        "expected within arrival_radius 0.4, got {dist_xz}"
    );
}

#[test]
fn nav_agent_marks_path_blocked_and_stops_when_unreachable() {
    let mut world = World::new(11, 60, SimRole::Standalone);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = MockMultiWaypointNav {
        reachable: false,
        waypoints: Vec::new(),
    };
    let mut runner = SimRunner::new(60.0);

    let ent = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            ent,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(2.0, 0.9, 2.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            ent,
            Mover3d {
                velocity: Vec3::new(4.0, 1.5, -2.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            ent,
            NavAgent3d {
                goal_chunk: ChunkCoord::new(5, 0, 5),
                goal_local: Vec3::new(10.0, 0.0, 10.0),
                max_speed: 5.0,
                arrival_radius: 0.5,
                has_goal: true,
                ..Default::default()
            },
        )
        .unwrap();

    runner.step_tick(&mut world, &spatial, &nav, false);
    let nav_state = world.get_component::<NavAgent3d>(ent).unwrap();
    let mv_state = world.get_component::<Mover3d>(ent).unwrap();

    assert!(nav_state.path_blocked);
    assert!(!nav_state.reached_goal);
    assert_eq!(mv_state.velocity.x, 0.0);
    assert_eq!(mv_state.velocity.z, 0.0);
    assert!((mv_state.velocity.y - 1.5).abs() < 1e-5);
}

#[test]
fn prev_transform_cache_interpolates_across_chunk_boundary_and_snaps_on_teleport_or_generation() {
    let mut cache = PrevTransformCache::new(32.0);
    let far_chunk = ChunkCoord::new(30_000, 0, -30_000);
    let next_chunk = ChunkCoord::new(30_001, 0, -30_000);
    let entity = EntityId::new(4, 1).unwrap();

    cache.record_prev_pose_3d(
        entity,
        PrevPose3d {
            chunk: far_chunk,
            local_position: Vec3::new(31.5, 1.0, 10.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            tick: 10,
        },
    );

    let current = WorldTransform3d {
        chunk: next_chunk,
        local_position: Vec3::new(0.5, 1.0, 10.0),
        rotation: Quat::from_rotation_y(FRAC_PI_2),
        scale: Vec3::splat(2.0),
        ..Default::default()
    };

    // alpha = 0.0 -> exact previous pose
    let (c0, p0, r0, s0) = cache.interpolated_world_transform3d(entity, &current, CHUNK_SIZE, 0.0);
    assert_eq!(c0, far_chunk);
    assert!((p0 - Vec3::new(31.5, 1.0, 10.0)).length() < 1e-5);
    assert!((r0 - Quat::IDENTITY).length() < 1e-5);
    assert!((s0 - Vec3::ONE).length() < 1e-5);

    // alpha = 0.5 -> exact midpoint on chunk boundary (32.0 -> normalized (30_001, 0, -30_000) local 0.0)
    let (c_mid, p_mid, r_mid, s_mid) =
        cache.interpolated_world_transform3d(entity, &current, CHUNK_SIZE, 0.5);
    assert_eq!(c_mid, next_chunk);
    assert!((p_mid - Vec3::new(0.0, 1.0, 10.0)).length() < 1e-5);
    assert!(r_mid.angle_between(Quat::from_rotation_y(FRAC_PI_4)) < 1e-3);
    assert!((s_mid - Vec3::splat(1.5)).length() < 1e-5);

    // alpha = 0.25 -> 31.75 in previous chunk
    let (c_q, p_q, _, _) = cache.interpolated_world_transform3d(entity, &current, CHUNK_SIZE, 0.25);
    assert_eq!(c_q, far_chunk);
    assert!((p_q - Vec3::new(31.75, 1.0, 10.0)).length() < 1e-5);

    // alpha = 1.0 -> exact current pose
    let (c1, p1, r1, s1) = cache.interpolated_world_transform3d(entity, &current, CHUNK_SIZE, 1.0);
    assert_eq!(c1, next_chunk);
    assert!((p1 - Vec3::new(0.5, 1.0, 10.0)).length() < 1e-5);
    assert!((r1 - Quat::from_rotation_y(FRAC_PI_2)).length() < 1e-5);
    assert!((s1 - Vec3::splat(2.0)).length() < 1e-5);

    // Teleport exceeding threshold (32m) snaps cleanly to current even at alpha = 0.5
    let teleported = WorldTransform3d {
        chunk: ChunkCoord::new(30_005, 0, -30_000),
        local_position: Vec3::new(2.0, 1.0, 10.0),
        ..current
    };
    let (ct, pt, _, _) = cache.interpolated_world_transform3d(entity, &teleported, CHUNK_SIZE, 0.5);
    assert_eq!(ct, teleported.chunk);
    assert_eq!(pt, teleported.local_position);

    // Generation mismatch snaps cleanly to current
    let reused_entity = EntityId::new(4, 2).unwrap();
    let (cg, pg, _, _) =
        cache.interpolated_world_transform3d(reused_entity, &current, CHUNK_SIZE, 0.5);
    assert_eq!(cg, current.chunk);
    assert_eq!(pg, current.local_position);
}

#[test]
fn sim_runner_advance_frame_drives_clock_and_captures_moving_only_excludes_static() {
    let mut world = World::new(22, 60, SimRole::Standalone);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut runner = SimRunner::new(60.0);

    let moving = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            moving,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(31.8, 0.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            moving,
            Mover3d {
                velocity: Vec3::new(24.0, 0.0, 0.0), // 0.4 m per tick -> crosses chunk 0 -> 1 on tick 1
                ..Default::default()
            },
        )
        .unwrap();

    let static_ent = world
        .spawn_immediate(None, EntityFlags::DEFAULT_STATIC, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            static_ent,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(5.0, 0.0, 5.0),
                ..Default::default()
            },
        )
        .unwrap();

    // Advance 1.5 fixed steps (25 ms at 60 Hz): clamped to 1 step, leaving alpha = 0.0 (render-paced clamp)
    // First advance 8 ms (0 steps, alpha ~= 0.48), then 16 ms (1 step, alpha ~= 0.44)
    let f0 = runner.advance_frame(Duration::from_millis(8), &mut world, &spatial, &nav, false);
    assert_eq!(f0.steps_run, 0);
    assert!(f0.alpha > 0.4 && f0.alpha < 0.6);

    let f1 = runner.advance_frame(Duration::from_millis(16), &mut world, &spatial, &nav, false);
    assert_eq!(f1.steps_run, 1);
    assert!(runner.prev_transforms.prev_pose_3d(moving).is_some());
    assert!(runner.prev_transforms.prev_pose_3d(static_ent).is_none());

    let curr = world.get_component::<WorldTransform3d>(moving).unwrap();
    assert_eq!(curr.chunk, ChunkCoord::new(1, 0, 0));
    let (ic, ip, _, _) = runner.interpolated_world_transform3d(moving, &curr, CHUNK_SIZE);
    let interp_x = ic.x as f32 * CHUNK_SIZE + ip.x;
    assert!(
        interp_x > 31.8 && interp_x < 32.2,
        "expected interpolated x in (31.8, 32.2), got {interp_x}"
    );
}

struct DynamicDoorNav {
    door_closed: bool,
    generation: u64,
    find_path_calls: AtomicUsize,
}

impl NavQueryBackend for DynamicDoorNav {
    fn nav_generation(&self) -> u64 {
        self.generation
    }

    fn find_path(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        self.find_path_calls.fetch_add(1, Ordering::Relaxed);
        out_waypoints.clear();
        out_waypoints.push(start);
        if self.door_closed {
            // Detour north (+Z) around newly closed door!
            out_waypoints.push(WorldPos3d::new(
                ChunkCoord::ZERO,
                Vec3::new(start.local.x, 0.0, 24.0),
            ));
        }
        out_waypoints.push(goal);
        true
    }

    fn find_path_slice(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        let mut tmp = Vec::new();
        if !self.find_path(0, start, goal, &mut tmp) || out_waypoints.is_empty() {
            return None;
        }
        let n = tmp.len().min(out_waypoints.len());
        out_waypoints[..n].copy_from_slice(&tmp[..n]);
        Some(n)
    }

    fn closest_nav_point(
        &self,
        _profile_id: u32,
        pos: WorldPos3d,
        _search_radius: f32,
    ) -> Option<WorldPos3d> {
        Some(pos)
    }

    fn is_reachable(&self, _profile_id: u32, _start: WorldPos3d, _goal: WorldPos3d) -> bool {
        true
    }
}

#[test]
fn nav_agent_immediately_repaths_on_next_tick_when_door_closes_and_bumps_nav_generation() {
    let mut world = World::new(33, 60, SimRole::Standalone);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut nav = DynamicDoorNav {
        door_closed: false,
        generation: 1,
        find_path_calls: AtomicUsize::new(0),
    };
    let mut runner = SimRunner::new(60.0);

    let agent_ent = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            agent_ent,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(4.0, 0.0, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(agent_ent, Mover3d::default())
        .unwrap();
    world
        .insert_component(
            agent_ent,
            NavAgent3d {
                goal_chunk: ChunkCoord::ZERO,
                goal_local: Vec3::new(26.0, 0.0, 10.0),
                max_speed: 6.0,
                arrival_radius: 0.4,
                profile_id: 0,
                has_goal: true,
                ..Default::default()
            },
        )
        .unwrap();

    // Tick 1 (door open, gen=1): queries once and steers straight along +X.
    runner.step_tick(&mut world, &spatial, &nav, false);
    assert_eq!(nav.find_path_calls.load(Ordering::Relaxed), 1);
    let mv1 = world.get_component::<Mover3d>(agent_ent).unwrap();
    assert!(mv1.velocity.x > 5.9 && mv1.velocity.z.abs() < 1e-4);

    // Tick 2 (door still open, gen=1): reuses cached path without re-querying!
    runner.step_tick(&mut world, &spatial, &nav, false);
    assert_eq!(nav.find_path_calls.load(Ordering::Relaxed), 1);

    // Close the door before Tick 3 (bumping `nav_generation` 1 -> 2):
    // `step_nav_agents_3d` must immediately re-query on Tick 3 and steer along +Z detour!
    nav.door_closed = true;
    nav.generation = 2;
    runner.step_tick(&mut world, &spatial, &nav, false);
    assert_eq!(nav.find_path_calls.load(Ordering::Relaxed), 2);
    let mv3 = world.get_component::<Mover3d>(agent_ent).unwrap();
    assert!(
        mv3.velocity.z > 5.9,
        "NavAgent3d must immediately steer along +Z detour on the very next tick after door closes, got {:?}",
        mv3.velocity
    );
}

#[test]
fn prev_transform_cache_and_sim_runner_interpolate_local_slot_bit_entities() {
    let mut world = World::new(44, 60, SimRole::Client);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut runner = SimRunner::new(60.0);

    // Spawn client-local (`LOCAL_SLOT_BIT`) 3D and 2D entities (and even alocal NavAgent3d!).
    let local_3d =
        world.spawn_local_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("local_vfx_3d"));
    let local_2d =
        world.spawn_local_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("local_vfx_2d"));
    assert!(local_3d.is_local() && local_2d.is_local());

    world
        .insert_component(
            local_3d,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(2.0, 1.0, 4.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            local_3d,
            Mover3d {
                velocity: Vec3::new(12.0, 0.0, 0.0), // +0.2 m per tick at 60 Hz
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            local_3d,
            NavAgent3d {
                goal_chunk: ChunkCoord::ZERO,
                goal_local: Vec3::new(14.0, 1.0, 4.0),
                max_speed: 12.0,
                arrival_radius: 0.4,
                has_goal: true,
                ..Default::default()
            },
        )
        .unwrap();

    world
        .insert_component(
            local_2d,
            Transform2d {
                position: Vec2::new(10.0, 20.0),
                rotation: 0.0,
                scale: Vec2::ONE,
                ..Transform2d::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            local_2d,
            Mover2d {
                velocity: Vec2::new(0.0, 60.0), // +1.0 per tick at 60 Hz
                ..Default::default()
            },
        )
        .unwrap();

    // Step 1 tick: exercises `PrevTransformCache::capture_pre_tick`, `NavSteeringCache`, and movers on `LOCAL_SLOT_BIT`!
    runner.step_tick(&mut world, &spatial, &nav, false);

    let prev3 = runner
        .prev_transforms
        .prev_pose_3d(local_3d)
        .expect("captured pre-tick 3D pose for LOCAL_SLOT_BIT entity");
    assert!((prev3.local_position - Vec3::new(2.0, 1.0, 4.0)).length() < 1e-5);

    let cur3 = world.get_component::<WorldTransform3d>(local_3d).unwrap();
    assert!((cur3.local_position - Vec3::new(2.2, 1.0, 4.0)).length() < 1e-4);
    let (ic, ip, _, _) = runner
        .prev_transforms
        .interpolated_world_transform3d(local_3d, &cur3, CHUNK_SIZE, 0.5);
    assert_eq!(ic, ChunkCoord::ZERO);
    assert!(
        (ip - Vec3::new(2.1, 1.0, 4.0)).length() < 1e-4,
        "expected midpoint (2.1, 1.0, 4.0), got {ip:?}"
    );

    let prev2 = runner
        .prev_transforms
        .prev_pose_2d(local_2d)
        .expect("captured pre-tick 2D pose for LOCAL_SLOT_BIT entity");
    assert!((prev2.position - Vec2::new(10.0, 20.0)).length() < 1e-5);
    let cur2 = world.get_component::<Transform2d>(local_2d).unwrap();
    let (ip2, _, _) = runner
        .prev_transforms
        .interpolated_transform2d(local_2d, &cur2, 0.5);
    assert!((ip2 - Vec2::new(10.0, 20.5)).length() < 1e-4);

    // Also verify manual `record_prev_pose_3d` on an explicit `EntityId::new_local` uses dense `table_slot()`.
    let manual_local = EntityId::new_local(3, 5).unwrap();
    let mut manual_cache = PrevTransformCache::new(32.0);
    manual_cache.record_prev_pose_3d(
        manual_local,
        PrevPose3d {
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::new(0.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            tick: 1,
        },
    );
    let (_, mid_manual, _, _) = manual_cache.interpolated_world_transform3d(
        manual_local,
        &WorldTransform3d {
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::new(4.0, 0.0, 0.0),
            ..Default::default()
        },
        CHUNK_SIZE,
        0.25,
    );
    assert!((mid_manual - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);
}
