//! 60-second `RewindRing` deterministic tick & `BLAKE3` digest reconstruction test (`ECS-8`, `ECS-9`).

use bytemuck::{Pod, Zeroable};
use mycelium_api::prelude::*;
use mycelium_api::{ComponentBinding, LogicModuleHeader, LogicVTable};
use mycelium_ecs::{RewindRing, World};

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "runner_state")]
#[repr(C)]
struct RunnerState {
    pub x: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub delta_yaw: f32,
    pub delta_pitch: f32,
    pub score: i32,
}

fn runner_sys(ctx: &mut SystemCtx<'_>) {
    let move_right = ctx.action_held(1, "move_right");
    let jump = ctx.action_held(1, "jump");
    let aim = ctx.player_aim(1);
    let r = ctx.random_u64() & 0xF;
    ctx.for_each_pod_slice_mut::<RunnerState>(|_ids, slice| {
        for s in slice {
            if move_right {
                s.x += 1.5;
            }
            if jump {
                s.score += 10 + (r as i32);
            }
            s.yaw = aim.yaw;
            s.pitch = aim.pitch;
            s.delta_yaw = aim.delta_yaw;
            s.delta_pitch = aim.delta_pitch;
        }
    });
}

static REWIND_COMPONENTS: &[ComponentBinding] = &[ComponentBinding::of::<RunnerState>()];
static REWIND_SYSTEMS: &[SystemDescriptor] = &[SystemDescriptor::new("runner_sys", runner_sys)];
static REWIND_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: REWIND_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: REWIND_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn rewind_ring_60s_reconstructs_exact_tick_and_blake3_digest() {
    let mut world = World::new(999, 60, SimRole::Standalone);
    world.apply_logic_module(&REWIND_VTABLE).unwrap();
    world.set_players(&[1]);

    let runner = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("p1"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(runner, RunnerState::default())
        .unwrap();

    let mut ring = RewindRing::new();
    let mut recorded_digests: Vec<(u64, sgl_core::Digest)> = Vec::new();

    // Run 3,600 ticks (60 seconds at 60 Hz) with varying player actions and per-tick PlayerAim.
    for t in 1..=3_600u64 {
        world.set_player_action(1, "move_right", t % 3 != 0, 1.0);
        world.set_player_action(1, "jump", t % 17 == 0, 1.0);
        world.set_player_aim(1, (t as f32) * 0.02, ((t as f32) * 0.01).sin() * 0.6);
        ring.step_and_record(&mut world);
        if t % 127 == 0 || t == 2_400 || t == 3_600 || t == 1_234 {
            recorded_digests.push((t, world.state_digest()));
        }
    }

    assert_eq!(ring.keyframe_count(), 60);
    assert_eq!(ring.earliest_tick(), Some(0));
    assert_eq!(ring.latest_tick(), Some(3_600));

    // Scrub backwards and forwards across keyframes and mid-interval ticks, verifying exact digests.
    for &(target_tick, expected_digest) in recorded_digests.iter().rev() {
        ring.reconstruct_tick(&mut world, target_tick).unwrap();
        assert_eq!(world.tick(), target_tick);
        assert_eq!(
            world.state_digest(),
            expected_digest,
            "digest mismatch reconstructing tick {target_tick}"
        );
    }

    // Stepping past 3,600 evicts keyframe 0 and advances the 60s window to [60, 3601].
    ring.reconstruct_tick(&mut world, 3_600).unwrap();
    ring.step_and_record(&mut world);
    assert_eq!(ring.keyframe_count(), 60);
    assert_eq!(ring.earliest_tick(), Some(60));
    assert_eq!(ring.latest_tick(), Some(3_601));

    // Out-of-range ticks fail cleanly.
    assert!(ring.reconstruct_tick(&mut world, 59).is_err());
    assert!(ring.reconstruct_tick(&mut world, 3_602).is_err());
}

#[test]
fn subtick_aim_deltas_match_single_set_aim_and_clear_on_idle_tick() {
    let mut world_sub = World::new(77, 60, SimRole::Standalone);
    world_sub.apply_logic_module(&REWIND_VTABLE).unwrap();
    world_sub.set_players(&[1]);
    let r_sub = world_sub
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("p1"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world_sub
        .insert_component(r_sub, RunnerState::default())
        .unwrap();

    let mut world_single = world_sub.fork();

    for _ in 0..16 {
        world_sub.add_player_aim_delta(1, 0.0625, 0.03125);
    }
    world_single.set_player_aim(1, 1.0, 0.5);

    assert_eq!(world_sub.player_aim(1), world_single.player_aim(1));

    world_sub.step();
    world_single.step();

    let s_sub = world_sub.get_component::<RunnerState>(r_sub).unwrap();
    let s_single = world_single.get_component::<RunnerState>(r_sub).unwrap();
    assert_eq!(s_sub, s_single);
    assert_eq!(s_sub.yaw, 1.0);
    assert_eq!(s_sub.pitch, 0.5);
    assert_eq!(s_sub.delta_yaw, 1.0);
    assert_eq!(s_sub.delta_pitch, 0.5);
    assert_eq!(world_sub.state_digest(), world_single.state_digest());

    // Idle next tick keeps (yaw, pitch) while clearing (delta_yaw, delta_pitch) to 0.0.
    world_sub.step();
    let s_idle = world_sub.get_component::<RunnerState>(r_sub).unwrap();
    assert_eq!(s_idle.yaw, 1.0);
    assert_eq!(s_idle.pitch, 0.5);
    assert_eq!(s_idle.delta_yaw, 0.0);
    assert_eq!(s_idle.delta_pitch, 0.0);
}
