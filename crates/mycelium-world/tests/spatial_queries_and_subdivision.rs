//! `PHYS-3`: Multi-chunk `> MAX_REGION_CHUNKS` & dense-triangle `Unanswered` recursive subdivision
//! tests for `pick_ray3d`, `cast_sphere3d`, and `ground_under3d`, plus `overlap_sphere3d_slice`
//! deterministic truncation and `TriangleSet` layer-mask filtering.

use std::sync::Arc;

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, WorldTransform3d};
use mycelium_api::{
    LAYER_SENSOR, LAYER_WORLD_SOLID, OverlapHit3d, SpatialQueryBackend, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use mycelium_world::{ChunkPhysicsData, STATIC_MESH_COLLIDER_ID, WorldManager};
use sgl_physics::TriangleSet;

/// Build a dense flat grid of `nx * nz * 2` triangles (> `MAX_QUERY_TRIANGLES = 4096`) spanning
/// `[0..32]` in X and Z at height `y = 2.0` so an unsubdivided full-chunk query triggers `Unanswered`.
fn build_dense_mesh(y: f32) -> Arc<TriangleSet> {
    let cells = 50usize; // 50 * 50 * 2 = 5,000 triangles > 4,096
    let step = 32.0 / (cells as f32);
    let mut positions = Vec::with_capacity((cells + 1) * (cells + 1));
    let mut indices = Vec::with_capacity(cells * cells * 6);
    for z in 0..=cells {
        for x in 0..=cells {
            positions.push(Vec3::new(x as f32 * step, y, z as f32 * step));
        }
    }
    let stride = (cells + 1) as u32;
    for z in 0..cells as u32 {
        for x in 0..cells as u32 {
            let i0 = z * stride + x;
            let i1 = i0 + 1;
            let i2 = i0 + stride;
            let i3 = i2 + 1;
            indices.extend_from_slice(&[i0, i2, i1, i1, i2, i3]);
        }
    }
    Arc::new(
        TriangleSet::new(&positions, &indices, &[STATIC_MESH_COLLIDER_ID])
            .expect("dense mesh must stay below MAX_TRIANGLES"),
    )
}

#[test]
fn long_300m_ray_and_sphere_cast_subdivide_across_10_chunks_and_dense_triangles() {
    let mut world = World::new(9001, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 9001);

    // Insert a dense (>4,096 tri) static mesh floor at y=2.0 in chunk (1, 0, 1) along the diagonal.
    let mut dense_chunk = ChunkPhysicsData::new(ChunkCoord::new(1, 0, 1), 32.0);
    dense_chunk.static_mesh = Some(build_dense_mesh(2.0));
    dense_chunk.static_mesh_lineage = LineageId(77);
    mgr.physics.insert_chunk(dense_chunk);

    // Place a solid target wall at chunk (7, 0, 7) -> diagonal distance from (0, 0, 0) ~ 316 m.
    // Specifically, place it so the ray along (1, 0, 1).normalize() from (2, 5, 2) hits at ~295 m.
    let target = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("far_wall"),
            LineageId(88),
        )
        .unwrap();
    // Distance along diagonal (1,0,1)/sqrt(2) = 280 m => x = 2 + 280/sqrt(2) = 199.99 -> chunk 6, local 7.99
    let diag = Vec3::new(1.0, 0.0, 1.0).normalize();
    let origin = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(2.0, 5.0, 2.0));
    let wall_center = origin.add_offset(diag * 290.0, 32.0);
    world
        .insert_component(
            target,
            WorldTransform3d {
                chunk: wall_center.chunk,
                local_position: wall_center.local,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            target,
            Collider3d {
                half_extents: Vec3::new(4.0, 4.0, 4.0),
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();
    mgr.physics.sync_from_world(&world);

    // 1. 300 m diagonal ray spans ~7x7x1 = 49..81 chunks (> MAX_REGION_CHUNKS when padded)
    //    AND crosses the 5,000-triangle chunk (1, 0, 1). Subdivision must find exact nearest hit.
    let ray_hit = mgr
        .pick_ray3d(origin, diag, 300.0, LAYER_WORLD_SOLID)
        .expect("300 m diagonal ray must subdivide and hit far wall");
    assert_eq!(ray_hit.entity, Some(target));
    assert_eq!(ray_hit.collider_id, target.raw());
    assert_eq!(ray_hit.lineage, LineageId(88));
    // Box half_extents=4.0 -> ray hits corner/face around 290 - 4*sqrt(2) = 284.34 m
    let expected_ray_dist = 290.0 - 4.0 * 2.0_f32.sqrt();
    assert!(
        (ray_hit.distance - expected_ray_dist).abs() < 0.05,
        "expected ray dist ~{expected_ray_dist}, got {}",
        ray_hit.distance
    );
    let recomputed = origin.add_offset(diag * ray_hit.distance, 32.0);
    assert!(
        ray_hit.point.delta_to(recomputed, 32.0).length() < 0.05,
        "RayHit3d::point must be normalized WorldPos3d matching hit location"
    );

    // 2. 300 m finite-radius sphere cast across the same 10-chunk diagonal & dense mesh.
    let sphere_hit = mgr
        .cast_sphere3d(origin, 0.5, diag, 300.0, LAYER_WORLD_SOLID, 0)
        .expect("300 m sphere cast must subdivide and hit far wall");
    assert_eq!(sphere_hit.entity, Some(target));
    assert_eq!(sphere_hit.collider_id, target.raw());
    assert!(sphere_hit.distance < ray_hit.distance);
    assert!(
        (sphere_hit.toi - (sphere_hit.distance / 300.0)).abs() < 1e-5,
        "top-level toi must match distance / max_dist"
    );
    assert!(
        sphere_hit.normal.length() > 0.99 && sphere_hit.normal.dot(diag) < -0.5,
        "normal must oppose sweep direction: {:?}",
        sphere_hit.normal
    );

    // 3. Static TriangleSet layer-mask filtering: LAYER_SENSOR must NOT hit the dense solid mesh!
    let dense_origin = WorldPos3d::new(ChunkCoord::new(1, 0, 1), Vec3::new(16.0, 5.0, 16.0));
    let miss_sensor = mgr.pick_ray3d(dense_origin, Vec3::NEG_Y, 10.0, LAYER_SENSOR);
    assert!(
        miss_sensor.is_none(),
        "LAYER_SENSOR ray must skip LAYER_WORLD_SOLID TriangleSet"
    );
    let hit_dense = mgr
        .pick_ray3d(dense_origin, Vec3::NEG_Y, 10.0, LAYER_WORLD_SOLID)
        .expect("LAYER_WORLD_SOLID ray must hit dense TriangleSet");
    assert_eq!(hit_dense.collider_id, STATIC_MESH_COLLIDER_ID);
    assert_eq!(hit_dense.lineage, LineageId(77));
    assert!((hit_dense.distance - 3.0).abs() < 1e-3);

    // 4. Vertical ground_under3d across >64 chunk vertical drop (2,200 m -> ~69 chunks) subdivides cleanly!
    let high_origin = WorldPos3d::new(ChunkCoord::new(1, 68, 1), Vec3::new(16.0, 10.0, 16.0));
    let ground = mgr
        .ground_under3d(high_origin, 0.4, 2_250.0, LAYER_WORLD_SOLID)
        .expect("tall vertical ground_under3d must subdivide and hit dense mesh");
    assert_eq!(ground.collider_id, STATIC_MESH_COLLIDER_ID);
    assert!((ground.point.local.y - 2.0).abs() < 1e-3);
    assert_eq!(ground.point.chunk, ChunkCoord::new(1, 0, 1));
    assert!((ground.normal.y - 1.0).abs() < 1e-3);
}

#[test]
fn overlap_sphere_slice_sorts_deduplicates_and_truncates_order_independently() {
    let mut world = World::new(9002, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 9002);

    let mut spawned = Vec::new();
    for i in 0..8 {
        let e = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                None,
                LineageId(100 + i as u32),
            )
            .unwrap();
        world
            .insert_component(
                e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(16.0 + (i as f32) * 0.2, 2.0, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                e,
                Collider3d {
                    shape_kind: 1,
                    radius: 0.5,
                    is_sensor: i % 2 == 1,
                    layers: LAYER_WORLD_SOLID,
                    ..Default::default()
                },
            )
            .unwrap();
        spawned.push(e);
    }
    mgr.physics.sync_from_world(&world);

    let center = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(16.5, 2.0, 16.0));
    let mut full = [OverlapHit3d::EMPTY; 16];
    let n_full = mgr.overlap_sphere3d_slice(center, 5.0, LAYER_WORLD_SOLID, &mut full);
    assert_eq!(n_full, 8);
    for w in full[..n_full].windows(2) {
        assert!(w[0].collider_id < w[1].collider_id);
    }

    // Truncated slice of length 3 must keep the exact lowest 3 collider_ids regardless of bucket order.
    let mut trunc = [OverlapHit3d::EMPTY; 3];
    let n_trunc = mgr.overlap_sphere3d_slice(center, 5.0, LAYER_WORLD_SOLID, &mut trunc);
    assert_eq!(n_trunc, 3);
    assert_eq!(&trunc[..3], &full[..3]);
}
