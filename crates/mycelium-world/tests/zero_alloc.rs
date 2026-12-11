//! `ARCH-4`: Enforce zero steady-state heap allocations using `CountingAllocator` across
//! warmed `HierarchyTransformCache::update`, `WorldManager::step_mover3d`,
//! `WorldManager::pick_ray3d`, and `WorldManager::find_path`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, Mover3d, Transform3d, WorldTransform3d};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, LAYER_ACTOR, LAYER_ALL, LAYER_SENSOR, LAYER_WINDOW_BLOCK_SHOT,
    LAYER_WORLD_SOLID, LogicModuleHeader, LogicVTable, NavQueryBackend, OverlapHit3d,
    ProcGenDescriptor, SpatialQueryBackend, SystemCtx, SystemDescriptor, SystemPhase,
    TerrainSample, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use mycelium_test_alloc::{CountingAllocator, count_allocations};
use mycelium_world::WorldManager;
use sgl_physics::Contacts;

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

/// Serialize tests sharing global `CountingAllocator` counters.
static ALLOC_TEST_LOCK: Mutex<()> = Mutex::new(());

fn flat_terrain(_ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 0
        };
        17 * 17
    ];
}

#[test]
fn zero_steady_state_allocations() {
    let _guard = ALLOC_TEST_LOCK.lock().unwrap();
    let mut world = World::new(123, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 123);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "flat",
        priority: 0,
        generate: flat_terrain,
    }]);
    mgr.queue_chunk(ChunkCoord::new(0, 0, 0));
    mgr.queue_chunk(ChunkCoord::new(1, 0, 0));
    mgr.flush_all_pending_for_tests(&mut world);

    // Build a parent-child hierarchy + static box obstacle.
    let root = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("root"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            root,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(8.0, 0.9, 8.0),
                ..Default::default()
            },
        )
        .unwrap();
    let child = world
        .spawn_immediate(
            Some(root),
            EntityFlags::DEFAULT_ACTOR,
            Some("child"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(child, Transform3d::from_xyz(1.0, 2.0, 0.0))
        .unwrap();

    let box_ent = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("wall"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            box_ent,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 1.0, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            box_ent,
            Collider3d {
                half_extents: Vec3::new(1.0, 1.0, 1.0),
                ..Default::default()
            },
        )
        .unwrap();

    mgr.physics.sync_from_world(&world);

    // Warm up every path so capacities reach steady state.
    mgr.hierarchy.update(&world, 32.0);
    let mover = Mover3d {
        velocity: Vec3::new(2.0, -1.0, 0.0),
        ..Default::default()
    };
    let mut contacts = Contacts::default();
    let _ = mgr
        .step_mover3d(
            ChunkCoord::ZERO,
            Vec3::new(4.0, 0.91, 4.0),
            &mover,
            1.0 / 60.0,
            0,
            &mut contacts,
        )
        .unwrap();
    let ray_origin = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(16.0, 5.0, 16.0));
    let hit = mgr.pick_ray3d(ray_origin, Vec3::NEG_Y, 10.0, u32::MAX);
    assert!(hit.is_some());

    let mut waypoints = Vec::with_capacity(256);
    let nav_start = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 0.0, 4.0));
    let nav_goal = WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(12.0, 0.0, 20.0));
    assert!(mgr.find_path(0, nav_start, nav_goal, &mut waypoints));

    // Advance one tick and mutate `root` so `HierarchyTransformCache::update` actually recomputes!
    world.step();
    world
        .insert_component(
            root,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(9.0, 0.9, 8.0),
                ..Default::default()
            },
        )
        .unwrap();

    let allocs_hierarchy = count_allocations(|| {
        mgr.hierarchy.update(&world, 32.0);
    });
    assert_eq!(
        allocs_hierarchy, 0,
        "HierarchyTransformCache::update must allocate 0 bytes"
    );

    let allocs_mover = count_allocations(|| {
        let res = mgr.step_mover3d(
            ChunkCoord::ZERO,
            Vec3::new(4.0, 0.91, 4.0),
            &mover,
            1.0 / 60.0,
            0,
            &mut contacts,
        );
        std::hint::black_box(res).unwrap();
    });
    assert_eq!(
        allocs_mover, 0,
        "WorldManager::step_mover3d must allocate 0 bytes"
    );

    let allocs_ray = count_allocations(|| {
        let hit = mgr.pick_ray3d(ray_origin, Vec3::NEG_Y, 10.0, u32::MAX);
        assert!(std::hint::black_box(hit).is_some());
    });
    assert_eq!(
        allocs_ray, 0,
        "WorldManager::pick_ray3d must allocate 0 bytes"
    );

    let allocs_nav = count_allocations(|| {
        let ok = mgr.find_path(0, nav_start, nav_goal, &mut waypoints);
        assert!(std::hint::black_box(ok));
    });
    assert_eq!(
        allocs_nav, 0,
        "WorldManager::find_path must allocate 0 bytes"
    );
}

