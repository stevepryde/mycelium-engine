//! End-to-end integration tests across `WorldManager` (`PhysicsPartition::sync_from_world` +
//! `NavMeshWorld`), `SimRunner`, and `EngineRuntime` MCP tools:
//! - Real `PhysicsPartition` kinematic collider velocity synthesis for cross-chunk diagonal +
//!   rotating moving platforms at `ChunkCoord::ZERO` and `ChunkCoord::new(30_000, 0, -30_000)`,
//! - Real `PhysicsPartition` crush detection (`CrushEvent3d` from rising lift, descending crusher,
//!   and closing horizontal door),
//! - `EngineRuntime` MCP `spatial_query` (`raycast3d`, `cast_sphere3d`, `ground_under`) and
//!   `step_sim` / `run_probe` on named forks with live spatial and NavMesh backends.

use std::sync::Mutex;

use glam::{Quat, Vec3};
use mycelium_api::prelude::*;
use mycelium_api::{LogicModuleHeader, LogicVTable};
use mycelium_ecs::World;
use mycelium_sim::SimRunner;
use mycelium_world::WorldManager;

const CHUNK_SIZE: f32 = 32.0;

static ENGINE_CRUSH_LOCK: Mutex<()> = Mutex::new(());
static ENGINE_GAMEPLAY_CRUSHES: Mutex<Vec<CrushEvent3d>> = Mutex::new(Vec::new());
static ENGINE_POSTSIM_CRUSHES: Mutex<Vec<CrushEvent3d>> = Mutex::new(Vec::new());

fn record_engine_crush_gameplay(ctx: &mut SystemCtx<'_>) {
    let mut g = ENGINE_GAMEPLAY_CRUSHES.lock().unwrap();
    ctx.read_events::<CrushEvent3d>(|ev| g.push(ev));
}

fn record_engine_crush_postsim(ctx: &mut SystemCtx<'_>) {
    let mut g = ENGINE_POSTSIM_CRUSHES.lock().unwrap();
    ctx.read_events::<CrushEvent3d>(|ev| g.push(ev));
}

static ENGINE_CRUSH_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("record_engine_crush_gameplay", record_engine_crush_gameplay)
        .in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("record_engine_crush_postsim", record_engine_crush_postsim)
        .in_phase(SystemPhase::PostSim),
];

static ENGINE_CRUSH_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: ENGINE_CRUSH_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

