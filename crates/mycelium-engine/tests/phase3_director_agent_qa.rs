//! End-to-end Phase 3 Exit-Gate Integration Test (`DIR-1`..`DIR-7`, `REN-11`, `REN-12`,
//! `CAP-1`..`CAP-6`, `AGT-3`..`AGT-11`).
//!
//! Verifies the complete Phase 3 workflow:
//! 1. Human enters God Mode (`Tab`), pins a `0.25 m` floating crate as `@1`, and paints `@zone_1`.
//! 2. Agent reads `get_director_focus` (resolving `@1`'s `EntityId` and `.prefab.ron` `LineageInfo`).
//! 3. Agent inspects via `observe_view` (annotated `@id` PNG) and `pick_pixel` without moving the human's camera.
//! 4. Agent runs `audit_region("@zone_1")`, catching the `FloatingProp` (`~0.25 m`) lint.
//! 5. Agent edits `crate_prop.prefab.ron` on disk, live-patches the crate onto the floor, and passes `audit_region` with `0` lints.
//! 6. Agent calls `run_sequence` to autonomously navigate a player bot across the world to `@1` and tap `"interact"`.
//! 7. Agent calls `capture_clip` and verifies frame capture, contact-sheet PNG, RIFF WAV, and `AudioTelemetry` spam detection.
#![cfg(all(feature = "dev", feature = "render-3d"))]

use mycelium_api::TerrainSample;
use mycelium_api::WorldPos3d;
use mycelium_api::prelude::*;
use mycelium_director::DirectorController;
use mycelium_director::sgl_2d::assets::Assets;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::{ToolContent, ToolOutcome};
use serde_json::{Value as Json, json};

fn flat_arena_stage(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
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

fn gravity_sys(ctx: &mut SystemCtx<'_>) {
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
    systems: [SystemDescriptor::new("gravity_sys", gravity_sys)],
    procgen: [ProcGenDescriptor {
        slug: "flat_arena",
        priority: 0,
        generate: flat_arena_stage,
    }],
    probes: [],
);

fn parse_tool_json(outcome: ToolOutcome) -> Json {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(ToolContent::Text { text }) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected first ToolContent::Text, got {other:?}"),
        },
        other => panic!("expected ToolOutcome::Ok, got {other:?}"),
    }
}