fn material_terrain(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    let res = 17usize;
    out.height_grid_resolution = res as u32;
    let base_mat: u16 = match (ctx.chunk.x, ctx.chunk.z) {
        (0, 0) => 11,
        (1, 0) => 22,
        (0, 1) => 33,
        _ => 44,
    };
    let mut samples = Vec::with_capacity(res * res);
    for _row in 0..res {
        for col in 0..res {
            let mat = if col >= res / 2 {
                base_mat + 100
            } else {
                base_mat
            };
            samples.push(TerrainSample {
                height: 0.0,
                material_id: mat,
            });
        }
    }
    out.height_samples = samples;
}

static WALL_RAW: AtomicU64 = AtomicU64::new(0);
static WINDOW_RAW: AtomicU64 = AtomicU64::new(0);
static SENSOR_RAW: AtomicU64 = AtomicU64::new(0);
static SHOOTER_RAW: AtomicU64 = AtomicU64::new(0);
static TARGET_RAW: AtomicU64 = AtomicU64::new(0);
static QUERY_SYSTEM_TICKS: AtomicUsize = AtomicUsize::new(0);

fn gameplay_spatial_and_nav_queries(ctx: &mut SystemCtx<'_>) {
    let wall_ent = EntityId::from_raw(WALL_RAW.load(Ordering::Relaxed)).unwrap();
    let window_ent = EntityId::from_raw(WINDOW_RAW.load(Ordering::Relaxed)).unwrap();
    let sensor_ent = EntityId::from_raw(SENSOR_RAW.load(Ordering::Relaxed)).unwrap();
    let shooter_ent = EntityId::from_raw(SHOOTER_RAW.load(Ordering::Relaxed)).unwrap();
    let target_ent = EntityId::from_raw(TARGET_RAW.load(Ordering::Relaxed)).unwrap();

    // 1. Raycast layer masks:
    //    - LAYER_WORLD_SOLID passes through LAYER_WINDOW_BLOCK_SHOT window and hits solid wall behind it.
    let hit_wall = ctx
        .raycast3d(
            ChunkCoord::ZERO,
            Vec3::new(2.0, 1.5, 10.0),
            Vec3::X,
            30.0,
            LAYER_WORLD_SOLID,
        )
        .expect("solid ray should hit wall behind window");
    assert_eq!(hit_wall.entity, Some(wall_ent));
    assert_eq!(hit_wall.collider_id, wall_ent.raw());
    assert!((hit_wall.distance - 13.0).abs() < 0.05);

    //    - LAYER_WORLD_SOLID | LAYER_WINDOW_BLOCK_SHOT hits the closer window first.
    let hit_win = ctx
        .raycast3d(
            ChunkCoord::ZERO,
            Vec3::new(2.0, 1.5, 10.0),
            Vec3::X,
            30.0,
            LAYER_WORLD_SOLID | LAYER_WINDOW_BLOCK_SHOT,
        )
        .expect("shot ray should hit window");
    assert_eq!(hit_win.entity, Some(window_ent));
    assert!((hit_win.distance - 7.5).abs() < 0.05);

    //    - LAYER_SENSOR skips terrain HeightField and hits only the sensor sphere.
    let hit_sensor = ctx
        .raycast3d(
            ChunkCoord::ZERO,
            Vec3::new(22.0, 6.0, 22.0),
            Vec3::NEG_Y,
            10.0,
            LAYER_SENSOR,
        )
        .expect("sensor ray should hit sensor sphere without hitting terrain");
    assert_eq!(hit_sensor.entity, Some(sensor_ent));
    // Aiming at empty terrain with LAYER_SENSOR must return None (terrain must NOT match).
    let terrain_miss = ctx.raycast3d(
        ChunkCoord::ZERO,
        Vec3::new(4.0, 5.0, 4.0),
        Vec3::NEG_Y,
        10.0,
        LAYER_SENSOR,
    );
    assert!(terrain_miss.is_none());

    //    - raycast3d_ignoring skips shooter collider when firing from shooter center.
    let hit_target = ctx
        .raycast3d_ignoring(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(6.0, 1.5, 22.0)),
            Vec3::X,
            20.0,
            LAYER_ACTOR,
            Some(shooter_ent),
        )
        .expect("ignoring shooter should hit target actor");
    assert_eq!(hit_target.entity, Some(target_ent));

    // 2. Sphere cast:
    //    - 0-radius ray grazing wall top/edge at z = 12.25 misses wall (wall spans z = 8..12),
    //      while radius = 0.5 sphere cast grazes and hits the wall!
    let ray_miss = ctx.raycast3d(
        ChunkCoord::ZERO,
        Vec3::new(2.0, 1.5, 12.25),
        Vec3::X,
        20.0,
        LAYER_WORLD_SOLID,
    );
    assert!(ray_miss.is_none());
    let sphere_hit = ctx
        .cast_sphere3d(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(2.0, 1.5, 12.25)),
            0.5,
            Vec3::X,
            20.0,
            LAYER_WORLD_SOLID,
            None,
        )
        .expect("finite-radius sphere cast should graze wall edge");
    assert_eq!(sphere_hit.entity, Some(wall_ent));
    assert!(sphere_hit.toi > 0.0 && sphere_hit.toi < 1.0);

    //    - cast_sphere3d with ignore_entity skips shooter and hits target actor.
    let sphere_target = ctx
        .cast_sphere3d(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(6.0, 1.5, 22.0)),
            0.3,
            Vec3::X,
            20.0,
            LAYER_ACTOR,
            Some(shooter_ent),
        )
        .expect("sphere cast ignoring shooter should hit target actor");
    assert_eq!(sphere_target.entity, Some(target_ent));

    // 3. Overlap sphere into stack buffer: ascending collider_id, sensor flag intact.
    let mut overlap_buf = [OverlapHit3d::EMPTY; 16];
    let overlaps = ctx.overlap_sphere3d(
        WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(22.0, 1.5, 22.0)),
        3.0,
        LAYER_SENSOR | LAYER_ACTOR,
        &mut overlap_buf,
    );
    assert!(overlaps.len() >= 2);
    for w in overlaps.windows(2) {
        assert!(w[0].collider_id < w[1].collider_id);
    }
    let sensor_ov = overlaps
        .iter()
        .find(|h| h.entity == Some(sensor_ent))
        .expect("overlap should include sensor trigger");
    assert!(sensor_ov.is_sensor);
    let target_ov = overlaps
        .iter()
        .find(|h| h.entity == Some(target_ent))
        .expect("overlap should include target actor");
    assert!(!target_ov.is_sensor);

    // 4. Ground probe verifying height, normal, and TerrainSample::material_id across chunks.
    let g0 = ctx
        .ground_under3d(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 3.0, 4.0)),
            0.4,
            10.0,
            LAYER_WORLD_SOLID,
        )
        .expect("ground hit in chunk (0,0,0) left half");
    assert!((g0.point.local.y - 0.0).abs() < 1e-4);
    assert!((g0.normal.y - 1.0).abs() < 1e-4);
    assert_eq!(g0.material_id, 11);

    let g1 = ctx
        .ground_under3d(
            WorldPos3d::new(ChunkCoord::new(1, 0, 1), Vec3::new(24.0, 3.0, 10.0)),
            0.4,
            10.0,
            LAYER_WORLD_SOLID,
        )
        .expect("ground hit in chunk (1,0,1) right half");
    assert_eq!(g1.material_id, 144);

    // 5. NavMesh queries into stack buffer across chunk boundaries.
    let nav_start = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 0.0, 4.0));
    let nav_goal = WorldPos3d::new(ChunkCoord::new(1, 0, 1), Vec3::new(24.0, 0.0, 24.0));
    assert!(ctx.nav_is_reachable(0, nav_start, nav_goal));
    assert!(ctx.nav_closest_point(0, nav_goal, 4.0).is_some());
    let mut wp_buf = [WorldPos3d::default(); 32];
    let path = ctx
        .nav_find_path(0, nav_start, nav_goal, &mut wp_buf)
        .expect("cross-chunk nav path must succeed");
    assert!(path.len() >= 2);
    assert_eq!(path.last().unwrap().chunk, ChunkCoord::new(1, 0, 1));
    assert_eq!(ctx.chunk_size(), 32.0);
    let _ = LAYER_ALL;

    QUERY_SYSTEM_TICKS.fetch_add(1, Ordering::Relaxed);
}

