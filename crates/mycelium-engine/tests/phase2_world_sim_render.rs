//! End-to-end Phase 2 integration test uniting `mycelium-world`, `mycelium-sim`,
//! `mycelium-render`, and `mycelium-engine` (`WORLD-1`..`WORLD-5`, `PG-1`..`PG-4`,
//! `PHYS-1`..`PHYS-5`, `NAV-1`..`NAV-3`, `REN-1`..`REN-10`).
#![cfg(all(feature = "dev", feature = "render-3d"))]

use mycelium_api::TerrainSample;
use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::{ToolContent, ToolOutcome};
use mycelium_render::RenderBridge;
use serde_json::{Value as Json, json};

fn flat_plains_stage(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    if ctx.chunk.y != 0 {
        return;
    }
    let res = 9u32;
    out.height_grid_resolution = res;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 1,
        };
        (res * res) as usize
    ];
}

fn gravity_system(ctx: &mut SystemCtx<'_>) {
    let dt = ctx.dt();
    ctx.for_each_mut::<Mover3d>(|_id, mover| {
        if !mover.grounded {
            mover.velocity.y -= 9.81 * dt;
        }
    });
}

export_game!(
    components: [],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("gravity_system", gravity_system)],
    procgen: [ProcGenDescriptor {
        slug: "flat_plains",
        priority: 0,
        generate: flat_plains_stage,
    }],
    probes: [],
);

fn parse_tool_json(outcome: ToolOutcome) -> Json {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(ToolContent::Text { text }) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected text, got {other:?}"),
        },
        other => panic!("expected Ok, got {other:?}"),
    }
}

#[test]
fn end_to_end_procgen_region_navmesh_mover_and_sgl3d_render() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("world/prefabs")).unwrap();
    std::fs::create_dir_all(tmp.path().join("world/regions")).unwrap();

    std::fs::write(
        tmp.path().join("world/prefabs/crate_prop.prefab.ron"),
        r#"(
    slug: "crate_prop",
    components: {
        "world_transform3d": (
            chunk: (0, 0, 0),
            local_position: (8.0, 2.0, 8.0),
            scale: (1.0, 1.0, 1.0),
        ),
        "mesh3d": (
            primitive_kind: 0,
            base_color: (0.9, 0.5, 0.2, 1.0),
            visible: true,
        ),
    },
)"#,
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("world/regions/plaza.region.ron"),
        r#"(
    slug: "plaza",
    stamps: [
        (
            key: "raised_pad",
            priority: 10,
            shape: Box3d(center: (16.0, 0.0, 16.0), half_extents: (6.0, 4.0, 6.0)),
            op: Flatten(target_y: 0.25, falloff: 1.0),
        ),
    ],
)"#,
    )
    .unwrap();

    let manifest = RuntimeManifest {
        title: "Phase2Integration".into(),
        chunk_size: 32,
        tick_hz: 60,
        sim_radius: 1,
        render_radius: 1,
        world_seed: 2026,
        ..RuntimeManifest::default()
    };
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        manifest,
    )
    .expect("init runtime");

    // Pump initial chunk streaming & flush worker jobs deterministically
    rt.world_manager.update(&mut rt.world, &[ChunkCoord::ZERO]);
    rt.world_manager.flush_all_pending_for_tests(&mut rt.world);
    assert!(
        rt.world_manager
            .resident_chunks()
            .contains(&ChunkCoord::ZERO),
        "chunk (0,0,0) must be Resident"
    );

    // Spawn a prefab via MCP patch_world and verify Lineage provenance via inspect_entity
    let spawned = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({ "op": "spawn", "prefab": "crate_prop" }),
    ));
    let crate_id = spawned["spawned"].as_u64().unwrap();
    let inspected =
        parse_tool_json(rt.handle_tool("inspect_entity", &json!({ "entity": crate_id })));
    assert_eq!(inspected["lineage_info"]["origin"], "prefab");
    assert_eq!(inspected["lineage_info"]["prefab_slug"], "crate_prop");

    // Verify spatial_query `ground_under` hits the raised plaza stamp at (16, 5, 16) (y ~= 0.25)!
    let ground = parse_tool_json(rt.handle_tool(
        "spatial_query",
        &json!({
            "kind": "ground_under",
            "params": {
                "chunk": [0, 0, 0],
                "local": [16.0, 5.0, 16.0],
                "radius": 0.3,
                "max_drop": 20.0
            }
        }),
    ));
    let hit_y = ground["ground"]["local"][1].as_f64().unwrap();
    assert!(
        (hit_y - 0.25).abs() < 0.08,
        "expected ground_under to hit raised 0.25m plaza stamp, got y={hit_y}"
    );

    // Verify spatial_query `nav_path` routes across chunk boundary (0,0,0) -> (1,0,0)
    let nav = parse_tool_json(rt.handle_tool(
        "spatial_query",
        &json!({
            "kind": "nav_path",
            "params": {
                "start_chunk": [0, 0, 0],
                "start_local": [4.0, 0.5, 4.0],
                "goal_chunk": [1, 0, 0],
                "goal_local": [6.0, 0.5, 6.0]
            }
        }),
    ));
    assert_eq!(nav["complete"], true);
    assert!(nav["waypoints"].as_array().unwrap().len() >= 2);

    // Spawn a NavAgent3d + Mover3d actor and step 180 ticks across the chunk boundary!
    let bot = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("explorer"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            bot,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(28.0, 1.5, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world.insert_component(bot, Mover3d::default()).unwrap();
    rt.world
        .insert_component(
            bot,
            NavAgent3d {
                goal_chunk: ChunkCoord::new(1, 0, 0),
                goal_local: Vec3::new(6.0, 0.2, 16.0),
                max_speed: 8.0,
                arrival_radius: 1.0,
                has_goal: true,
                ..Default::default()
            },
        )
        .unwrap();

    // Add sun + camera for offscreen SGL3D rendering
    let sun = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_rotation_x(-0.8),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    let cam = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(8.0, 6.0, 22.0),
                rotation: Quat::from_rotation_x(-0.35),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world.insert_component(cam, Camera3d::default()).unwrap();

    for _ in 0..180 {
        let _ = rt.step_once();
    }

    let final_nav = rt.world.get_component::<NavAgent3d>(bot).unwrap();
    let final_wt = rt.world.get_component::<WorldTransform3d>(bot).unwrap();
    assert!(
        final_nav.reached_goal,
        "NavAgent3d should reach cross-chunk goal (chunk={:?}, pos={:?})",
        final_wt.chunk, final_wt.local_position
    );
    assert_eq!(final_wt.chunk, ChunkCoord::new(1, 0, 0));

    // Render offscreen via RenderBridge if a GPU adapter is present
    if let Ok(mut bridge) = RenderBridge::new_headless(160, 120, 32.0) {
        rt.sync_chunks_to_render_bridge(&mut bridge).unwrap();
        let pixels = bridge
            .render_offscreen_rgba8(&rt.world, 160, 120, 1.0)
            .expect("render offscreen frame");
        assert_eq!(pixels.len(), 160 * 120 * 4);
        let non_zero_rgb = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 5 || px[1] > 5 || px[2] > 5);
        assert!(
            non_zero_rgb,
            "expected lit SGL3D frame to contain non-black pixels"
        );
    }
}