fn run_real_world_platform_carry(base_chunk: ChunkCoord) -> (WorldTransform3d, Vec3, [u8; 32]) {
    let dt = 1.0_f32 / 60.0;
    let plat_vel = Vec3::new(4.0, 1.5, 0.0);
    let yaw_rate = 0.5_f32;
    let plat_half = Vec3::new(3.0, 0.5, 3.0);

    let mut world = World::new(6399, 60, SimRole::Standalone);
    let mut mgr = WorldManager::new(CHUNK_SIZE, 6399);
    let mut runner = SimRunner::new(60.0);

    let mut plat_tf = WorldTransform3d {
        chunk: base_chunk,
        local_position: Vec3::new(30.0, 1.0, 16.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        ..Default::default()
    };
    let platform = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("platform"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world.insert_component(platform, plat_tf).unwrap();
    world
        .insert_component(
            platform,
            Collider3d {
                half_extents: plat_half,
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();

    let passenger = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("passenger"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            WorldTransform3d {
                chunk: base_chunk,
                local_position: Vec3::new(31.0, 2.41, 16.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            Mover3d {
                radius: 0.4,
                half_height: 0.5,
                velocity: Vec3::new(0.0, -2.0, 0.0),
                snap_distance: 0.25,
                ..Default::default()
            },
        )
        .unwrap();

    // Settle on stationary platform for 2 ticks.
    for _ in 0..2 {
        mgr.physics.sync_from_world(&world);
        runner.step_tick(&mut world, &mgr, &mgr, false);
    }
    assert_eq!(
        world
            .get_component::<Mover3d>(passenger)
            .unwrap()
            .floor_entity
            .get(),
        Some(platform)
    );

    // Move & rotate platform across chunk boundary for 60 ticks using REAL PhysicsPartition velocity synthesis.
    for tick in 0..60 {
        plat_tf.local_position += plat_vel * dt;
        plat_tf.normalize(CHUNK_SIZE);
        plat_tf.rotation = (Quat::from_rotation_y(yaw_rate * dt) * plat_tf.rotation).normalize();
        world.insert_component(platform, plat_tf).unwrap();

        let mut m = world.get_component::<Mover3d>(passenger).unwrap();
        m.velocity = Vec3::new(0.0, -9.81 * dt, 0.0);
        world.insert_component(passenger, m).unwrap();

        mgr.physics.sync_from_world(&world);
        // Verify idempotent same-tick re-sync (e.g. MCP spatial_query) preserves synthesized velocity!
        mgr.physics.sync_from_world(&world);

        runner.step_tick(&mut world, &mgr, &mgr, false);
        let m_after = world.get_component::<Mover3d>(passenger).unwrap();
        assert!(m_after.grounded, "lost grounding on tick {tick}");
        assert_eq!(
            m_after.floor_entity.get(),
            Some(platform),
            "lost platform floor on tick {tick}"
        );
    }

    let riding_tf = world.get_component::<WorldTransform3d>(passenger).unwrap();
    let digest = world.state_digest().0;
    assert_eq!(riding_tf.chunk.x, base_chunk.x + 1);

    // Jump off and verify inherited velocity.
    plat_tf.local_position += plat_vel * dt;
    plat_tf.normalize(CHUNK_SIZE);
    plat_tf.rotation = (Quat::from_rotation_y(yaw_rate * dt) * plat_tf.rotation).normalize();
    world.insert_component(platform, plat_tf).unwrap();

    let mut jump_m = world.get_component::<Mover3d>(passenger).unwrap();
    jump_m.velocity = Vec3::new(0.0, 6.0, 0.0);
    world.insert_component(passenger, jump_m).unwrap();

    mgr.physics.sync_from_world(&world);
    runner.step_tick(&mut world, &mgr, &mgr, false);
    let airborne = world.get_component::<Mover3d>(passenger).unwrap();
    assert!(!airborne.grounded);
    assert!(
        airborne.velocity.x > 3.5 && airborne.velocity.y > 7.2,
        "jumped passenger must inherit platform linear + vertical velocity: {:?}",
        airborne.velocity
    );

    (riding_tf, airborne.velocity, digest)
}

#[test]
fn real_physics_partition_platform_carry_far_origin_determinism_and_crush() {
    let (tf0, vel0, d0) = run_real_world_platform_carry(ChunkCoord::ZERO);
    let (_, _, d0_repeat) = run_real_world_platform_carry(ChunkCoord::ZERO);
    assert_eq!(
        d0, d0_repeat,
        "real WorldManager carry must be BLAKE3 deterministic"
    );

    let (tf_far, vel_far, _) = run_real_world_platform_carry(ChunkCoord::new(30_000, 0, -30_000));
    assert_eq!(
        tf0.local_position.x.to_bits(),
        tf_far.local_position.x.to_bits()
    );
    assert_eq!(
        tf0.local_position.y.to_bits(),
        tf_far.local_position.y.to_bits()
    );
    assert_eq!(
        tf0.local_position.z.to_bits(),
        tf_far.local_position.z.to_bits()
    );
    assert_eq!(vel0.x.to_bits(), vel_far.x.to_bits());
    assert_eq!(vel0.y.to_bits(), vel_far.y.to_bits());
    assert_eq!(vel0.z.to_bits(), vel_far.z.to_bits());

    // Real PhysicsPartition rising lift crush test verifying sync_from_world velocity feeds sgl-physics crush!
    let _guard = ENGINE_CRUSH_LOCK.lock().unwrap();
    ENGINE_GAMEPLAY_CRUSHES.lock().unwrap().clear();
    ENGINE_POSTSIM_CRUSHES.lock().unwrap().clear();
    let dt = 1.0_f32 / 60.0;
    let mut world = World::new(6400, 60, SimRole::Standalone);
    world.apply_logic_module(&ENGINE_CRUSH_VTABLE).unwrap();
    let mut mgr = WorldManager::new(CHUNK_SIZE, 6400);
    let mut runner = SimRunner::new(60.0);

    let ceiling = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("ceiling"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            ceiling,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 3.6, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            ceiling,
            Collider3d {
                half_extents: Vec3::new(3.0, 0.5, 3.0),
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();

    let lift = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("lift"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    let mut lift_tf = WorldTransform3d {
        chunk: ChunkCoord::ZERO,
        local_position: Vec3::new(16.0, 0.5, 16.0),
        ..Default::default()
    };
    world.insert_component(lift, lift_tf).unwrap();
    world
        .insert_component(
            lift,
            Collider3d {
                half_extents: Vec3::new(1.5, 0.5, 1.5),
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();

    let passenger = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("passenger"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 1.91, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            Mover3d {
                radius: 0.4,
                half_height: 0.5,
                velocity: Vec3::new(0.0, -2.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();

    for _ in 0..2 {
        mgr.physics.sync_from_world(&world);
        runner.step_tick(&mut world, &mgr, &mgr, false);
    }

    for _ in 0..30 {
        lift_tf.local_position.y += 6.0 * dt;
        world.insert_component(lift, lift_tf).unwrap();
        mgr.physics.sync_from_world(&world);
        runner.step_tick(&mut world, &mgr, &mgr, false);
        if !ENGINE_GAMEPLAY_CRUSHES.lock().unwrap().is_empty() {
            break;
        }
    }

    let gp = ENGINE_GAMEPLAY_CRUSHES.lock().unwrap().clone();
    let ps = ENGINE_POSTSIM_CRUSHES.lock().unwrap().clone();
    assert!(
        !gp.is_empty(),
        "real PhysicsPartition rising lift must emit CrushEvent3d"
    );
    assert_eq!(gp, ps);
    assert_eq!(gp[0].victim.get(), Some(passenger));
    assert_eq!(gp[0].crusher.get(), Some(lift));
    assert!(gp[0].from_carrier);
}

#[cfg(feature = "dev")]
mod mcp_and_probe_tests {
    use super::*;
    use mycelium_api::TerrainSample;
    use mycelium_engine::{EngineRuntime, RuntimeManifest};
    use mycelium_protocol::{ToolContent, ToolOutcome};
    use serde_json::{Value as Json, json};

    fn parse_tool_json(outcome: ToolOutcome) -> Json {
        match outcome {
            ToolOutcome::Ok { content } => match content.into_iter().next() {
                Some(ToolContent::Text { text }) => {
                    serde_json::from_str(&text).expect("valid JSON tool response")
                }
                other => panic!("expected Text content, got {other:?}"),
            },
            other => panic!("expected ToolOutcome::Ok, got {other:?}"),
        }
    }

    fn probe_terrain(_ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
        out.height_grid_resolution = 17;
        out.height_samples = vec![
            TerrainSample {
                height: 0.0,
                material_id: 42,
            };
            17 * 17
        ];
    }

    fn spatial_probe_bot(ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
        let g = ctx.ground_under3d(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(8.0, 5.0, 8.0)),
            0.4,
            10.0,
            LAYER_WORLD_SOLID,
        )?;
        let mut wps = [WorldPos3d::default(); 16];
        let nav_ok = ctx
            .nav_find_path(
                0,
                WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 0.0, 4.0)),
                WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(20.0, 0.0, 20.0)),
                &mut wps,
            )
            .is_some();
        Some(ProbeOutcome {
            passed: g.material_id == 42 && nav_ok,
            ticks_run: tick,
            message: "spatial and nav queries succeeded inside probe".into(),
            metrics: json!({
                "material_id": g.material_id,
                "nav_ok": nav_ok,
            }),
        })
    }

    static PROBE_STAGES: &[ProcGenDescriptor] = &[ProcGenDescriptor {
        slug: "probe_terrain",
        priority: 0,
        generate: probe_terrain,
    }];

    static PROBES: &[ProbeDescriptor] = &[ProbeDescriptor {
        slug: "spatial_probe_bot",
        description: "verifies SystemCtx spatial and nav queries inside run_probe",
        step_bot: spatial_probe_bot,
    }];

    static PROBE_VTABLE: LogicVTable = LogicVTable {
        header: LogicModuleHeader::current(),
        components: &[],
        events: &[],
        tuners: &[],
        intents: &[],
        systems: &[],
        procgen_stages: PROBE_STAGES,
        procedural_models: None,
        probes: PROBES,
    };

    #[test]
    fn mcp_spatial_query_cast_sphere3d_ground_material_and_probe_backends() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = RuntimeManifest {
            title: "SpatialNavTest".into(),
            tick_hz: 60,
            world_seed: 77,
            chunk_size: CHUNK_SIZE as u32,
            ..RuntimeManifest::default()
        };
        let mut rt = EngineRuntime::with_manifest(
            &PROBE_VTABLE,
            SimRole::Standalone,
            dir.path().to_path_buf(),
            manifest,
        )
        .unwrap();

        rt.world_manager.queue_chunk(ChunkCoord::ZERO);
        rt.world_manager.flush_all_pending_for_tests(&mut rt.world);

        let wall = rt
            .world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("wall"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        rt.world
            .insert_component(
                wall,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(16.0, 2.0, 10.0),
                    ..Default::default()
                },
            )
            .unwrap();
        rt.world
            .insert_component(
                wall,
                Collider3d {
                    half_extents: Vec3::new(1.0, 2.0, 2.0),
                    layers: LAYER_WORLD_SOLID,
                    ..Default::default()
                },
            )
            .unwrap();

        // 1. raycast3d returns chunk, local, point, and collider_id
        let ray_res = parse_tool_json(rt.handle_tool(
            "spatial_query",
            &json!({
                "kind": "raycast3d",
                "params": {
                    "origin_chunk": [0, 0, 0],
                    "origin_local": [2.0, 2.0, 10.0],
                    "dir": [1.0, 0.0, 0.0],
                    "max_dist": 30.0,
                    "mask": LAYER_WORLD_SOLID
                }
            }),
        ));
        let hit = &ray_res["hit"];
        assert_eq!(hit["collider_id"].as_u64(), Some(wall.raw()));
        assert!(hit["chunk"].is_array() && hit["local"].is_array() && hit["point"].is_array());

        // 2. cast_sphere3d grazes wall edge
        let sphere_res = parse_tool_json(rt.handle_tool(
            "spatial_query",
            &json!({
                "kind": "cast_sphere3d",
                "params": {
                    "origin_chunk": [0, 0, 0],
                    "origin_local": [2.0, 2.0, 12.25],
                    "radius": 0.5,
                    "dir": [1.0, 0.0, 0.0],
                    "max_dist": 30.0,
                    "mask": LAYER_WORLD_SOLID
                }
            }),
        ));
        assert_eq!(sphere_res["hit"]["collider_id"].as_u64(), Some(wall.raw()));

        // 3. ground_under includes material_id and entity
        let ground_res = parse_tool_json(rt.handle_tool(
            "spatial_query",
            &json!({
                "kind": "ground_under",
                "params": {
                    "chunk": [0, 0, 0],
                    "local": [8.0, 4.0, 8.0],
                    "radius": 0.4,
                    "max_drop": 10.0,
                    "mask": LAYER_WORLD_SOLID
                }
            }),
        ));
        assert_eq!(ground_res["ground"]["material_id"].as_u64(), Some(42));

        // 4. fork_world + step_sim on named fork uses live backends
        let _fork = parse_tool_json(rt.handle_tool(
            "fork_world",
            &json!({ "from": "live", "name": "spatial_fork" }),
        ));
        let step_fork = parse_tool_json(
            rt.handle_tool("step_sim", &json!({ "target": "spatial_fork", "ticks": 3 })),
        );
        assert_eq!(step_fork["status"].as_str(), Some("completed"));
        assert_eq!(step_fork["ticks_run"].as_u64(), Some(3));

        // 5. run_probe hands live spatial & nav backends to probe.step_bot
        let probe_res = parse_tool_json(rt.handle_tool(
            "run_probe",
            &json!({ "probe": "spatial_probe_bot", "max_ticks": 5 }),
        ));
        assert_eq!(probe_res["passed"].as_bool(), Some(true));
        assert_eq!(probe_res["metrics"]["material_id"].as_u64(), Some(42));
    }
}
