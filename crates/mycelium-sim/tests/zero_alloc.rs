//! Steady-state 100-tick / 200-entity zero-heap-allocation test for `SimRunner::step_tick` (`ARCH-4`, `D-21`).

use std::sync::atomic::{AtomicUsize, Ordering};

use glam::{Vec2, Vec3};
use mycelium_api::prelude::*;
use mycelium_api::{
    GroundHit3d, LogicModuleHeader, LogicVTable, NavQueryBackend, OverlapHit3d, RayHit3d,
    SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_test_alloc::{CountingAllocator, count_allocations};
use sgl_physics::{Contacts, Floor, MoverState, Unanswered};

use mycelium_sim::SimRunner;

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

struct ZeroAllocSpatialNavBackend {
    chunk_size: f32,
}

impl SpatialQueryBackend for ZeroAllocSpatialNavBackend {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        _base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        *out_contacts = Contacts {
            floor: true,
            last_floor_normal: Vec3::Y,
            last_floor_id: Some(1),
            desired: mover.velocity * dt,
            effective: mover.velocity * dt,
            ..Contacts::default()
        };
        Ok(MoverState {
            position: local_pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: Some(Floor {
                normal: Vec3::Y,
                id: 1,
            }),
        })
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn pick_ray3d(
        &self,
        _origin: WorldPos3d,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
    ) -> Option<RayHit3d> {
        None
    }

    fn cast_sphere3d(
        &self,
        _origin: WorldPos3d,
        _radius: f32,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
        _ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(
        &self,
        _pos: WorldPos3d,
        _radius: f32,
        _max_drop: f32,
        _mask: u32,
    ) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        _out: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
    }
}

impl NavQueryBackend for ZeroAllocSpatialNavBackend {
    fn find_path(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        out_waypoints.clear();
        out_waypoints.push(start);
        out_waypoints.push(WorldPos3d::new(
            ChunkCoord::new(500, 0, 0),
            Vec3::new(16.0, 0.0, 16.0),
        ));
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
        let pts = [
            start,
            WorldPos3d::new(ChunkCoord::new(500, 0, 0), Vec3::new(16.0, 0.0, 16.0)),
            goal,
        ];
        if out_waypoints.is_empty() {
            return None;
        }
        let n = pts.len().min(out_waypoints.len());
        out_waypoints[..n].copy_from_slice(&pts[..n]);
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

static COLLISION_READ_COUNT: AtomicUsize = AtomicUsize::new(0);
static SPATIAL_NAV_QUERY_COUNT: AtomicUsize = AtomicUsize::new(0);

fn gameplay_queries_zero_alloc(ctx: &mut SystemCtx<'_>) {
    let origin = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 2.0, 4.0));
    let _ = ctx.raycast3d(
        ChunkCoord::ZERO,
        Vec3::new(4.0, 2.0, 4.0),
        Vec3::NEG_Y,
        10.0,
        LAYER_ALL,
    );
    let _ = ctx.cast_sphere3d(origin, 0.4, Vec3::X, 10.0, LAYER_ALL, None);
    let _ = ctx.ground_under3d(origin, 0.4, 10.0, LAYER_ALL);
    let mut ov = [OverlapHit3d::EMPTY; 8];
    let _ = ctx.overlap_sphere3d(origin, 2.0, LAYER_ALL, &mut ov);
    let mut wps = [WorldPos3d::default(); 8];
    let goal = WorldPos3d::new(ChunkCoord::new(500, 0, 0), Vec3::new(20.0, 0.0, 20.0));
    let path = ctx.nav_find_path(0, origin, goal, &mut wps);
    assert!(path.is_some());
    assert!(ctx.nav_closest_point(0, origin, 4.0).is_some());
    assert!(ctx.nav_is_reachable(0, origin, goal));
    SPATIAL_NAV_QUERY_COUNT.fetch_add(1, Ordering::Relaxed);
}

fn read_collisions_postsim(ctx: &mut SystemCtx<'_>) {
    ctx.read_events::<CollisionEvent3d>(|_ev| {
        COLLISION_READ_COUNT.fetch_add(1, Ordering::Relaxed);
    });
    ctx.read_events::<CrushEvent3d>(|_ev| {});
}

static ZA_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("gameplay_queries_zero_alloc", gameplay_queries_zero_alloc)
        .in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("read_collisions_postsim", read_collisions_postsim)
        .in_phase(SystemPhase::PostSim),
];

static ZA_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: ZA_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn sim_runner_performs_zero_heap_allocations_across_100_ticks_with_200_nav_movers() {
    let mut world = World::new(2026, 60, SimRole::Standalone);
    world.apply_logic_module(&ZA_VTABLE).unwrap();

    let backend = ZeroAllocSpatialNavBackend { chunk_size: 32.0 };
    let mut runner = SimRunner::new(60.0);

    for i in 0..200 {
        let e = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let row = (i / 20) as f32;
        let col = (i % 20) as f32;
        world
            .insert_component(
                e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(col * 0.75, 0.9, row * 1.5),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                e,
                Mover3d {
                    radius: 0.4,
                    half_height: 0.5,
                    soft_push_limit: 0.05,
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                e,
                NavAgent3d {
                    goal_chunk: ChunkCoord::new(1_000, 0, 0),
                    goal_local: Vec3::new(16.0, 0.0, row * 1.5),
                    max_speed: 4.5,
                    arrival_radius: 0.5,
                    has_goal: true,
                    ..Default::default()
                },
            )
            .unwrap();
    }

    // Warm up caches, waypoint buffers, scratch vectors, and double-buffered event queues.
    for _ in 0..5 {
        runner.step_tick(&mut world, &backend, &backend, false);
    }

    COLLISION_READ_COUNT.store(0, Ordering::Relaxed);
    let pool_before = world.page_pool().stats();
    let arena_before = world.arena().blob_page_count();

    let allocs = count_allocations(|| {
        for _ in 0..100 {
            runner.step_tick(&mut world, &backend, &backend, false);
        }
    });

    assert_eq!(
        allocs, 0,
        "expected 0 steady-state heap allocations across 100 ticks of 200 Mover3d+NavAgent3d entities, got {allocs}"
    );
    assert_eq!(world.tick(), 105);
    assert_eq!(
        COLLISION_READ_COUNT.load(Ordering::Relaxed),
        100 * 200,
        "expected all 200 CollisionEvent3d records read per tick across 100 ticks"
    );
    assert_eq!(world.page_pool().stats(), pool_before);
    assert_eq!(world.arena().blob_page_count(), arena_before);

    // Keeping the menu alive should neither run a single mover nor allocate.
    let menu = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(menu, GameplayPause { active: true })
        .unwrap();
    runner.step_tick(&mut world, &backend, &backend, false);
    let before = COLLISION_READ_COUNT.load(Ordering::Relaxed);
    let paused_allocs = count_allocations(|| {
        for _ in 0..10 {
            runner.step_tick(&mut world, &backend, &backend, false);
        }
    });
    assert_eq!(paused_allocs, 0);
    assert_eq!(COLLISION_READ_COUNT.load(Ordering::Relaxed), before);
}
