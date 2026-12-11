//! Steady-state 100-tick / 1,000-entity zero-heap-allocation test (`ARCH-4`, `D-21`).

use bytemuck::{Pod, Zeroable};
use mycelium_api::prelude::*;
use mycelium_api::{ComponentBinding, LogicModuleHeader, LogicVTable};
use mycelium_ecs::World;
use mycelium_test_alloc::{CountingAllocator, count_allocations};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "particle_pos")]
#[repr(C)]
struct ParticlePos {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "particle_vel")]
#[repr(C)]
struct ParticleVel {
    pub vx: f32,
    pub vy: f32,
    pub vz: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Event)]
#[event(slug = "tick_pulse")]
#[repr(C)]
struct TickPulse {
    pub sum_x: f32,
}

fn integrate_vel_sys(ctx: &mut SystemCtx<'_>) {
    let dt = ctx.dt();
    let aim = ctx.player_aim(0);
    let boost = if ctx.action_held(0, "boost") {
        1.0 + aim.delta_yaw.abs()
    } else {
        1.0
    };
    ctx.set_pointer_capture_requested(true);
    ctx.for_each_mut_with1::<ParticlePos, ParticleVel>(|_id, pos, vel| {
        pos.x += vel.vx * dt * boost;
        pos.y += vel.vy * dt;
        pos.z += vel.vz * dt;
    });
}

fn simd_damp_vel_sys(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_pod_slice_mut::<ParticleVel>(|_ids, slice| {
        for v in slice {
            v.vx *= 0.999;
            v.vy *= 0.999;
            v.vz *= 0.999;
        }
    });
}

fn emit_pulse_sys(ctx: &mut SystemCtx<'_>) {
    let mut sum_x = 0.0f32;
    ctx.for_each1::<ParticlePos>(|_id, p| {
        sum_x += p.x * 0.001;
    });
    ctx.emit(TickPulse { sum_x });
}

fn consume_pulse_sys(ctx: &mut SystemCtx<'_>) {
    let mut total = 0.0f32;
    ctx.read_events::<TickPulse>(|ev| {
        total += ev.sum_x;
    });
    let _ = total;
}

static ZA_COMPONENTS: &[ComponentBinding] = &[
    ComponentBinding::of::<ParticlePos>(),
    ComponentBinding::of::<ParticleVel>(),
];
static ZA_EVENTS: &[mycelium_api::schema::SchemaDescriptor] = &[TickPulse::SCHEMA];
static ZA_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("integrate_vel", integrate_vel_sys).in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("simd_damp_vel", simd_damp_vel_sys)
        .in_phase(SystemPhase::Gameplay)
        .after(&["integrate_vel"]),
    SystemDescriptor::new("emit_pulse", emit_pulse_sys)
        .in_phase(SystemPhase::Gameplay)
        .after(&["simd_damp_vel"]),
    SystemDescriptor::new("consume_pulse", consume_pulse_sys).in_phase(SystemPhase::PostSim),
];

static ZA_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: ZA_COMPONENTS,
    events: ZA_EVENTS,
    tuners: &[],
    intents: &[],
    systems: ZA_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn steady_state_step_performs_zero_page_allocations_over_1000_entities() {
    let mut world = World::new(2026, 60, SimRole::Standalone);
    world.apply_logic_module(&ZA_VTABLE).unwrap();

    for i in 0..1_000 {
        let e = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        world
            .insert_component(
                e,
                ParticlePos {
                    x: i as f32,
                    y: 0.0,
                    z: 0.0,
                },
            )
            .unwrap();
        world
            .insert_component(
                e,
                ParticleVel {
                    vx: 1.0,
                    vy: 0.5,
                    vz: -0.25,
                },
            )
            .unwrap();
    }

    // Warm up event ring, input entries, & caches for 5 ticks.
    world.set_players(&[0]);
    for _ in 0..5 {
        world.set_player_action(0, "boost", true, 1.0);
        world.add_player_aim_delta(0, 0.01, 0.005);
        world.step();
    }

    let pool_stats_before = world.page_pool().stats();
    let arena_pages_before = world.arena().blob_page_count();

    let heap_allocs = count_allocations(|| {
        for i in 0..100u32 {
            world.set_player_action(0, "boost", i % 2 == 0, 1.0);
            world.add_player_aim_delta(0, 0.015, -0.002);
            world.step();
        }
    });

    assert_eq!(
        heap_allocs, 0,
        "expected 0 steady-state heap allocations across 100 ticks over 1,000 entities, got {heap_allocs}"
    );
    assert_eq!(world.tick(), 105);
    assert_eq!(world.page_pool().stats(), pool_stats_before);
    assert_eq!(world.arena().blob_page_count(), arena_pages_before);
}
