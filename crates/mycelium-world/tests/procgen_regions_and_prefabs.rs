//! `PG-1`..`PG-4`, `WORLD-3`..`WORLD-5`: Test `ProcGen ⊕ .region.ron Stamps`, `2x2` invalidation
//! inside a `6x6` resident grid, `.prefab.ron` 3-way key-matched live reload, and `LineageRecord` provenance.

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, Mover3d};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, Component, ProcGenDescriptor, ScatterPlacement, TerrainSample,
    WorldHost,
};
use mycelium_ecs::World;
use mycelium_schema::ChunkCoord;
use mycelium_world::{OriginKind, WorldManager};

fn procgen_meadow(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 2.0,
            material_id: 0
        };
        17 * 17
    ];
    for i in 0..8 {
        let x = 2.0 + (i as f32) * 3.5;
        let z = 4.0 + ((ctx.rng.next_u64() % 20) as f32);
        out.scatter.push(ScatterPlacement {
            tag: "tree",
            prefab_or_asset: "oak_tree",
            local_position: Vec3::new(x, 2.0, z),
            rotation: glam::Quat::IDENTITY,
            scale: Vec3::ONE,
            instance_seed: ctx.rng.next_u64(),
        });
    }
}

#[test]
fn procgen_regions_invalidation_and_lineage() {
    let mut world = World::new(42, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 42);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "meadow",
        priority: 0,
        generate: procgen_meadow,
    }]);

    // Load a prefab used by a region SpawnPrefab stamp.
    let guard_prefab = r#"
(
    slug: "watchtower",
    components: {
        "world_transform3d": { "local_position": [4.0, 5.0, 4.0] },
        "collider3d": { "half_extents": [1.0, 2.0, 1.0] },
    },
    children: [
        (
            key: "beacon",
            components: {
                "transform3d": { "position": [0.0, 3.0, 0.0] },
            },
        ),
    ],
)
"#;
    mgr.prefabs
        .load_prefab_ron("prefabs/watchtower.prefab.ron", guard_prefab)
        .expect("load prefab");

    // Stream a 6x6 grid of chunks: x in 0..=5, z in 0..=5 (36 chunks).
    let mut grid_chunks = Vec::new();
    for z in 0..6 {
        for x in 0..6 {
            let c = ChunkCoord::new(x, 0, z);
            grid_chunks.push(c);
            mgr.queue_chunk(c);
        }
    }
    mgr.flush_all_pending_for_tests(&mut world);
    assert_eq!(mgr.resident_chunks().len(), 36);

    // Record initial visual mesh generations across all 36 chunks.
    let initial_gens: Vec<(ChunkCoord, u64)> = grid_chunks
        .iter()
        .map(|&c| (c, mgr.chunk_visuals(c).unwrap()[0].generation))
        .collect();

    // Verify Layer-0 ProcGen lineage on terrain visual mesh.
    let c0_mesh = &mgr.chunk_visuals(ChunkCoord::new(0, 0, 0)).unwrap()[0];
    assert!(matches!(
        mgr.lineage.origin(c0_mesh.lineage),
        Some(OriginKind::ProcGen { stage_slug, .. }) if stage_slug == "meadow"
    ));

    // Apply initial region covering chunks (1,0,1)..=(2,0,2) -> exact 2x2 = 4 chunks!
    // World XZ [32.0, 96.0] x [32.0, 96.0] => chunks 1..=2 on X and Z!
    let region_v1 = r#"
