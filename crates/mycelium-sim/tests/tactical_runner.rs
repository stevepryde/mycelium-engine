//! `AGT-10`: Closed-loop 60 Hz tactical command sequence tests on [`SimRunner`].

use std::sync::atomic::{AtomicUsize, Ordering};

use glam::Vec3;
use mycelium_api::prelude::*;
use mycelium_api::{EmptySpatialNavBackend, NavQueryBackend, WorldPos3d};
use mycelium_ecs::World;
use mycelium_sim::{SimRunner, TacticalCommand, TacticalGoalPos, TacticalStopReason};

const CHUNK_SIZE: f32 = 32.0;

static INTERACT_TICKS: AtomicUsize = AtomicUsize::new(0);
static SPRINT_TICKS: AtomicUsize = AtomicUsize::new(0);

fn record_action_system(ctx: &mut SystemCtx<'_>) {
    if ctx.action_held(0, "interact") {
        INTERACT_TICKS.fetch_add(1, Ordering::Relaxed);
    }
    if ctx.action_held(0, "sprint") {
        SPRINT_TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

struct BlockedNav;

impl NavQueryBackend for BlockedNav {
    fn find_path(
        &self,
        _profile_id: u32,
        _start: WorldPos3d,
        _goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        out_waypoints.clear();
        false
    }

    fn find_path_slice(
        &self,
        _profile_id: u32,
        _start: WorldPos3d,
        _goal: WorldPos3d,
        _out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        None
    }

    fn closest_nav_point(
        &self,
        _profile_id: u32,
        _pos: WorldPos3d,
        _search_radius: f32,
    ) -> Option<WorldPos3d> {
        None
    }

    fn is_reachable(&self, _profile_id: u32, _start: WorldPos3d, _goal: WorldPos3d) -> bool {
        false
    }
}

#[test]
fn tactical_sequence_crosses_chunk_boundary_looks_interacts_and_waits() {
    INTERACT_TICKS.store(0, Ordering::Relaxed);
    SPRINT_TICKS.store(0, Ordering::Relaxed);

    let mut world = World::new(41, 60, SimRole::Standalone);
    world
        .register_host_system(SystemDescriptor::new(
            "record_actions",
            record_action_system,
        ))
        .unwrap();
    world.set_players(&[0]);

    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut runner = SimRunner::new(60.0);

    let actor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("player"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(actor, WorldTransform3d::default())
        .unwrap();
    world.insert_component(actor, Mover3d::default()).unwrap();
    world
        .insert_component(actor, NavAgent3d::default())
        .unwrap();

    let terminal = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("terminal"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            terminal,
            WorldTransform3d {
                chunk: ChunkCoord::new(1, 0, 0),
                local_position: Vec3::new(3.5, 0.0, 12.0),
                ..Default::default()
            },
        )
        .unwrap();

    let commands = vec![
        TacticalCommand::Teleport {
            actor,
            to: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(28.0, 0.0, 10.0)),
        },
        TacticalCommand::MoveTo {
            actor,
            goal: TacticalGoalPos::WorldPos(WorldPos3d::new(
                ChunkCoord::new(1, 0, 0),
                Vec3::new(2.0, 0.0, 12.0),
            )),
            arrival_radius: 0.4,
            speed_override: Some(12.0),
            timeout_ticks: 120,
        },
        TacticalCommand::LookAt {
            actor,
            target: TacticalGoalPos::Entity(terminal),
        },
        TacticalCommand::Interact {
            player: 0,
            actor,
            target: TacticalGoalPos::Entity(terminal),
            max_reach: 2.5,
        },
        TacticalCommand::TapAction {
            player: 0,
            action: "interact".to_string(),
        },
        TacticalCommand::HoldAction {
            player: 0,
            action: "sprint".to_string(),
            ticks: 3,
            value: 1.0,
        },
        TacticalCommand::WaitTicks { ticks: 5 },
    ];

    let report =
        runner.run_tactical_commands(&mut world, &spatial, &nav, &commands, false, |_| None);
    assert!(report.completed, "expected completion, got {report:?}");
    assert_eq!(report.steps_completed, commands.len());
    assert_eq!(report.stop_reason, TacticalStopReason::Completed);
    assert_eq!(report.final_tick, report.ticks_elapsed);

    let wt = world.get_component::<WorldTransform3d>(actor).unwrap();
    assert_eq!(wt.chunk, ChunkCoord::new(1, 0, 0));
    let forward = wt.rotation * Vec3::NEG_Z;
    assert!(
        forward.x > 0.9,
        "actor should face +X toward terminal, got forward={forward:?}"
    );

    // 1 tick from Interact + 1 tick from TapAction = 2 ticks held; cleanly released afterward.
    assert_eq!(INTERACT_TICKS.load(Ordering::Relaxed), 2);
    assert_eq!(SPRINT_TICKS.load(Ordering::Relaxed), 3);

    // Verify actions were cleanly released after completion.
    runner.step_tick(&mut world, &spatial, &nav, false);
    assert_eq!(INTERACT_TICKS.load(Ordering::Relaxed), 2);
    assert_eq!(SPRINT_TICKS.load(Ordering::Relaxed), 3);

    // Restored speed_override after MoveTo.
    let nav_state = world.get_component::<NavAgent3d>(actor).unwrap();
    assert!((nav_state.max_speed - NavAgent3d::default().max_speed).abs() < 1e-5);
    assert!(!nav_state.has_goal);
}

#[test]
fn tactical_sequence_halts_on_callback_and_reports_step_failure() {
    let mut world = World::new(42, 60, SimRole::Standalone);
    let spatial = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut runner = SimRunner::new(60.0);

    let actor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("player"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            actor,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(2.0, 0.0, 2.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(actor, Mover3d::default()).unwrap();
    world
        .insert_component(actor, NavAgent3d::default())
        .unwrap();

    // 1. Early halt from per_tick_hook
    let commands = vec![
        TacticalCommand::MoveTo {
            actor,
            goal: TacticalGoalPos::WorldPos(WorldPos3d::new(
                ChunkCoord::ZERO,
                Vec3::new(20.0, 0.0, 2.0),
            )),
            arrival_radius: 0.4,
            speed_override: Some(6.0),
            timeout_ticks: 300,
        },
        TacticalCommand::WaitTicks { ticks: 10 },
    ];
    let halt_report =
        runner.run_tactical_commands(&mut world, &spatial, &nav, &commands, true, |w| {
            if w.tick() >= 7 {
                Some("watchpoint triggered at x threshold".to_string())
            } else {
                None
            }
        });
    assert!(!halt_report.completed);
    assert_eq!(halt_report.steps_completed, 0);
    assert_eq!(halt_report.final_tick, 7);
    assert_eq!(
        halt_report.stop_reason,
        TacticalStopReason::HaltedByCallback {
            step_index: 0,
            tick: 7,
            detail: "watchpoint triggered at x threshold".to_string(),
        }
    );

    // 2. StepFailed on blocked navigation path
    let blocked_cmds = vec![TacticalCommand::MoveTo {
        actor,
        goal: TacticalGoalPos::WorldPos(WorldPos3d::new(
            ChunkCoord::ZERO,
            Vec3::new(25.0, 0.0, 2.0),
        )),
        arrival_radius: 0.4,
        speed_override: None,
        timeout_ticks: 30,
    }];
    let blocked_report = runner.run_tactical_commands(
        &mut world,
        &spatial,
        &BlockedNav,
        &blocked_cmds,
        false,
        |_| None,
    );
    assert!(!blocked_report.completed);
    assert!(matches!(
        blocked_report.stop_reason,
        TacticalStopReason::StepFailed { step_index: 0, .. }
    ));

    // 3. StepFailed when Interact target exceeds max_reach
    let far_interact = vec![TacticalCommand::Interact {
        player: 0,
        actor,
        target: TacticalGoalPos::WorldPos(WorldPos3d::new(
            ChunkCoord::ZERO,
            Vec3::new(20.0, 0.0, 20.0),
        )),
        max_reach: 2.0,
    }];
    let reach_report =
        runner.run_tactical_commands(&mut world, &spatial, &nav, &far_interact, false, |_| None);
    assert!(!reach_report.completed);
    assert!(matches!(
        reach_report.stop_reason,
        TacticalStopReason::StepFailed { step_index: 0, .. }
    ));
}