static QUERY_SYSTEMS: &[SystemDescriptor] = &[SystemDescriptor::new(
    "gameplay_spatial_and_nav_queries",
    gameplay_spatial_and_nav_queries,
)
.in_phase(SystemPhase::Gameplay)];

static QUERY_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: QUERY_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn system_ctx_spatial_and_nav_queries_zero_steady_state_allocations() {
    let _guard = ALLOC_TEST_LOCK.lock().unwrap();
    QUERY_SYSTEM_TICKS.store(0, Ordering::Relaxed);

    let mut world = World::new(456, 60, mycelium_api::SimRole::Standalone);
    world.apply_logic_module(&QUERY_VTABLE).unwrap();

    let mut mgr = WorldManager::new(32.0, 456);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "mat_terrain",
        priority: 0,
        generate: material_terrain,
    }]);
    for cz in 0..=1 {
        for cx in 0..=1 {
            mgr.queue_chunk(ChunkCoord::new(cx, 0, cz));
        }
    }
    mgr.flush_all_pending_for_tests(&mut world);

    // LAYER_WORLD_SOLID wall at x=16, z=10 (half_extents=(1, 2, 2) -> x=[15..17], z=[8..12])
    let wall = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("solid_wall"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            wall,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 2.0, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            wall,
            Collider3d {
                half_extents: Vec3::new(1.0, 2.0, 2.0),
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();

    // LAYER_WINDOW_BLOCK_SHOT window in front of wall at x=10, z=10 (half_extents=(0.5, 2, 2) -> x=[9.5..10.5])
    let window = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("shot_window"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            window,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(10.0, 2.0, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            window,
            Collider3d {
                half_extents: Vec3::new(0.5, 2.0, 2.0),
                layers: LAYER_WINDOW_BLOCK_SHOT,
                ..Default::default()
            },
        )
        .unwrap();

    // LAYER_SENSOR trigger sphere at (22, 1.5, 22), radius=1.0
    let sensor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("trigger_sensor"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            sensor,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(22.0, 1.5, 22.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            sensor,
            Collider3d {
                shape_kind: 1,
                radius: 1.0,
                is_sensor: true,
                layers: LAYER_SENSOR,
                ..Default::default()
            },
        )
        .unwrap();

    // Shooter actor at (6, 1.5, 22) and Target actor at (20, 1.5, 22) on LAYER_ACTOR
    let shooter = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("shooter"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            shooter,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 1.5, 22.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            shooter,
            Collider3d {
                shape_kind: 1,
                radius: 0.6,
                layers: LAYER_ACTOR,
                ..Default::default()
            },
        )
        .unwrap();

    let target = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("target"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            target,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(20.0, 1.5, 22.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            target,
            Collider3d {
                shape_kind: 1,
                radius: 0.6,
                layers: LAYER_ACTOR,
                ..Default::default()
            },
        )
        .unwrap();

    WALL_RAW.store(wall.raw(), Ordering::Relaxed);
    WINDOW_RAW.store(window.raw(), Ordering::Relaxed);
    SENSOR_RAW.store(sensor.raw(), Ordering::Relaxed);
    SHOOTER_RAW.store(shooter.raw(), Ordering::Relaxed);
    TARGET_RAW.store(target.raw(), Ordering::Relaxed);

    mgr.physics.sync_from_world(&world);

    // Warm up 5 ticks
    for _ in 0..5 {
        world.step_with_backends(&mgr, &mgr);
    }
    assert_eq!(QUERY_SYSTEM_TICKS.load(Ordering::Relaxed), 5);

    // Measure 100 steady-state ticks under CountingAllocator
    let allocs = count_allocations(|| {
        for _ in 0..100 {
            world.step_with_backends(&mgr, &mgr);
        }
    });
    assert_eq!(QUERY_SYSTEM_TICKS.load(Ordering::Relaxed), 105);
    assert_eq!(
        allocs, 0,
        "100 ticks of Gameplay SystemCtx spatial & nav queries must allocate 0 bytes, got {allocs}"
    );
}

#[test]
fn world_manager_update_zero_steady_state_allocations() {
    let _guard = ALLOC_TEST_LOCK.lock().unwrap();

    let mut world = World::new(789, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 789);
    mgr.set_radii(1, 1, 1);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "flat",
        priority: 0,
        generate: flat_terrain,
    }]);

    let anchors = [ChunkCoord::ZERO];
    mgr.update(&mut world, &anchors);
    mgr.flush_all_pending_for_tests(&mut world);
    assert_eq!(mgr.resident_chunks().len(), 9);

    // Populate resident chunks with static & dynamic Collider3d obstacles plus a LOCAL_SLOT_BIT hierarchy.
    let static_wall = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("static_wall"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            static_wall,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 1.5, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            static_wall,
            Collider3d {
                half_extents: Vec3::new(2.0, 1.5, 0.5),
                ..Default::default()
            },
        )
        .unwrap();

    let dyn_door = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("dyn_door"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            dyn_door,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(8.0, 1.5, 12.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            dyn_door,
            Collider3d {
                half_extents: Vec3::new(0.5, 1.5, 1.5),
                ..Default::default()
            },
        )
        .unwrap();

    let local_root =
        world.spawn_local_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("local_vfx_root"));
    world
        .insert_component(
            local_root,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(4.0, 1.0, 4.0),
                ..Default::default()
            },
        )
        .unwrap();
    let local_child = world.spawn_local_immediate(
        Some(local_root),
        EntityFlags::DEFAULT_ACTOR,
        Some("local_vfx_child"),
    );
    world
        .insert_component(local_child, Transform3d::from_xyz(0.5, 1.0, -0.5))
        .unwrap();

    // Warm up scratch maps/vectors so capacities stabilize.
    for _ in 0..3 {
        mgr.update(&mut world, &anchors);
    }

    let allocs = count_allocations(|| {
        for _ in 0..50 {
            mgr.update(&mut world, &anchors);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state WorldManager::update with resident chunks must allocate 0 bytes, got {allocs}"
    );
}