#[test]
fn phase3_exit_gate_director_pin_zone_observe_audit_fix_navigate_and_capture() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("world/prefabs")).unwrap();

    // Unit box (`half_extents = 0.5`) placed at `y = 0.75` -> bottom sits at `0.25 m` above `y = 0.0` floor!
    let floating_prefab = r#"(
    slug: "supply_crate",
    components: {
        "world_transform3d": (
            chunk: (0, 0, 0),
            local_position: (16.0, 0.75, 16.0),
            scale: (1.0, 1.0, 1.0),
        ),
        "collider3d": (
            half_extents: (0.5, 0.5, 0.5),
            shape_kind: 0,
            active: true,
        ),
        "mesh3d": (
            primitive_kind: 0,
            base_color: (0.85, 0.45, 0.15, 1.0),
            visible: true,
        ),
    },
)"#;
    std::fs::write(
        tmp.path().join("world/prefabs/supply_crate.prefab.ron"),
        floating_prefab,
    )
    .unwrap();

    let manifest = RuntimeManifest {
        title: "Phase3ExitGate".into(),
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

    // Stream & build terrain + NavMesh around chunk (0,0,0)
    rt.world_manager.update(&mut rt.world, &[ChunkCoord::ZERO]);
    rt.world_manager.flush_all_pending_for_tests(&mut rt.world);

    // Add sun light + ambient sky + spatial audio emitter + player bot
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
                rotation: Quat::from_rotation_x(-0.85),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            sun,
            DirectionalLight3d {
                illuminance: 3.5,
                ..Default::default()
            },
        )
        .unwrap();

    let beacon = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("audio_beacon"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            beacon,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(18.0, 1.0, 16.0),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            beacon,
            AudioEmitter3d {
                clip: AssetId(101),
                volume: 0.7,
                range: 30.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let bot = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("player_bot"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            bot,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(4.0, 1.2, 4.0),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world.insert_component(bot, Mover3d::default()).unwrap();

    // Spawn the floating supply crate from its prefab
    let crate_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("supply_crate", &mut rt.world, &mut rt.world_manager.lineage)
        .expect("spawn supply_crate");
    rt.world_manager.physics.sync_from_world(&rt.world);
    rt.world_manager.nav.sync_dynamic_blockers(&rt.world);

    // 1. Human enters Director God Mode (`Tab`), aims at the floating crate, places `@1`, and paints `@zone_1`
    let mut ui_assets = Assets::new();
    let mut director = DirectorController::new(&mut ui_assets);
    director.toggle_director();
    assert!(director.active);
    director.flycam.chunk = ChunkCoord::ZERO;
    director.flycam.local_pos = Vec3::new(16.0, 0.75, 22.0);
    director.flycam.yaw_rad = 0.0; // looking along -Z toward (16.0, 0.75, 16.0)
    director.flycam.pitch_rad = 0.0;
    let saved_human_cam_pos = director.flycam.local_pos;

    let viewport = glam::Vec2::new(800.0, 600.0);
    let center_px = viewport * 0.5;
    let hovered = director
        .deixis
        .update_hover(
            &director.flycam,
            center_px,
            viewport,
            &rt.world_manager,
            100.0,
            None,
        )
        .cloned()
        .expect("Director ray hits floating crate");
    assert_eq!(hovered.entity, Some(crate_eid));

    let pin = director.deixis.place_pin(
        &hovered,
        &rt.world_manager,
        &|lin| rt.resolve_lineage_info(lin),
        None,
    );
    assert_eq!(pin.name, "@1");

    director.deixis.begin_zone_drag(WorldPos3d::new(
        ChunkCoord::ZERO,
        Vec3::new(10.0, -1.0, 10.0),
    ));
    director.deixis.update_zone_drag(WorldPos3d::new(
        ChunkCoord::ZERO,
        Vec3::new(22.0, 4.0, 22.0),
    ));
    let zone = director
        .deixis
        .finish_zone_drag(false, 32.0)
        .expect("paint @zone_1");
    assert_eq!(zone.name, "@zone_1");

    rt.director_focus = director.sync_focus_state(rt.world.tick(), false).clone();

    // 2. Agent calls `get_director_focus` and discovers `@1` (`supply_crate` prefab) and `@zone_1`
    let focus_json = parse_tool_json(rt.handle_tool("get_director_focus", &json!({})));
    assert_eq!(focus_json["director_active"], true);
    assert_eq!(focus_json["pins"][0]["name"], "@1");
    assert_eq!(focus_json["pins"][0]["entity"], crate_eid.raw());
    assert_eq!(focus_json["pins"][0]["lineage"]["origin"], "prefab");
    assert_eq!(
        focus_json["pins"][0]["lineage"]["prefab_slug"],
        "supply_crate"
    );
    assert_eq!(focus_json["zones"][0]["name"], "@zone_1");

    // 3. Agent calls `observe_view` (annotated) and `pick_pixel` without moving human camera!
    let obs_outcome = rt.handle_tool(
        "observe_view",
        &json!({
            "pin": "@1",
            "annotated": true,
            "channels": ["rgb", "annotated", "depth"]
        }),
    );
    if let ToolOutcome::Ok { ref content } = obs_outcome {
        assert!(
            content
                .iter()
                .any(|c| matches!(c, ToolContent::ImagePng { base64 } if !base64.is_empty())),
            "observe_view must return inline base64 PNG"
        );
    } else {
        panic!("observe_view failed: {obs_outcome:?}");
    }
    // Human's Director camera did NOT move!
    assert_eq!(director.flycam.local_pos, saved_human_cam_pos);
    assert_eq!(rt.director_focus.camera_local, saved_human_cam_pos);

    let picked_json = parse_tool_json(rt.handle_tool(
        "pick_pixel",
        &json!({ "x": 192, "y": 192, "view": "agent" }),
    ));
    assert!(picked_json["picked"].is_object());

    // 4. Agent runs `audit_region("@zone_1")` -> catches the `0.25 m` FloatingProp!
    let audit_before =
        parse_tool_json(rt.handle_tool("audit_region", &json!({ "zone": "@zone_1" })));
    assert_eq!(audit_before["passed"], false);
    let floating_hit = audit_before["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["entity"] == crate_eid.raw())
        .expect("audit_region must flag the floating supply_crate");
    let gap = floating_hit["metric_metres"].as_f64().unwrap();
    assert!(
        (gap - 0.25).abs() < 0.05,
        "expected ~0.25m floating gap, got {gap}"
    );
    assert_eq!(floating_hit["lineage"]["prefab_slug"], "supply_crate");

    // 5. Agent edits `supply_crate.prefab.ron` (`y: 0.75 -> 0.5`), hot-reloads it, and passes `audit_region`!
    let grounded_prefab = floating_prefab.replace("16.0, 0.75, 16.0", "16.0, 0.5, 16.0");
    std::fs::write(
        tmp.path().join("world/prefabs/supply_crate.prefab.ron"),
        grounded_prefab,
    )
    .unwrap();
    let reload_errs =
        rt.reload_changed_files(&["world/prefabs/supply_crate.prefab.ron".to_string()]);
    assert!(
        reload_errs.is_empty(),
        "prefab reload errors: {reload_errs:?}"
    );

    let audit_after =
        parse_tool_json(rt.handle_tool("audit_region", &json!({ "zone": "@zone_1" })));
    assert_eq!(
        audit_after["passed"], true,
        "expected 0 audit findings after grounding crate, got: {audit_after}"
    );
    assert_eq!(audit_after["finding_count"], 0);

    // 6. Agent autonomously navigates `player_bot` to `@1` via `run_sequence` and taps `"interact"`!
    let seq_res = parse_tool_json(rt.handle_tool(
        "run_sequence",
        &json!({
            "steps": [
                {
                    "step": "move_to",
                    "to": { "kind": "pin", "name": "@1" },
                    "arrival_radius": 2.2,
                    "timeout_ticks": 300
                },
                {
                    "step": "tap_action",
                    "action": "interact"
                },
                {
                    "step": "wait_ticks",
                    "ticks": 5
                }
            ]
        }),
    ));
    assert_eq!(seq_res["completed"], true, "run_sequence failed: {seq_res}");
    assert_eq!(seq_res["steps_completed"], 3);

    // 7. Agent calls `capture_clip` and verifies contact-sheet PNG, RIFF WAV, and spatial AudioTelemetry!
    let clip_res = parse_tool_json(rt.handle_tool(
        "capture_clip",
        &json!({
            "width": 256,
            "height": 144,
            "duration_ticks": 12,
            "fps": 15,
            "include_audio": true
        }),
    ));
    assert_eq!(clip_res["duration_ticks"], 12);
    assert!(clip_res["frames_captured"].as_u64().unwrap() >= 3);
    let sheet_path = clip_res["contact_sheet_png_path"].as_str().unwrap();
    let wav_path = clip_res["wav_path"].as_str().unwrap();
    assert!(std::path::Path::new(sheet_path).is_file());
    assert!(std::path::Path::new(wav_path).is_file());
    assert_eq!(clip_res["audio_telemetry"]["sample_rate_hz"], 48_000);
    assert_eq!(clip_res["audio_telemetry"]["spam_warning"], false);
}

mod rewind_fixture {
    use mycelium_api::prelude::*;

    fn move_system(ctx: &mut SystemCtx<'_>) {
        let dt = ctx.dt();
        let fwd = f32::from(ctx.action_held(0, "move_forward"));
        ctx.for_each_mut::<Mover3d>(|_, m| {
            m.velocity.z = -5.0 * fwd;
            m.velocity.y = (m.velocity.y - 20.0 * dt).max(-30.0);
        });
    }

    export_game!(
        components: [],
        events: [],
        tuners: [],
        systems: [SystemDescriptor::new("test_move", move_system)],
        procgen: [],
        probes: [],
    );
}

#[test]
fn director_rewind_uses_physics_backends_preserves_anchor_and_exposes_viewport_size() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::new(
        rewind_fixture::logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
    )
    .unwrap();

    // Place a solid floor and a mover + gameplay Camera3d at distant chunk (32, 0, 0).
    let far_chunk = ChunkCoord::new(32, 0, 0);
    let floor_wt = WorldTransform3d {
        chunk: far_chunk,
        local_position: Vec3::new(16.0, -0.5, 16.0),
        ..WorldTransform3d::default()
    };
    let floor_col = Collider3d {
        shape_kind: 0,
        half_extents: Vec3::new(16.0, 0.5, 16.0),
        layers: 1,
        active: true,
        ..Collider3d::default()
    };
    let floor_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("far_floor"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world.insert_component(floor_eid, floor_wt).unwrap();
    rt.world.insert_component(floor_eid, floor_col).unwrap();

    let player_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("far_player"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(16.0, 1.0, 20.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            Mover3d {
                radius: 0.4,
                half_height: 0.5,
                collision_mask: 1,
                ..Mover3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            Camera3d {
                active: true,
                priority: 10,
                fov_y_degrees: 75.0,
                ..Camera3d::default()
            },
        )
        .unwrap();

    // Record 85 ticks with simulated `move_forward` input across a 60-tick keyframe boundary.
    let mut tick_75_pos = Vec3::ZERO;
    let mut tick_75_digest = None;
    for t in 1..=85u64 {
        rt.set_player_action(0, "move_forward", t <= 78, if t <= 78 { 1.0 } else { 0.0 });
        let _ = rt.step_once();
        if rt.world.tick() == 75 {
            tick_75_pos = rt
                .world
                .get_component::<WorldTransform3d>(player_eid)
                .unwrap()
                .local_position;
            tick_75_digest = Some(rt.world.state_digest());
        }
    }
    assert!(
        tick_75_pos.y > 0.7 && tick_75_pos.z < 19.0,
        "player should stand on floor and move forward during recording, got {tick_75_pos:?}"
    );

    // Activate Director Mode with flycam at ChunkCoord::ZERO and verify gameplay camera chunk
    // `(32, 0, 0)` is STILL preserved alongside the flycam so pressing Tab never unloads the floor.
    rt.director_focus.director_active = true;
    rt.director_focus.camera_chunk = ChunkCoord::ZERO;
    assert_eq!(rt.primary_gameplay_camera_chunk(), Some(far_chunk));

    // Replay from a different keyframe, then advance within an interval. Neither operation
    // can change the actual player, physics queries or controls at the current tick.
    let live_digest = rt.world.state_digest();
    let live_pose = rt.world_manager.hierarchy.get(player_eid).unwrap().position;
    rt.inspect_history(Some(12)).unwrap();
    rt.inspect_history(Some(65)).unwrap();
    rt.inspect_history(Some(75)).expect("preview tick 75");
    let rewound_pos = rt
        .viewed_world()
        .get_component::<WorldTransform3d>(player_eid)
        .unwrap()
        .local_position;
    assert!(
        (rewound_pos - tick_75_pos).length() < 1e-4,
        "physics-backed rewind must match recorded position {tick_75_pos:?}, got {rewound_pos:?}"
    );
    assert_eq!(Some(rt.viewed_world().state_digest()), tick_75_digest);
    assert_eq!(
        rt.viewed_manager()
            .hierarchy
            .get(player_eid)
            .unwrap()
            .position
            .local,
        tick_75_pos,
    );
    assert_eq!(rt.world.state_digest(), live_digest);
    assert_eq!(
        rt.world_manager.hierarchy.get(player_eid).unwrap().position,
        live_pose
    );
    assert!(rt.inspect_history(Some(90)).is_err());
    assert_eq!(rt.world.state_digest(), live_digest);
    rt.inspect_history(None).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), live_digest);
    assert_eq!(rt.world.tick(), 85);
    rt.step_once();
    assert_eq!(rt.world.tick(), 86);
    rt.inspect_history(Some(85)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), live_digest);
    rt.inspect_history(None).unwrap();

    // Viewport size is exposed via SystemCtx without mutating deterministic state_digest().
    let digest_before = rt.world.state_digest();
    rt.world.set_viewport_size(glam::Vec2::new(1920.0, 1080.0));
    {
        let ctx = SystemCtx::new(&mut rt.world);
        assert_eq!(ctx.viewport_size(), glam::Vec2::new(1920.0, 1080.0));
    }
    assert_eq!(rt.world.state_digest(), digest_before);
}