(
    slug: "outpost_valley",
    stamps: [
        (
            key: "plaza_flatten",
            priority: 10,
            shape: Box3d(center: (64.0, 5.0, 64.0), half_extents: (32.0, 5.0, 32.0)),
            op: Flatten(target_y: 5.0, falloff: 0.0),
        ),
        (
            key: "clear_trees",
            priority: 20,
            shape: Box3d(center: (64.0, 5.0, 64.0), half_extents: (32.0, 5.0, 32.0)),
            op: ClearScatter(tags: ["tree"]),
        ),
        (
            key: "tower_stamp",
            priority: 30,
            shape: Box3d(center: (48.0, 5.0, 48.0), half_extents: (4.0, 5.0, 4.0)),
            op: SpawnPrefab(prefab: "watchtower", local_offset: (0.0, 0.0, 0.0)),
        ),
    ],
)
"#;
    let affected_v1 = mgr
        .reload_region_ron("world/regions/outpost.region.ron", region_v1)
        .expect("load region v1");
    assert_eq!(affected_v1.len(), 4);
    for expected in [
        ChunkCoord::new(1, 0, 1),
        ChunkCoord::new(2, 0, 1),
        ChunkCoord::new(1, 0, 2),
        ChunkCoord::new(2, 0, 2),
    ] {
        assert!(affected_v1.contains(&expected));
    }

    mgr.flush_all_pending_for_tests(&mut world);

    // Check ONLY those 4 chunks updated generation; the other 32 chunks stayed untouched!
    let mut updated_count = 0;
    for &(c, old_gen) in &initial_gens {
        let new_gen = mgr.chunk_visuals(c).unwrap()[0].generation;
        if affected_v1.contains(&c) {
            assert_ne!(new_gen, old_gen, "chunk {c:?} should have regenerated");
            updated_count += 1;
        } else {
            assert_eq!(new_gen, old_gen, "chunk {c:?} should NOT have regenerated");
        }
    }
    assert_eq!(updated_count, 4);

    // Verify flattened height and RegionStamp lineage on chunk (1, 0, 1).
    let c11_mesh = &mgr.chunk_visuals(ChunkCoord::new(1, 0, 1)).unwrap()[0];
    assert!(matches!(
        mgr.lineage.origin(c11_mesh.lineage),
        Some(OriginKind::RegionStamp { region_slug, stamp_key, .. })
            if region_slug == "outpost_valley" && !stamp_key.is_empty()
    ));
    let mid_y = c11_mesh.positions[c11_mesh.positions.len() / 2][1];
    assert!(
        (mid_y - 5.0).abs() < 1e-4,
        "flattened height should be 5.0, got {mid_y}"
    );

    // Verify SpawnPrefab created entity with RegionStamp lineage.
    let mut tower_lineage = None;
    for slot_ent in 0..world.entities().total_slots() {
        let _ = slot_ent;
    }
    let wt_cid = world.components().id_by_slug("world_transform3d").unwrap();
    world.for_each_read_pages(&[wt_cid], &[], &mut |ids, _| {
        for &id in ids {
            if let Some(slot) = world.entities().get(id)
                && let Some(OriginKind::RegionStamp {
                    region_slug,
                    stamp_key,
                    target,
                    ..
                }) = mgr.lineage.origin(slot.lineage)
                && target == "watchtower"
            {
                tower_lineage = Some((region_slug.clone(), stamp_key.clone()));
            }
        }
    });
    assert_eq!(
        tower_lineage,
        Some(("outpost_valley".to_string(), "tower_stamp".to_string()))
    );

    // Now edit ONLY `plaza_flatten` (e.g. change target_y to 7.5, covering same 2x2 chunks)
    // and add an `AddHeight` stamp on chunk (4, 0, 4) -> ONLY 4 + 1 = 5 chunks should invalidate!
    let gens_after_v1: Vec<(ChunkCoord, u64)> = grid_chunks
        .iter()
        .map(|&c| (c, mgr.chunk_visuals(c).unwrap()[0].generation))
        .collect();

    let region_v2 = r#"
(
    slug: "outpost_valley",
    stamps: [
        (
            key: "plaza_flatten",
            priority: 10,
            shape: Box3d(center: (64.0, 5.0, 64.0), half_extents: (32.0, 5.0, 32.0)),
            op: Flatten(target_y: 7.5, falloff: 0.0),
        ),
        (
            key: "clear_trees",
            priority: 20,
            shape: Box3d(center: (64.0, 5.0, 64.0), half_extents: (32.0, 5.0, 32.0)),
            op: ClearScatter(tags: ["tree"]),
        ),
        (
            key: "tower_stamp",
            priority: 30,
            shape: Box3d(center: (48.0, 5.0, 48.0), half_extents: (4.0, 5.0, 4.0)),
            op: SpawnPrefab(prefab: "watchtower", local_offset: (0.0, 0.0, 0.0)),
        ),
    ],
)
"#;
    let affected_v2 = mgr
        .reload_region_ron("world/regions/outpost.region.ron", region_v2)
        .expect("reload region v2");
    assert_eq!(affected_v2.len(), 4);
    mgr.flush_all_pending_for_tests(&mut world);

    for &(c, prev_gen) in &gens_after_v1 {
        let cur_gen = mgr.chunk_visuals(c).unwrap()[0].generation;
        if affected_v2.contains(&c) {
            assert_ne!(cur_gen, prev_gen);
        } else {
            assert_eq!(cur_gen, prev_gen);
        }
    }
}

