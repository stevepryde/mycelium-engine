//! `ARCH-4`: Enforce zero steady-state heap allocations using `CountingAllocator` across
//! warmed `HierarchyTransformCache::update`, `WorldManager::step_mover3d`,
//! `WorldManager::pick_ray3d`, and `WorldManager::find_path`.

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, Mover3d, Transform3d, WorldTransform3d};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, NavQueryBackend, ProcGenDescriptor, SpatialQueryBackend,
    TerrainSample, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use mycelium_test_alloc::{CountingAllocator, count_allocations};
use mycelium_world::WorldManager;
use sgl_physics::Contacts;

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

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
