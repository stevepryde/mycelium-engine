//! `WORLD-2`, `PG-3`, `NAV-1`..`NAV-3`: Streaming lifecycle + `ChunkDeltaStore` eviction/re-entry,
//! cross-chunk `find_path` climbing stairs, dynamic blocker cutting rerouting in 1 update, and
//! `connected_islands` detecting an isolated ledge.

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, Mover3d, WorldTransform3d};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, NavQueryBackend, ProcGenDescriptor, ProcMeshData, TerrainSample,
    WorldHost, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use mycelium_world::{ChunkState, WorldManager};

fn add_box_top_and_sides(
    positions: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    min: Vec3,
    max: Vec3,
) {
    let mut add_quad = |a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
        let base = positions.len() as u32;
        positions.push(a.to_array());
        positions.push(b.to_array());
        positions.push(c.to_array());
        positions.push(d.to_array());
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };
    // Top (+Y)
    add_quad(
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(max.x, max.y, min.z),
    );
    // -X wall
    add_quad(
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(min.x, max.y, min.z),
    );
    // +X wall
    add_quad(
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(max.x, max.y, max.z),
    );
    // -Z wall
    add_quad(
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
    );
    // +Z wall
    add_quad(
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    );
}

fn nav_test_stage(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 0
        };
        17 * 17
    ];

    if ctx.chunk == ChunkCoord::new(0, 0, 0) {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        // Wall across x = 16..17 from z = 0..20 and z = 24..32 (leaving a 4 m doorway at z = 20..24!),
        // plus stairs leading to chunk (1, 0, 0) at x = 28..32, z = 14..18 (rising 0.25m per 1m step -> y=1.0).
        add_box_top_and_sides(
            &mut positions,
            &mut indices,
            Vec3::new(16.0, 0.0, 0.0),
            Vec3::new(17.0, 3.0, 20.0),
        );
        add_box_top_and_sides(
            &mut positions,
            &mut indices,
            Vec3::new(16.0, 0.0, 24.0),
            Vec3::new(17.0, 3.0, 32.0),
        );
        // Stairs leading up to x = 32 at y = 1.0
        for step in 0..4 {
            let x0 = 28.0 + step as f32;
            let x1 = x0 + 1.0;
            let y1 = 0.25 * (step as f32 + 1.0);
            add_box_top_and_sides(
                &mut positions,
                &mut indices,
                Vec3::new(x0, 0.0, 13.0),
                Vec3::new(x1, y1, 19.0),
            );
        }
        // Isolated high ledge at (4..8, 4.0, 4..8) with no stairs!
        add_box_top_and_sides(
            &mut positions,
            &mut indices,
            Vec3::new(4.0, 3.5, 4.0),
            Vec3::new(8.0, 4.0, 8.0),
        );
        out.meshes.push(ProcMeshData {
            tag: "arch",
            normals: vec![[0.0, 1.0, 0.0]; positions.len()],
            uvs: vec![[0.0, 0.0]; positions.len()],
            colors: vec![[180, 180, 180, 255]; positions.len()],
            positions,
            indices,
            walkable_collider: true,
            ..Default::default()
        });
    } else if ctx.chunk == ChunkCoord::new(1, 0, 0) {
        // Raised platform at x = 0..8, z = 13..19, y = 1.0 continuing from chunk (0,0,0) stairs!
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        add_box_top_and_sides(
            &mut positions,
            &mut indices,
            Vec3::new(0.0, 0.0, 13.0),
            Vec3::new(8.0, 1.0, 19.0),
        );
        out.meshes.push(ProcMeshData {
            tag: "upper_deck",
            normals: vec![[0.0, 1.0, 0.0]; positions.len()],
            uvs: vec![[0.0, 0.0]; positions.len()],
            colors: vec![[180, 180, 180, 255]; positions.len()],
            positions,
            indices,
            walkable_collider: true,
            ..Default::default()
        });
    }
}