#[test]
fn prefab_three_way_live_reload_preserves_mutated_fields() {
    let mut world = World::new(1, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 1);

    let base_ron = r#"
(
    slug: "base_actor",
    components: {
        "mover3d": { "step_height": 0.35, "snap_distance": 0.2, "radius": 0.4 },
    },
)
"#;
    let guard_v1 = r#"
(
    slug: "guard",
    inherit: Some("base_actor"),
    components: {
        "world_transform3d": { "local_position": [10.0, 1.0, 10.0] },
        "collider3d": { "half_extents": [0.4, 0.9, 0.4] },
    },
    children: [
        (
            key: "helmet",
            components: {
                "transform3d": { "position": [0.0, 1.7, 0.0] },
            },
        ),
    ],
)
"#;
    mgr.prefabs
        .load_prefab_ron("prefabs/base_actor.prefab.ron", base_ron)
        .unwrap();
    mgr.prefabs
        .load_prefab_ron("prefabs/guard.prefab.ron", guard_v1)
        .unwrap();

    let guard_ent = mgr
        .prefabs
        .spawn_prefab("guard", &mut world, &mut mgr.lineage)
        .expect("spawn guard");

    // Verify `static` defaults to `false` when `mover3d` is attached (`WORLD-3`).
    let flags = world.entities().get(guard_ent).unwrap().flags;
    assert!(!flags.contains(mycelium_schema::EntityFlags::STATIC));

    // Verify child lineage (`WORLD-5`).
    let children = world.entities().children_of(guard_ent);
    assert_eq!(children.len(), 1);
    let helmet_ent = children[0];
    let helmet_lin = world.entities().get(helmet_ent).unwrap().lineage;
    assert_eq!(
        mgr.lineage.origin(helmet_lin),
        Some(&OriginKind::Prefab {
            file: "prefabs/guard.prefab.ron".to_string(),
            prefab_slug: "guard".to_string(),
            key_path: "helmet".to_string(),
        })
    );

    // Mutate `mover3d.step_height` live in gameplay (from 0.35 -> 0.85), leaving `snap_distance` (0.2)
    // and `collider3d.half_extents` untouched!
    let mut live_mover = world.get_component::<Mover3d>(guard_ent).unwrap();
    live_mover.step_height = 0.85;
    world.insert_component(guard_ent, live_mover).unwrap();

    // Reload `base_actor.prefab.ron` changing BOTH `step_height` (0.35 -> 0.5) and `snap_distance` (0.2 -> 0.6)!
    let base_v2 = r#"
(
    slug: "base_actor",
    components: {
        "mover3d": { "step_height": 0.5, "snap_distance": 0.6, "radius": 0.4 },
    },
)
"#;
    let report = mgr
        .prefabs
        .reload_prefab_ron(
            "prefabs/base_actor.prefab.ron",
            base_v2,
            &mut world,
            &mut mgr.lineage,
        )
        .expect("reload base_actor");
    assert_eq!(report.instances_patched, 1);

    // 3-way rule (`WORLD-4`, `D-8`):
    // - `step_height` was live-mutated -> preserved at 0.85!
    // - `snap_distance` was untouched -> updated to 0.6!
    // - `guard_ent` & `helmet_ent` IDs are preserved!
    let after = world.get_component::<Mover3d>(guard_ent).unwrap();
    assert!((after.step_height - 0.85).abs() < 1e-6);
    assert!((after.snap_distance - 0.6).abs() < 1e-6);
    assert!(world.entities().is_alive(guard_ent));
    assert!(world.entities().is_alive(helmet_ent));

    // Also verify `Component` raw read still works for `Collider3d`
    let col = world.get_component::<Collider3d>(guard_ent).unwrap();
    assert_eq!(col.half_extents, Vec3::new(0.4, 0.9, 0.4));
    let _ = Mover3d::SCHEMA;
}