#[test]
fn streaming_eviction_and_delta_store_persistence() {
    let mut world = World::new(9, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 9);
    mgr.set_radii(1, 1, 1); // keep radius = 1 + 1 = 2
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "flat",
        priority: 0,
        generate: nav_test_stage,
    }]);

    // Anchor at (0, 0, 0) -> streams (-1..=1, 0, -1..=1) = 9 chunks.
    mgr.update(&mut world, &[ChunkCoord::ZERO]);
    mgr.flush_all_pending_for_tests(&mut world);
    assert_eq!(
        mgr.chunk_state(ChunkCoord::new(0, 0, 0)),
        ChunkState::Resident
    );
    assert_eq!(
        mgr.chunk_state(ChunkCoord::new(-1, 0, 0)),
        ChunkState::Resident
    );

    // Spawn a PERSISTENT Layer-2 entity in chunk (-1, 0, 0) with mutated Mover3d.
    let chest = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR.with(EntityFlags::PERSISTENT, true),
            Some("persistent_crate"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            chest,
            WorldTransform3d {
                chunk: ChunkCoord::new(-1, 0, 0),
                local_position: Vec3::new(12.0, 0.0, 15.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            chest,
            Mover3d {
                step_height: 0.77,
                ..Default::default()
            },
        )
        .unwrap();

    // Move anchor far away to (10, 0, 0) -> (-1, 0, 0) exceeds render_radius + hysteresis (2) -> evicts!
    mgr.update(&mut world, &[ChunkCoord::new(10, 0, 0)]);
    mgr.flush_all_pending_for_tests(&mut world);
    assert_eq!(
        mgr.chunk_state(ChunkCoord::new(-1, 0, 0)),
        ChunkState::Unloaded
    );
    assert!(!world.entities().is_alive(chest));
    assert!(mgr.delta_store.has_chunk(ChunkCoord::new(-1, 0, 0)));

    // Move anchor back to (0, 0, 0) -> chunk (-1, 0, 0) re-enters and restores persistent entity!
    mgr.update(&mut world, &[ChunkCoord::ZERO]);
    mgr.flush_all_pending_for_tests(&mut world);
    assert_eq!(
        mgr.chunk_state(ChunkCoord::new(-1, 0, 0)),
        ChunkState::Resident
    );
    assert!(!mgr.delta_store.has_chunk(ChunkCoord::new(-1, 0, 0)));

    // Find restored entity by name/component.
    let mut restored_step_height = None;
    let m_cid = world.components().id_by_slug("mover3d").unwrap();
    world.for_each_read_pages(&[m_cid], &[], &mut |ids, _| {
        for &id in ids {
            if let Some(m) = world.get_component::<Mover3d>(id) {
                restored_step_height = Some(m.step_height);
            }
        }
    });
    assert_eq!(restored_step_height, Some(0.77));
}

#[test]
fn cross_chunk_stairs_dynamic_blocker_and_islands() {
    let mut world = World::new(11, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 11);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "nav_stage",
        priority: 0,
        generate: nav_test_stage,
    }]);
    mgr.queue_chunk(ChunkCoord::new(0, 0, 0));
    mgr.queue_chunk(ChunkCoord::new(1, 0, 0));
    mgr.flush_all_pending_for_tests(&mut world);

    // 1. Check connected_islands detects main floor + isolated ledge at y=4.0 (`NAV-3`).
    let summary = mgr.connected_islands(0, ChunkCoord::new(0, 0, 0), ChunkCoord::new(1, 0, 0));
    assert!(
        summary.island_count >= 2,
        "expected isolated ledge island, got {summary:?}"
    );
    assert!(summary.disconnected_polygons > 0);

    // 2. Path from (10, 0, 16) in chunk (0,0,0), through doorway at z=20..24, up stairs to (4, 1.0, 16) in chunk (1,0,0)!
    let start = WorldPos3d::new(ChunkCoord::new(0, 0, 0), Vec3::new(10.0, 0.0, 16.0));
    let goal = WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(4.0, 1.0, 16.0));
    let mut waypoints = Vec::new();
    assert!(
        mgr.find_path(0, start, goal, &mut waypoints),
        "should find path through doorway and up cross-chunk stairs"
    );
    assert!(waypoints.len() >= 2);
    // Waypoints should route around the wall via the doorway (z > 19.0) or climb up to y ~ 1.0.
    assert!(
        waypoints.last().unwrap().delta_to(goal, 32.0).length() < 1.0,
        "final waypoint should reach goal"
    );

    // 3. Dynamic blocker cutting (`NAV-2`): close the doorway at x = 16.5, z = 22.0 (`active = true`).
    let door = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("door"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            door,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.5, 1.5, 22.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            door,
            Collider3d {
                half_extents: Vec3::new(0.6, 1.5, 2.5),
                active: true,
                is_sensor: false,
                ..Default::default()
            },
        )
        .unwrap();

    // Update with empty anchors (only syncs dynamic physics & nav blockers!).
    mgr.update(&mut world, &[]);
    assert!(
        !mgr.is_reachable(0, start, goal),
        "closing doorway should make goal unreachable within 1 update"
    );

    // Open the door (`active = false`) -> reachable again within 1 update!
    let mut dcol = world.get_component::<Collider3d>(door).unwrap();
    dcol.active = false;
    world.insert_component(door, dcol).unwrap();
    mgr.update(&mut world, &[]);
    assert!(
        mgr.is_reachable(0, start, goal),
        "opening door should restore reachability within 1 update"
    );

    // Also test rerouting within 1 update when a partial barricade blocks the direct doorway half (`z = 20..22`):
    // `find_path` reroutes through the open half (`z = 22..24`)!
    dcol.active = true;
    dcol.half_extents = Vec3::new(0.6, 1.5, 1.0);
    world.insert_component(door, dcol).unwrap();
    world
        .insert_component(
            door,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.5, 1.5, 20.8),
                ..Default::default()
            },
        )
        .unwrap();
    mgr.update(&mut world, &[]);
    let mut rerouted = Vec::new();
    assert!(
        mgr.find_path(0, start, goal, &mut rerouted),
        "should reroute around half-door barricade within 1 update"
    );
    assert!(
        rerouted
            .iter()
            .any(|p| p.chunk == ChunkCoord::ZERO && p.local.z > 21.8),
        "rerouted path should pass through open doorway half z > 21.8: {rerouted:?}"
    );
}
