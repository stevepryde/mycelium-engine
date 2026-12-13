//! Comprehensive Stage 2 verification suite for `mycelium-engine`:
//! - `ClientWindowApp` (`DirectorWindowHarness`) full interactive Director Mode loop (`DIR-1`..`DIR-7`)
//! - Shared `RenderBridge` `observe_view` (`orbit`, `turntable_4`, `ortho_top_map`, `before_after`),
//!   `pick_pixel_with_world` on collider-less `Mesh3d`, `audit_region` `visual_health` + `render_status`,
//!   and `capture_clip` with custom resolution + `sequence` + `.mp4`/`.wav`/`AudioTelemetry`
//! - MCP inspection & mutation tools (`describe_schemas`, `query_entities`, `inspect_entity`,
//!   `read_trace`, `spatial_query` batch/`line_of_sight`/`sweep_capsule`/fork target, `patch_world`)
//! - Forked hyper-time simulation, watchpoints (`Lt`, `Eq`, `Changed`), panic rollback,
//!   3D `ProcGenStage` + `Mover3d` `run_probe` & multi-seed `sim_batch` with `.mycelium/repros/*.tape.ron`,
//!   `save_tape(from: "@clip_1")` + `replay_tape(verify_digests: true)`, and CLI `--audit` / `--replay-tapes`.
#![cfg(all(feature = "dev", feature = "render-3d"))]

use std::path::Path;

use mycelium_api::prelude::*;
use mycelium_api::{SpatialQueryBackend, TerrainSample};
use mycelium_engine::mycelium_director::{EditorCommand, sgl_2d::assets::Texture};
use mycelium_engine::mycelium_render::RenderBridge;
use mycelium_engine::{
    DirectorWindowHarness, EngineRuntime, RuntimeManifest, run_cli_audit, run_cli_replay_tapes,
};
use mycelium_protocol::{
    AnnotationKind, GameMessage, HostMessage, ReplayTape, RewindClipBookmark, ToolContent,
    ToolOutcome,
};
use serde_json::{Value as Json, json};
use winit::event::{DeviceEvent, MouseButton};
use winit::keyboard::KeyCode;

#[derive(Clone, Copy, Debug, PartialEq, Tune)]
#[tune(slug = "combat_tuning")]
#[repr(C)]
struct CombatTuning {
    #[tune(min = 1.0, max = 20.0, step = 0.25, unit = "m/s")]
    pub move_speed: f32,
    #[tune(min = 1.0, max = 25.0, step = 0.5, unit = "m/s")]
    pub jump_impulse: f32,
    #[tune(min = 0.0, max = 5.0, step = 0.1)]
    pub recoil_kick: f32,
}

impl Default for CombatTuning {
    fn default() -> Self {
        Self {
            move_speed: 6.0,
            jump_impulse: 8.5,
            recoil_kick: 1.2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "integrity_state", replicated)]
#[repr(C)]
struct IntegrityState {
    pub hp: i32,
    pub drain_per_tick: i32,
    pub trigger_panic: bool,
    pub _pad: [u8; 3],
}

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

fn arena_sim_system(ctx: &mut SystemCtx<'_>) {
    let dt = ctx.dt();
    let tune = ctx.tuner::<CombatTuning>();
    let fwd = if ctx.action_held(0, "move_forward") {
        1.0
    } else {
        0.0
    };
    let aim = ctx.player_aim(0);

    ctx.for_each_mut::<IntegrityState>(|_id, st| {
        assert!(
            !st.trigger_panic,
            "injected integrity_state panic triggered"
        );
        if st.drain_per_tick != 0 {
            st.hp -= st.drain_per_tick;
        }
    });

    // Only drive player-controlled movers when `move_forward` is held in direct input tests.
    if fwd > 0.0 {
        let yaw = aim.yaw;
        let dir = Vec3::new(-yaw.sin(), 0.0, -yaw.cos());
        let speed = tune.move_speed;
        ctx.for_each_mut::<Mover3d>(|_id, mv| {
            mv.velocity.x = dir.x * speed * fwd;
            mv.velocity.z = dir.z * speed * fwd;
        });
    }

    ctx.for_each_mut::<Mover3d>(|_id, mv| {
        if !mv.grounded {
            mv.velocity.y = (mv.velocity.y - 18.0 * dt).max(-30.0);
        }
    });
}

fn arena_survival_probe(ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
    if tick == 1 {
        let seed_13_first = mycelium_api::sgl_core::SplitMix64::new(13).next_u64();
        let is_failing_seed = ctx.random_u64() == seed_13_first;
        ctx.spawn()
            .with(WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 1.5, 16.0),
                ..WorldTransform3d::default()
            })
            .with(Mover3d {
                radius: 0.4,
                half_height: 0.5,
                ..Mover3d::default()
            })
            .with(IntegrityState {
                hp: 100,
                drain_per_tick: if is_failing_seed { 25 } else { 0 },
                trigger_panic: false,
                _pad: [0; 3],
            });
    }

    let mut runner_pos = None;
    let mut runner_grounded = false;
    let mut runner_hp = 100i32;
    ctx.for_each2::<WorldTransform3d, Mover3d>(|id, wt, mv| {
        if let Some(st) = ctx.get::<IntegrityState>(id) {
            runner_pos = Some(WorldPos3d::new(wt.chunk, wt.local_position));
            runner_grounded = mv.grounded;
            runner_hp = st.hp;
        }
    });

    if runner_hp <= 0 {
        return Some(ProbeOutcome {
            passed: false,
            ticks_run: tick,
            message: format!("runner depleted hp at tick {tick}"),
            metrics: json!({ "hp": runner_hp, "grounded": runner_grounded }),
        });
    }

    if tick >= 18 {
        let pos = runner_pos.unwrap_or_default();
        let has_nav = ctx.nav_closest_point(0, pos, 3.0).is_some();
        let has_ground = ctx.ground_under3d(pos, 0.4, 5.0, u32::MAX).is_some();
        let passed = runner_grounded && has_nav && has_ground && pos.local.y > 0.3;
        return Some(ProbeOutcome {
            passed,
            ticks_run: tick,
            message: format!(
                "grounded={runner_grounded} nav={has_nav} ground={has_ground} y={:.3}",
                pos.local.y
            ),
            metrics: json!({
                "y": pos.local.y,
                "grounded": runner_grounded,
                "has_nav": has_nav,
            }),
        });
    }
    None
}

export_game!(
    components: [IntegrityState],
    events: [],
    tuners: [CombatTuning],
    systems: [SystemDescriptor::new("arena_sim_system", arena_sim_system)],
    procgen: [ProcGenDescriptor {
        slug: "flat_arena",
        priority: 0,
        generate: flat_arena_stage,
    }],
    probes: [ProbeDescriptor {
        slug: "arena_survival",
        description: "Verify 3D ProcGen terrain collision, NavMesh, and IntegrityState survival.",
        step_bot: arena_survival_probe,
    }],
);

fn parse_tool_json(outcome: ToolOutcome) -> Json {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(ToolContent::Text { text }) => {
                serde_json::from_str(&text).expect("valid tool JSON")
            }
            other => panic!("expected Text content, got {other:?}"),
        },
        other => panic!("expected ToolOutcome::Ok, got {other:?}"),
    }
}

fn read_png_dimensions(path: &Path) -> (u32, u32) {
    let bytes = std::fs::read(path).expect("read PNG file");
    assert!(
        bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR",
        "invalid PNG header in {}",
        path.display()
    );
    let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (w, h)
}

fn write_test_project_files(root: &Path) {
    std::fs::create_dir_all(root.join("world/prefabs")).unwrap();
    std::fs::create_dir_all(root.join("world/regions")).unwrap();
    std::fs::create_dir_all(root.join("world/tuning")).unwrap();

    std::fs::write(
        root.join("world/prefabs/test_crate.prefab.ron"),
        r#"(
    slug: "test_crate",
    components: {
        "world_transform3d": (
            chunk: (0, 0, 0),
            local_position: (16.0, 0.5, 16.0),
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
)"#,
    )
    .unwrap();

    // Collider-less visual prop for testing `pick_pixel_with_world` and Director hybrid hover!
    std::fs::write(
        root.join("world/prefabs/visual_lamp.prefab.ron"),
        r#"(
    slug: "visual_lamp",
    components: {
        "world_transform3d": (
            chunk: (0, 0, 0),
            local_position: (12.0, 1.2, 16.0),
            scale: (0.8, 0.8, 0.8),
        ),
        "mesh3d": (
            primitive_kind: 1,
            base_color: (0.2, 0.9, 1.0, 1.0),
            visible: true,
        ),
    },
)"#,
    )
    .unwrap();

    std::fs::write(
        root.join("world/regions/arena_yard.region.ron"),
        r#"(
    slug: "arena_yard",
    stamps: [
        (
            key: "center_pad",
            priority: 1,
            shape: Box3d(center: (16.0, 0.0, 16.0), half_extents: (8.0, 2.0, 8.0)),
            op: Flatten(target_y: 0.0, falloff: 1.0),
        ),
    ],
)"#,
    )
    .unwrap();

    std::fs::write(
        root.join("world/tuning/combat_tuning.ron"),
        "(\n    move_speed: 6.0,\n    jump_impulse: 8.5,\n    recoil_kick: 1.2,\n)\n",
    )
    .unwrap();
}

fn spawn_sun_light(rt: &mut EngineRuntime) {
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
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            sun,
            DirectionalLight3d {
                illuminance: 3.5,
                ..DirectionalLight3d::default()
            },
        )
        .unwrap();
}

fn shortcut(
    harness: &mut DirectorWindowHarness,
    bridge: &mut RenderBridge,
    code: KeyCode,
    shift: bool,
) {
    harness.modifiers_changed(Some(bridge), shift, true);
    harness.key_event(Some(bridge), code, true);
    harness.key_event(Some(bridge), code, false);
    harness.modifiers_changed(Some(bridge), false, false);
    harness.frame(bridge, 1.0 / 60.0);
}

fn click_control(harness: &mut DirectorWindowHarness, bridge: &mut RenderBridge, x: f64, y: f64) {
    harness.cursor_moved(Some(bridge), x, y);
    harness.frame(bridge, 1.0 / 60.0);
    harness.mouse_input(Some(bridge), MouseButton::Left, true);
    harness.frame(bridge, 1.0 / 60.0);
    harness.mouse_input(Some(bridge), MouseButton::Left, false);
    harness.frame(bridge, 1.0 / 60.0);
}

fn save_note(harness: &mut DirectorWindowHarness, bridge: &mut RenderBridge, text: &str) {
    harness.director_mut().unwrap().editor.insert_text(text);
    shortcut(harness, bridge, KeyCode::KeyS, false);
}

#[test]
fn client_window_app_director_mode_interactive_loop_end_to_end() {
    let Ok(mut bridge) = RenderBridge::new_headless(800, 600, 32.0) else {
        eprintln!("skipping DirectorWindowHarness GPU test: no wgpu adapter");
        return;
    };

    let tmp = tempfile::tempdir().unwrap();
    write_test_project_files(tmp.path());

    let mut manifest = RuntimeManifest {
        title: "DirectorWindowTest".into(),
        chunk_size: 32,
        tick_hz: 60,
        sim_radius: 1,
        render_radius: 1,
        canvas: (800, 600),
        world_seed: 101,
        ..RuntimeManifest::default()
    };
    manifest.input.mouse_sensitivity = 0.004;
    manifest.input.invert_y = true;
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        manifest.clone(),
    )
    .expect("create runtime");
    rt.flush_deterministic_streaming_anchors();
    spawn_sun_light(&mut rt);

    // Spawn an enemy mover FIRST, and the local player mover + Camera3d SECOND, to verify
    // contextual teleport targets the player avatar.
    let enemy_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("enemy_grunt"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            enemy_eid,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 0.9, 6.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(enemy_eid, Mover3d::default())
        .unwrap();

    let player_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("local_player"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(16.0, 0.9, 22.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(player_eid, Mover3d::default())
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            Camera3d {
                active: true,
                priority: 10,
                fov_y_degrees: 60.0,
                ..Camera3d::default()
            },
        )
        .unwrap();

    let crate_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("test_crate", &mut rt.world, &mut rt.world_manager.lineage)
        .expect("spawn test_crate");
    let lamp_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("visual_lamp", &mut rt.world, &mut rt.world_manager.lineage)
        .expect("spawn visual_lamp");

    assert!(rt.world.set_entity_lineage(lamp_eid, LineageId::DYNAMIC));

    let mut harness = DirectorWindowHarness::new(rt);
    harness.init(&mut bridge);
    assert!(!harness.is_director_active());

    // Compare the same device motion across gameplay and a detached, paused camera.
    let motion = DeviceEvent::MouseMotion {
        delta: (100.0, -50.0),
    };
    harness.device_event(&motion, true);
    harness.frame(&mut bridge, 0.05);
    let player_aim = harness
        .runtime()
        .world
        .player_aim(harness.runtime().local_player_id());
    assert!(player_aim.yaw < 0.0 && player_aim.pitch < 0.0);
    let live_tick = harness.runtime().world.tick();
    harness.key_event(Some(&mut bridge), KeyCode::Tab, true);
    harness.key_event(Some(&mut bridge), KeyCode::Tab, false);
    assert!(harness.is_director_active());
    assert!(harness.runtime().director_focus.director_active);
    assert!(harness.runtime().paused);

    // Aim flycam directly at `test_crate` at `(16.0, 0.5, 16.0)` from `(16.0, 0.5, 22.0)` (`-Z`).
    {
        let dir = harness.director_mut().unwrap();
        dir.flycam.chunk = ChunkCoord::ZERO;
        dir.flycam.local_pos = Vec3::new(16.0, 0.5, 22.0);
        dir.flycam.yaw_rad = 0.0;
        dir.flycam.pitch_rad = 0.0;
        dir.flycam.fov_y_degrees = 60.0;
    }

    // Starting a mouse-look gesture off-center leaves the camera pointing forward.
    harness.cursor_moved(Some(&mut bridge), 600.0, 150.0);
    harness.mouse_input(Some(&mut bridge), MouseButton::Right, true);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(
        harness
            .director()
            .unwrap()
            .flycam
            .forward()
            .distance(Vec3::NEG_Z)
            < 1e-3
    );

    // Release before the frame to check the final captured delta is not lost.
    harness.device_event(&motion, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Right, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    let flycam = &harness.director().unwrap().flycam;
    assert!((flycam.yaw_rad - player_aim.yaw).abs() < 1e-5);
    assert!((flycam.pitch_rad - player_aim.pitch).abs() < 1e-5);
    let turned = flycam.forward();
    harness.device_event(&motion, false);

    // Moving the pointer with the button up leaves the new heading alone.
    harness.cursor_moved(Some(&mut bridge), 400.0, 300.0);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(
        harness
            .director()
            .unwrap()
            .flycam
            .forward()
            .distance(turned)
            < 1e-3
    );
    let flycam = &mut harness.director_mut().unwrap().flycam;
    flycam.yaw_rad = 0.0;
    flycam.pitch_rad = 0.0;

    harness.key_event(Some(&mut bridge), KeyCode::KeyW, true);
    harness.frame(&mut bridge, 0.05);
    harness.key_event(Some(&mut bridge), KeyCode::KeyW, false);
    assert!(harness.director().unwrap().flycam.local_pos.z < 22.0);
    harness.director_mut().unwrap().flycam.local_pos.z = 22.0;
    assert_eq!(harness.runtime().world.tick(), live_tick);

    // 2. Move cursor over viewport center `(400, 300)` -> hover hits `test_crate` and sets hover `sgl_3d::Outline` (`DIR-3`).
    harness.cursor_moved(Some(&mut bridge), 400.0, 300.0);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert_eq!(
        harness
            .director()
            .unwrap()
            .deixis
            .hovered
            .as_ref()
            .and_then(|h| h.entity),
        Some(crate_eid)
    );
    assert_eq!(bridge.director_outline_entities(), &[crate_eid]);

    // Select, type and cancel. A normal click and an abandoned draft have no side effects.
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(harness.runtime().director_focus.pins.is_empty());
    let dir = harness.director().unwrap();
    assert_eq!(dir.editor.selected[0].entity, Some(crate_eid));
    let camera_pos = dir.flycam.local_pos;
    harness.key_event_with_text(Some(&mut bridge), KeyCode::KeyW, true, Some("w"), false);
    harness.frame(&mut bridge, 0.05);
    harness.key_event(Some(&mut bridge), KeyCode::KeyW, false);
    harness.key_event_with_text(Some(&mut bridge), KeyCode::Space, true, Some(" "), false);
    harness.key_event(Some(&mut bridge), KeyCode::Space, false);
    harness.key_event(Some(&mut bridge), KeyCode::F2, true);
    harness.key_event(Some(&mut bridge), KeyCode::F2, false);
    harness.frame(&mut bridge, 0.05);
    let dir = harness.director().unwrap();
    assert_eq!(dir.editor.draft, "w ");
    assert_eq!(dir.flycam.local_pos, camera_pos);
    assert!(!dir.tuner.open);
    assert_eq!(harness.runtime().world.tick(), live_tick);
    harness.key_event(Some(&mut bridge), KeyCode::Escape, true);
    harness.key_event(Some(&mut bridge), KeyCode::Escape, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(!harness.director().unwrap().editor.visible());
    assert!(
        mycelium_protocol::annotations::load(tmp.path())
            .unwrap()
            .is_empty()
    );

    // Only explicit submission creates a persistent pin and captures its context.
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    save_note(
        &mut harness,
        &mut bridge,
        "Keep the crate near the entrance.",
    );
    let crate_note = harness
        .runtime()
        .director_focus
        .annotations
        .first()
        .expect("saved note");
    let crate_note_id = crate_note.id.clone();
    assert_eq!(crate_note.kind, AnnotationKind::Note);
    assert_eq!(crate_note.tick, live_tick);
    let original = Texture::load(
        &tmp.path()
            .join(crate_note.screenshot_path.as_ref().expect("scene capture")),
    )
    .unwrap();
    let pins = &harness.runtime().director_focus.pins;
    assert_eq!(pins.len(), 1);
    let pin1 = &pins[0];
    assert_eq!(pin1.name, "@1");
    assert_eq!(pin1.entity, Some(crate_eid.raw()));
    let thumb_path = tmp
        .path()
        .join(pin1.thumbnail_path.as_deref().expect("pin thumbnail path"));
    assert!(
        thumb_path.is_file(),
        "expected auto-captured @1 PNG on disk"
    );
    assert_eq!(read_png_dimensions(&thumb_path), (384, 384));
    let gp = pin1.global_pos.expect("pin global_pos");
    assert!((gp[0] - 16.0).abs() < 0.6 && (gp[1] - 0.5).abs() < 0.6);
    assert!(
        pin1.components
            .as_ref()
            .is_some_and(|c| c.get("mesh3d").is_some())
    );
    let (aabb_min, aabb_max) = pin1.world_aabb.expect("pin world_aabb");
    assert!((aabb_min[0] - 15.5).abs() < 1e-3 && (aabb_max[0] - 16.5).abs() < 1e-3);

    // Compare must bring back the original camera and recorded pixels after the
    // user has moved the camera.
    let dir = harness.director_mut().unwrap();
    dir.flycam.local_pos.x += 4.0;
    dir.editor.open_annotation(&crate_note_id);
    dir.editor.command = Some(EditorCommand::Compare(crate_note_id.clone()));
    harness.frame(&mut bridge, 1.0 / 60.0);
    let dir = harness.director().unwrap();
    let loaded = bridge
        .assets_2d
        .get(dir.editor.comparison.expect("before view"))
        .unwrap();
    assert_eq!(dir.flycam.local_pos, camera_pos);
    assert!(
        loaded.rgba == original.rgba,
        "comparison must use the selected note's screenshot"
    );
    harness.director_mut().unwrap().editor.cancel();

    // Look down through the dynamic lamp toward the procedurally generated floor.
    {
        let dir = harness.director_mut().unwrap();
        dir.flycam.local_pos.y = 3.5;
        dir.flycam.pitch_rad = -0.5;
        let (origin, ray) = dir
            .flycam
            .unproject_cursor_ray(Vec2::new(76.0, 239.0), Vec2::new(800.0, 600.0));
        let floor = harness
            .runtime()
            .world_manager
            .pick_ray3d(origin, ray, 500.0, u32::MAX)
            .expect("floor behind collider-less lamp");
        assert_ne!(floor.lineage, LineageId::DYNAMIC);
    }

    // A click between cursor motion and the next hover frame cannot pin either object.
    harness.cursor_moved(Some(&mut bridge), 76.0, 239.0);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    assert_eq!(harness.runtime().director_focus.pins.len(), 1);

    // The collider-less lamp is outlined on hover alongside the pinned crate.
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert_eq!(bridge.director_outline_entities(), &[crate_eid, lamp_eid]);
    // A small movement while clicking the visible preview must still select the lamp.
    harness.cursor_moved(Some(&mut bridge), 78.0, 239.0);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.cursor_moved(Some(&mut bridge), 80.0, 239.0);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    let editor = &mut harness.director_mut().unwrap().editor;
    assert_eq!(editor.selected[0].entity, Some(lamp_eid));
    editor.insert_text("Keep this lamp warm.");
    shortcut(&mut harness, &mut bridge, KeyCode::KeyS, true);
    let lamp_rule = harness
        .runtime()
        .director_focus
        .annotations
        .iter()
        .find(|a| a.kind == AnnotationKind::Rule)
        .unwrap();
    let lamp_id = lamp_rule.id.clone();
    let [_, lamp_pin] = harness.runtime().director_focus.pins.as_slice() else {
        panic!("expected both pins");
    };
    assert_eq!(lamp_pin.entity, Some(lamp_eid.raw()));
    assert!(matches!(
        lamp_pin.lineage,
        mycelium_protocol::LineageInfo::Dynamic
    ));
    // The rule badge sits over terrain. Its click must reopen the rule instead of
    // selecting the floor. Delete and undo must affect only this rule, including on disk.
    click_control(&mut harness, &mut bridge, 102.0, 239.0);
    assert_eq!(
        harness.director().unwrap().editor.open_id(),
        Some(lamp_id.as_str())
    );
    harness.cursor_moved(Some(&mut bridge), 6.0, 60.0);
    harness.key_event(Some(&mut bridge), KeyCode::Delete, true);
    harness.key_event(Some(&mut bridge), KeyCode::Delete, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    let [remaining] = harness.runtime().director_focus.pins.as_slice() else {
        panic!("expected only the crate to remain");
    };
    assert_eq!(remaining.entity, Some(crate_eid.raw()));
    assert_eq!(
        mycelium_protocol::annotations::load(tmp.path())
            .unwrap()
            .len(),
        1
    );
    shortcut(&mut harness, &mut bridge, KeyCode::KeyZ, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    let notes = mycelium_protocol::annotations::load(tmp.path()).unwrap();
    let restored = notes
        .iter()
        .find(|a| a.id == lamp_id)
        .expect("undo restores the lamp rule");
    assert_eq!(restored.pins[0].entity, Some(lamp_eid.raw()));
    assert_eq!(restored.text, "Keep this lamp warm.");
    assert_eq!(bridge.director_outline_entities(), &[crate_eid, lamp_eid]);

    // 3. Ordinary drags cannot paint a volume. Even in Area mode a draft needs saving.
    {
        let dir = harness.director_mut().unwrap();
        dir.flycam.local_pos = Vec3::new(16.0, 8.0, 26.0);
        dir.flycam.pitch_rad = -0.55;
    }
    for shape in [None, Some(true), Some(false)] {
        if let Some(cylinder) = shape {
            if !harness.director().unwrap().area_mode {
                click_control(&mut harness, &mut bridge, 275.0, 24.0);
            }
            if harness.director().unwrap().deixis.zone_shape_cylinder != cylinder {
                click_control(&mut harness, &mut bridge, 275.0, 60.0);
            }
        }
        harness.cursor_moved(Some(&mut bridge), 260.0, 260.0);
        harness.frame(&mut bridge, 1.0 / 60.0);
        harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
        harness.cursor_moved(Some(&mut bridge), 520.0, 420.0);
        harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
        harness.frame(&mut bridge, 1.0 / 60.0);
        let editor = &harness.director().unwrap().editor;
        assert_eq!(editor.zone.as_ref().map(|z| z.cylinder), shape);
        if shape.is_some() {
            save_note(&mut harness, &mut bridge, "Keep this area clear.");
        } else {
            assert!(!editor.visible());
            assert!(harness.runtime().director_focus.zones.is_empty());
        }
    }
    let [first, second] = harness.runtime().director_focus.zones.as_slice() else {
        panic!("both volume annotations should be saved");
    };
    assert!(first.cylinder && !second.cylinder);
    assert!(first.half_extents.x > 0.5);
    assert_ne!(first.name, second.name);
    click_control(&mut harness, &mut bridge, 204.0, 24.0);

    // 4. Focus the hovered surface without dropping an annotation.
    {
        let dir = harness.director_mut().unwrap();
        dir.flycam.local_pos = Vec3::new(16.0, 0.5, 25.0);
        dir.flycam.yaw_rad = 0.0;
        dir.flycam.pitch_rad = 0.0;
    }
    let start_z = harness.director().unwrap().flycam.local_pos.z;
    harness.cursor_moved(Some(&mut bridge), 400.0, 300.0);
    harness.frame(&mut bridge, 1.0 / 60.0);
    harness.key_event(Some(&mut bridge), KeyCode::KeyF, true);
    harness.key_event(Some(&mut bridge), KeyCode::KeyF, false);
    assert!(harness.director().unwrap().flycam.is_gliding());
    harness.frame(&mut bridge, 0.25);
    let glided_z = harness.director().unwrap().flycam.local_pos.z;
    assert!(
        glided_z < start_z - 1.0,
        "flycam should glide closer to crate (start_z={start_z}, glided_z={glided_z})"
    );
    harness.director_mut().unwrap().flycam.cancel_glide();

    // 5. Teleport is an explicit selection action, no longer a Ctrl+click.
    {
        let dir = harness.director_mut().unwrap();
        dir.flycam.local_pos = Vec3::new(24.0, 6.0, 24.0);
        dir.flycam.yaw_rad = 0.0;
        dir.flycam.pitch_rad = -0.65;
    }
    let enemy_before = harness
        .runtime()
        .world
        .get_component::<WorldTransform3d>(enemy_eid)
        .unwrap()
        .local_position;
    harness.cursor_moved(Some(&mut bridge), 400.0, 300.0);
    harness.frame(&mut bridge, 1.0 / 60.0);
    let player_before = harness
        .runtime()
        .world
        .get_component::<WorldTransform3d>(player_eid)
        .unwrap()
        .local_position;
    harness.modifiers_changed(Some(&mut bridge), false, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    harness.modifiers_changed(Some(&mut bridge), false, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert_eq!(
        harness
            .runtime()
            .world
            .get_component::<WorldTransform3d>(player_eid)
            .unwrap()
            .local_position,
        player_before
    );
    harness.director_mut().unwrap().editor.command = Some(EditorCommand::Teleport);
    harness.frame(&mut bridge, 1.0 / 60.0);
    let player_after = harness
        .runtime()
        .world
        .get_component::<WorldTransform3d>(player_eid)
        .unwrap()
        .local_position;
    let enemy_after = harness
        .runtime()
        .world
        .get_component::<WorldTransform3d>(enemy_eid)
        .unwrap()
        .local_position;
    assert_eq!(enemy_after, enemy_before, "enemy must not be teleported");
    assert!(
        (player_after.x - 24.0).abs() < 1.0 && player_after.z < 20.0,
        "player avatar should teleport onto clicked floor target, got {player_after:?}"
    );
    // Saved floor annotations retain spatial and NavMesh metadata.
    let pins_before = harness.runtime().director_focus.pins.len();
    harness.cursor_moved(Some(&mut bridge), 420.0, 310.0);
    harness.frame(&mut bridge, 1.0 / 60.0);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, true);
    harness.mouse_input(Some(&mut bridge), MouseButton::Left, false);
    save_note(&mut harness, &mut bridge, "Walkable landing.");
    let pins = &harness.runtime().director_focus.pins;
    assert_eq!(pins.len(), pins_before + 1);
    let floor_pin = &pins[pins_before];
    assert_eq!(floor_pin.entity, None);
    assert!(floor_pin.walkable);
    assert_eq!(floor_pin.nav_island, Some(0));

    // 6. `F2` toggle + `present_tuners` -> `ClientWindowApp` drawer sync -> `commit_tuners`
    //    preserving multi-field `combat_tuning.ron` without clobbering sibling fields (`DIR-6`, `AGT-4`).
    harness.key_event(Some(&mut bridge), KeyCode::F2, true);
    harness.key_event(Some(&mut bridge), KeyCode::F2, false);
    assert!(harness.director().unwrap().tuner.open);
    harness.key_event(Some(&mut bridge), KeyCode::F2, true);
    harness.key_event(Some(&mut bridge), KeyCode::F2, false);
    assert!(!harness.director().unwrap().tuner.open);

    let _ = parse_tool_json(harness.runtime_mut().handle_tool_with_bridge(
        "present_tuners",
        &json!({ "fields": ["combat_tuning.move_speed"] }),
        Some(&mut bridge),
    ));
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(harness.director().unwrap().tuner.open);
    assert_eq!(
        harness.director().unwrap().tuner.presented_fields,
        vec!["combat_tuning.move_speed".to_string()]
    );

    // Scrub `combat_tuning.move_speed` in the window's Director UI drawer, run 1 frame so it syncs
    // back to `runtime.tuner_drawer`, then run MCP `commit_tuners`.
    let mut scrubbed_drawer = harness.director().unwrap().tuner.clone();
    scrubbed_drawer
        .scrub_field(
            &mut harness.runtime_mut().world,
            "combat_tuning",
            None,
            "move_speed",
            json!(9.75),
        )
        .expect("scrub move_speed");
    harness.director_mut().unwrap().tuner = scrubbed_drawer;
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(harness.runtime().tuner_drawer.has_dirty());

    let commit_res = parse_tool_json(harness.runtime_mut().handle_tool_with_bridge(
        "commit_tuners",
        &json!({}),
        Some(&mut bridge),
    ));
    assert_eq!(commit_res["committed"].as_array().unwrap().len(), 1);
    let saved_tuning =
        std::fs::read_to_string(tmp.path().join("world/tuning/combat_tuning.ron")).unwrap();
    assert!(
        saved_tuning.contains("move_speed: 9.75"),
        "expected updated move_speed in:\n{saved_tuning}"
    );
    assert!(
        saved_tuning.contains("jump_impulse: 8.5") && saved_tuning.contains("recoil_kick: 1.2"),
        "commit_tuners MUST preserve sibling fields in multi-field .ron files, got:\n{saved_tuning}"
    );
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(!harness.director().unwrap().tuner.has_dirty());

    // 7. `observe_view` shares the window's live `RenderBridge` (never spawning `headless_render`)
    //    and populates `dir.agent_pip_texture` + `dir.show_agent_pip` (`DIR-7`)!
    let obs = harness.runtime_mut().handle_tool_with_bridge(
        "observe_view",
        &json!({ "pin": "@1", "annotated": true }),
        Some(&mut bridge),
    );
    assert!(matches!(obs, ToolOutcome::Ok { .. }));
    assert!(
        harness.runtime().headless_render.is_none(),
        "observe_view with live_bridge must reuse window RenderBridge without spawning headless_render"
    );
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(harness.director().unwrap().show_agent_pip);
    assert!(harness.director().unwrap().agent_pip_texture.is_some());

    // 8. Exit Director Mode with `Tab` -> clears outline (`DIR-2`, `DIR-3`).
    harness.key_event(Some(&mut bridge), KeyCode::Tab, true);
    harness.key_event(Some(&mut bridge), KeyCode::Tab, false);
    harness.frame(&mut bridge, 1.0 / 60.0);
    assert!(!harness.is_director_active());
    assert!(bridge.director_outline_entities().is_empty());
    assert!(harness.runtime().world.tick() > live_tick);

    // A fresh window must recover saved rules and notes without transient UI state.
    drop(harness);
    let mut runtime = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        manifest,
    )
    .unwrap();
    // Change spawn order so that the saved IDs no longer identify these objects.
    runtime.flush_deterministic_streaming_anchors();
    let new_crate = runtime
        .world_manager
        .prefabs
        .spawn_prefab(
            "test_crate",
            &mut runtime.world,
            &mut runtime.world_manager.lineage,
        )
        .unwrap();
    let mut restarted = DirectorWindowHarness::new(runtime);
    restarted.init(&mut bridge);
    restarted.key_event(Some(&mut bridge), KeyCode::Tab, true);
    restarted.frame(&mut bridge, 1.0 / 60.0);
    let pins = &restarted.runtime().director_focus.pins;
    assert_eq!(
        pins[0].entity,
        Some(new_crate.raw()),
        "resolve the crate by prefab"
    );
    assert_eq!(
        pins[1].entity, None,
        "the absent lamp must remain a spatial anchor"
    );
    let editor = &restarted.director().unwrap().editor;
    let note = editor
        .annotations
        .iter()
        .find(|a| a.id == crate_note_id)
        .expect("crate note after restart");
    assert_eq!(note.text, "Keep the crate near the entrance.");
    assert!(
        editor
            .annotations
            .iter()
            .any(|a| a.id == lamp_id && a.kind == AnnotationKind::Rule)
    );
}

#[test]
fn mcp_inspection_spatial_and_mutation_tools_verification() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_project_files(tmp.path());

    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest {
            world_seed: 202,
            sim_radius: 1,
            render_radius: 1,
            ..RuntimeManifest::default()
        },
    )
    .expect("runtime");
    rt.flush_deterministic_streaming_anchors();

    let crate_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("test_crate", &mut rt.world, &mut rt.world_manager.lineage)
        .unwrap();
    let lamp_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("visual_lamp", &mut rt.world, &mut rt.world_manager.lineage)
        .unwrap();

    // Spawn an enemy mover FIRST and a player mover (`Mover3d + Camera3d`) SECOND.
    let enemy_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("enemy_grunt_alpha"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            enemy_eid,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(26.0, 0.9, 26.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            enemy_eid,
            Mover3d {
                velocity: Vec3::new(0.0, 0.0, 0.0),
                ..Mover3d::default()
            },
        )
        .unwrap();

    let player_eid = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("hero_avatar"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 0.9, 16.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            Mover3d {
                velocity: Vec3::new(1.5, 0.0, -0.5),
                ..Mover3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            player_eid,
            Camera3d {
                active: true,
                priority: 5,
                ..Camera3d::default()
            },
        )
        .unwrap();

    let _ = rt.step_once();

    // Register `@1` on `test_crate` at `(16.0, 0.5, 16.0)`.
    let mut pin1 = mycelium_protocol::SpatialPin {
        asset_path: None,
        name: "@1".into(),
        chunk: ChunkCoord::ZERO,
        local_pos: Vec3::new(16.0, 0.5, 16.0),
        global_pos: None,
        normal: Vec3::Y,
        material: "default".into(),
        entity: Some(crate_eid.raw()),
        lineage: rt.resolve_lineage_info(rt.world.entities().get(crate_eid).unwrap().lineage),
        walkable: true,
        nav_island: None,
        world_aabb: None,
        components: None,
        thumbnail_path: None,
    };
    rt.enrich_spatial_pin(&mut pin1, 32.0);
    rt.director_focus.pins.push(pin1);

    // 1. `describe_schemas` includes `prefabs`, `regions`, and `tactical_steps` (`AGT-4`).
    let schemas = parse_tool_json(rt.handle_tool("describe_schemas", &json!({})));
    let prefab_slugs: Vec<&str> = schemas["prefabs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["slug"].as_str())
        .collect();
    assert!(prefab_slugs.contains(&"test_crate") && prefab_slugs.contains(&"visual_lamp"));
    assert_eq!(schemas["regions"][0]["slug"], "arena_yard");
    let steps_list = schemas["tactical_steps"].as_array().unwrap();
    assert_eq!(steps_list.len(), 9);
    assert!(steps_list.contains(&json!("move_to")) && steps_list.contains(&json!("assert")));

    // 2. `query_entities` with string `lineage`, substring `name`, and `near: { pin: "@1", radius }` (`AGT-5`).
    let by_lineage =
        parse_tool_json(rt.handle_tool("query_entities", &json!({ "lineage": "test_crate" })));
    assert_eq!(by_lineage["count"], 1);
    assert_eq!(by_lineage["entities"][0]["entity"], crate_eid.raw());

    let by_name_sub =
        parse_tool_json(rt.handle_tool("query_entities", &json!({ "name": "grunt" })));
    assert_eq!(by_name_sub["count"], 1);
    assert_eq!(by_name_sub["entities"][0]["entity"], enemy_eid.raw());

    let near_pin = parse_tool_json(rt.handle_tool(
        "query_entities",
        &json!({ "near": { "pin": "@1", "radius": 2.0 } }),
    ));
    assert_eq!(near_pin["count"], 1);
    assert_eq!(near_pin["entities"][0]["entity"], crate_eid.raw());

    // 3. `inspect_entity` returns `world_pose`, `velocity`, `world_aabb`, and `recent_trace` (`AGT-5`).
    let inspected_player =
        parse_tool_json(rt.handle_tool("inspect_entity", &json!({ "entity": player_eid.raw() })));
    assert!(inspected_player["world_pose"]["global_pos"].is_array());
    assert!(inspected_player["velocity"].is_array());
    assert!(inspected_player["world_aabb"]["min"].is_array());
    assert!(inspected_player["recent_trace"].is_array());

    // 4. `read_trace` filters by `kind: "component_mutated"` (`AGT-5`).
    let mut_trace = parse_tool_json(rt.handle_tool(
        "read_trace",
        &json!({ "kind": "component_mutated", "limit": 20 }),
    ));
    assert!(mut_trace["count"].as_u64().unwrap() >= 1);
    for entry in mut_trace["entries"].as_array().unwrap() {
        assert_eq!(entry["kind"], "component_mutated");
    }

    // 5. `pick_pixel` picks collider-less `visual_lamp` at `(12.0, 1.2, 16.0)` via `pick_pixel_with_world` (`REN-12`).
    let pick_res = parse_tool_json(rt.handle_tool(
        "pick_pixel",
        &json!({
            "x": 192,
            "y": 192,
            "width": 384,
            "height": 384,
            "eye": [12.0, 1.2, 20.0],
            "look_at": [12.0, 1.2, 16.0]
        }),
    ));
    assert_eq!(pick_res["picked"]["entity"], lamp_eid.raw());

    // 6. `spatial_query` batch `queries`, `line_of_sight`, `sweep_capsule`, and `target: fork_id` isolation (`AGT-6`).
    let batch_sq = parse_tool_json(rt.handle_tool(
        "spatial_query",
        &json!({
            "queries": [
                {
                    "kind": "line_of_sight",
                    "params": {
                        "from": [16.0, 0.5, 20.0],
                        "to": [16.0, 0.5, 12.0]
                    }
                },
                {
                    "kind": "line_of_sight",
                    "params": {
                        "from": [16.0, 3.0, 20.0],
                        "to": [16.0, 3.0, 12.0]
                    }
                },
                {
                    "kind": "sweep_capsule",
                    "params": {
                        "from": [16.0, 0.5, 20.0],
                        "to": [16.0, 0.5, 12.0],
                        "radius": 0.4
                    }
                }
            ]
        }),
    ));
    let sq_results = batch_sq["results"].as_array().unwrap();
    assert_eq!(sq_results.len(), 3);
    assert_eq!(sq_results[0]["clear"], false);
    assert_eq!(sq_results[0]["blocker"]["entity"], crate_eid.raw());
    assert_eq!(sq_results[1]["clear"], true);
    assert_eq!(sq_results[2]["hit"]["entity"], crate_eid.raw());

    // Fork the world, despawn `test_crate` ONLY on the fork, and verify `spatial_query(target: fork)` sees clear LOS
    // while `"live"` still sees `test_crate` blocking LOS!
    let fk = parse_tool_json(
        rt.handle_tool("fork_world", &json!({ "from": "live", "name": "los_fork" })),
    );
    assert_eq!(fk["fork_id"], "los_fork");
    let _ = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({ "target": "los_fork", "op": "despawn", "entity": crate_eid.raw() }),
    ));
    let fork_los = parse_tool_json(rt.handle_tool(
        "spatial_query",
        &json!({
            "target": "los_fork",
            "kind": "line_of_sight",
            "params": { "from": [16.0, 0.5, 20.0], "to": [16.0, 0.5, 12.0] }
        }),
    ));
    assert_eq!(fork_los["clear"], true);

    let live_los = parse_tool_json(rt.handle_tool(
        "spatial_query",
        &json!({
            "target": "live",
            "kind": "line_of_sight",
            "params": { "from": [16.0, 0.5, 20.0], "to": [16.0, 0.5, 12.0] }
        }),
    ));
    assert_eq!(live_los["clear"], false);

    // 7. `patch_world`: `teleport` default `"world_transform3d"`, `spawn` `prefab` on fork, `set_time_scale` (`AGT-6`).
    let tp = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({
            "op": "teleport",
            "entity": player_eid.raw(),
            "fields": { "local_position": [8.0, 0.9, 16.0] }
        }),
    ));
    assert_eq!(tp["component"], "world_transform3d");
    assert!(
        (rt.world
            .get_component::<WorldTransform3d>(player_eid)
            .unwrap()
            .local_position
            .x
            - 8.0)
            .abs()
            < 1e-4
    );

    let live_count_before = parse_tool_json(
        rt.handle_tool("query_entities", &json!({ "lineage": "test_crate" })),
    )["count"]
        .as_u64()
        .unwrap();
    let fork_prefab_spawn = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({
            "target": "los_fork",
            "op": "spawn",
            "prefab": "test_crate",
            "pos": [20.0, 0.5, 20.0]
        }),
    ));
    assert_eq!(fork_prefab_spawn["prefab"], "test_crate");
    let live_count_after = parse_tool_json(
        rt.handle_tool("query_entities", &json!({ "lineage": "test_crate" })),
    )["count"]
        .as_u64()
        .unwrap();
    assert_eq!(live_count_after, live_count_before);
    let fork_crates = parse_tool_json(rt.handle_tool(
        "query_entities",
        &json!({ "target": "los_fork", "lineage": "test_crate" }),
    ));
    assert_eq!(fork_crates["count"], 1);

    // A late request after disposal may never fall back to the live project.
    parse_tool_json(rt.handle_tool("dispose_fork", &json!({ "target": "los_fork" })));
    assert!(matches!(
        rt.handle_tool(
            "patch_world",
            &json!({
                "target": "los_fork", "op": "despawn", "entity": crate_eid.raw()
            })
        ),
        ToolOutcome::Error { .. }
    ));
    assert!(rt.world.entities().is_alive(crate_eid));

    let ts = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({ "op": "set_time_scale", "time_scale": 2.5 }),
    ));
    assert!((ts["time_scale"].as_f64().unwrap() - 2.5).abs() < 1e-4);
    assert!((rt.time_scale - 2.5).abs() < 1e-4);

    // 8. `run_sequence` selects `player_eid` (`Mover3d + Camera3d`, NOT `enemy_eid`), honors `sprint: true`,
    //    and attaches `"clip"` when `capture_clip: true` (`AGT-10`).
    let enemy_start = rt
        .world
        .get_component::<WorldTransform3d>(enemy_eid)
        .unwrap()
        .local_position;
    let seq = parse_tool_json(rt.handle_tool(
        "run_sequence",
        &json!({
            "capture_clip": true,
            "fps": 15,
            "steps": [
                {
                    "step": "move_to",
                    "to": { "kind": "pin", "name": "@1" },
                    "arrival_radius": 2.2,
                    "sprint": true,
                    "timeout_ticks": 180
                }
            ]
        }),
    ));
    assert_eq!(seq["completed"], true, "sprint move_to failed: {seq}");
    assert!(seq["clip"]["contact_sheet_png_path"].is_string());
    let player_end = rt
        .world
        .get_component::<WorldTransform3d>(player_eid)
        .unwrap()
        .local_position;
    let enemy_end = rt
        .world
        .get_component::<WorldTransform3d>(enemy_eid)
        .unwrap()
        .local_position;
    assert!(
        player_end.x > 13.0,
        "player avatar should sprint to @1, got {player_end:?}"
    );
    assert!(
        (enemy_end.x - enemy_start.x).abs() < 1e-4 && (enemy_end.z - enemy_start.z).abs() < 1e-4,
        "enemy mover must not be navigated by run_sequence (start={enemy_start:?}, end={enemy_end:?})"
    );
}

#[test]
fn fork_watchpoints_probes_sim_batch_tapes_media_and_cli_verification() {
    let tmp = tempfile::tempdir().unwrap();
    write_test_project_files(tmp.path());

    // 1. Multi-seed `sim_batch` + `run_probe` on a 3D `ProcGenStage` + `Mover3d` world,
    //    including `.mycelium/repros/*.tape.ron` generation on failing seed `13` (`AGT-11`)!
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest {
            world_seed: 10,
            tick_hz: 60,
            sim_radius: 1,
            render_radius: 1,
            ..RuntimeManifest::default()
        },
    )
    .expect("runtime");
    rt.flush_deterministic_streaming_anchors();
    spawn_sun_light(&mut rt);

    let original = rt.world.state_digest();
    let probe_ok = parse_tool_json(rt.handle_tool(
        "run_probe",
        &json!({ "probe": "arena_survival", "max_ticks": 40 }),
    ));
    assert_eq!(probe_ok["passed"], true, "run_probe failed: {probe_ok}");
    assert_eq!(
        rt.world.state_digest(),
        original,
        "probe must not advance the live scene"
    );

    let batch = parse_tool_json(rt.handle_tool(
        "sim_batch",
        &json!({
            "probe": "arena_survival",
            "seeds": [10, 12, 13, 14],
            "max_ticks": 40
        }),
    ));
    assert_eq!(batch["total_runs"], 4);
    assert_eq!(batch["passed"], 3);
    assert_eq!(batch["failed_seeds"], json!([13]));
    let repro_tapes = batch["repro_tapes"].as_array().unwrap();
    assert_eq!(repro_tapes.len(), 1);
    let repro_path = Path::new(repro_tapes[0].as_str().unwrap());
    assert!(
        repro_path.is_file(),
        "expected failing seed repro tape at {}",
        repro_path.display()
    );
    let parsed_repro =
        ReplayTape::from_ron_str(&std::fs::read_to_string(repro_path).unwrap()).unwrap();
    assert_eq!(parsed_repro.world_seed, 13);

    // 2. `fork_world("fresh_seed:...")` + `step_sim` watchpoints (`Changed`, `Eq`, `Lt`) + panic rollback (`AGT-9`).
    let fresh_fk = parse_tool_json(rt.handle_tool(
        "fork_world",
        &json!({ "from": "fresh_seed:555", "name": "fresh_555" }),
    ));
    assert_eq!(fresh_fk["tick"], 0);
    let fresh_probe = parse_tool_json(rt.handle_tool(
        "run_probe",
        &json!({ "target": "fresh_555", "probe": "arena_survival", "max_ticks": 40 }),
    ));
    assert_eq!(
        fresh_probe["passed"], true,
        "fresh_seed fork must have physics & NavMesh ready: {fresh_probe}"
    );

    parse_tool_json(rt.handle_tool("dispose_fork", &json!({ "target": "fresh_555" })));

    let actor_raw = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({
            "op": "spawn",
            "name": "watch_subject",
            "component": "integrity_state",
            "fields": { "hp": 100, "drain_per_tick": 5, "trigger_panic": false }
        }),
    ))["spawned"]
        .as_u64()
        .unwrap();

    // Watchpoint `Changed` halts on the very next tick (`hp: 100 -> 95`)!
    let _ = parse_tool_json(
        rt.handle_tool("fork_world", &json!({ "from": "live", "name": "wp_fork" })),
    );
    let wp_changed = parse_tool_json(rt.handle_tool(
        "step_sim",
        &json!({
            "target": "wp_fork",
            "ticks": 50,
            "watchpoints": [{
                "entity": actor_raw,
                "component": "integrity_state",
                "field": "hp",
                "op": "changed"
            }]
        }),
    ));
    assert_eq!(wp_changed["status"], "watchpoint_triggered");
    assert_eq!(wp_changed["ticks_run"], 1);
    assert_eq!(wp_changed["watchpoint"]["value"], 95);

    // Watchpoint `Eq` halts when `hp == 80` (3 more ticks: 95 -> 90 -> 85 -> 80)!
    let wp_eq = parse_tool_json(rt.handle_tool(
        "step_sim",
        &json!({
            "target": "wp_fork",
            "ticks": 50,
            "watchpoints": [{
                "entity": actor_raw,
                "component": "integrity_state",
                "field": "hp",
                "op": "eq",
                "value": 80
            }]
        }),
    ));
    assert_eq!(wp_eq["status"], "watchpoint_triggered");
    assert_eq!(wp_eq["ticks_run"], 3);
    assert_eq!(wp_eq["watchpoint"]["value"], 80);

    // Watchpoint `Lt` halts when `hp < 70` (80 -> 75 -> 70 -> 65: 3 ticks)!
    let wp_lt = parse_tool_json(rt.handle_tool(
        "step_sim",
        &json!({
            "target": "wp_fork",
            "ticks": 50,
            "watchpoints": [{
                "entity": actor_raw,
                "component": "integrity_state",
                "field": "hp",
                "op": "lt",
                "value": 70
            }]
        }),
    ));
    assert_eq!(wp_lt["status"], "watchpoint_triggered");
    assert_eq!(wp_lt["ticks_run"], 3);
    assert_eq!(wp_lt["watchpoint"]["value"], 65);

    // Injected system panic halts cleanly and rolls back the panicking tick!
    let tick_before_panic = wp_lt["tick"].as_u64().unwrap();
    let _ = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({
            "target": "wp_fork",
            "op": "set_component",
            "entity": actor_raw,
            "component": "integrity_state",
            "fields": { "trigger_panic": true }
        }),
    ));
    let panic_res =
        parse_tool_json(rt.handle_tool("step_sim", &json!({ "target": "wp_fork", "ticks": 10 })));
    assert_eq!(panic_res["status"], "panicked");
    assert_eq!(panic_res["system"], "arena_sim_system");
    assert_eq!(panic_res["tick"], tick_before_panic);
    parse_tool_json(rt.handle_tool("dispose_fork", &json!({ "target": "wp_fork" })));

    // 3. `save_tape(from: "@clip_1")` + `replay_tape(verify_digests: true)` + `fork_world(from: "clip:@clip_1")`
    //    + CLI `run_cli_replay_tapes` on a real 3D `ProcGenStage` + `Mover3d` physics world (`AGT-12`, `PROJ-2`)!
    let tape_dir = tempfile::tempdir().unwrap();
    write_test_project_files(tape_dir.path());

    fn mover_tape_spawn_sys(ctx: &mut SystemCtx<'_>) {
        if ctx.tick() == 1 {
            ctx.spawn()
                .with(WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(16.0, 1.2, 24.0),
                    ..WorldTransform3d::default()
                })
                .with(Mover3d {
                    radius: 0.4,
                    half_height: 0.5,
                    ..Mover3d::default()
                });
        }
    }
    static TAPE_COMPONENTS: &[mycelium_api::ComponentBinding] =
        &[mycelium_api::ComponentBinding::of::<IntegrityState>()];
    static TAPE_TUNERS: &[mycelium_api::schema::SchemaDescriptor] =
        &[<CombatTuning as Tune>::SCHEMA];
    static TAPE_SYSTEMS: &[SystemDescriptor] = &[
        SystemDescriptor::new("mover_tape_spawn_sys", mover_tape_spawn_sys)
            .in_phase(SystemPhase::PreSim),
        SystemDescriptor::new("arena_sim_system", arena_sim_system),
    ];
    static TAPE_PROCGEN: &[ProcGenDescriptor] = &[ProcGenDescriptor {
        slug: "flat_arena",
        priority: 0,
        generate: flat_arena_stage,
    }];
    static TAPE_VTABLE: mycelium_api::LogicVTable = mycelium_api::LogicVTable {
        header: mycelium_api::LogicModuleHeader::current(),
        components: TAPE_COMPONENTS,
        events: &[],
        tuners: TAPE_TUNERS,
        intents: &[],
        systems: TAPE_SYSTEMS,
        procgen_stages: TAPE_PROCGEN,
        procedural_models: None,
        probes: &[],
    };

    let mut tape_rt = EngineRuntime::with_manifest(
        &TAPE_VTABLE,
        SimRole::Standalone,
        tape_dir.path().to_path_buf(),
        RuntimeManifest {
            world_seed: 404,
            tick_hz: 60,
            sim_radius: 1,
            render_radius: 1,
            ..RuntimeManifest::default()
        },
    )
    .unwrap();

    let mut digest_at_12 = String::new();
    let mut digest_at_35 = String::new();
    for t in 1..=45u64 {
        tape_rt.set_player_action(
            0,
            "move_forward",
            (5..=32).contains(&t),
            if (5..=32).contains(&t) { 1.0 } else { 0.0 },
        );
        tape_rt.set_player_aim(0, (t as f32) * 0.01, -0.05);
        let _ = tape_rt.step_once();
        if tape_rt.world.tick() == 12 {
            digest_at_12 = tape_rt.world.state_digest().to_hex();
        }
        if tape_rt.world.tick() == 35 {
            digest_at_35 = tape_rt.world.state_digest().to_hex();
        }
    }

    tape_rt.director_focus.clips.push(RewindClipBookmark {
        name: "@clip_1".into(),
        start_tick: 12,
        end_tick: 35,
    });

    let live_digest = tape_rt.world.state_digest();
    let clip_fork = parse_tool_json(tape_rt.handle_tool(
        "fork_world",
        &json!({ "from": "clip:@clip_1", "name": "from_clip_1" }),
    ));
    assert_eq!(clip_fork["tick"], 12);
    assert_eq!(clip_fork["blake3_digest"], digest_at_12);
    parse_tool_json(
        tape_rt.handle_tool("step_sim", &json!({ "target": "from_clip_1", "ticks": 2 })),
    );
    parse_tool_json(tape_rt.handle_tool("dispose_fork", &json!({ "target": "from_clip_1" })));
    assert_eq!(tape_rt.world.state_digest(), live_digest);

    let saved_clip_tape = parse_tool_json(tape_rt.handle_tool(
        "save_tape",
        &json!({ "from": "@clip_1", "path": "tapes/mover3d_clip.tape.ron" }),
    ));
    assert_eq!(saved_clip_tape["total_ticks"], 35);
    assert_eq!(saved_clip_tape["checkpoints"], 2);

    // Review must stop at the end of the saved clip, even with enough elapsed time
    // to run past the live tick. The live world and recording are untouched.
    tape_rt
        .review_tape("tapes/mover3d_clip.tape.ron", 12, 35)
        .unwrap();
    assert_eq!(tape_rt.viewed_world().state_digest().to_hex(), digest_at_12);
    for _ in 0..60 {
        tape_rt.advance_review(1.0 / 60.0).unwrap();
    }
    assert_eq!(tape_rt.viewed_world().state_digest().to_hex(), digest_at_35);
    assert_eq!(tape_rt.world.state_digest(), live_digest);
    tape_rt.inspect_history(None).unwrap();
    assert_eq!(tape_rt.viewed_world().state_digest(), live_digest);

    let replayed_clip = parse_tool_json(tape_rt.handle_tool(
        "replay_tape",
        &json!({ "path": "tapes/mover3d_clip.tape.ron", "verify_digests": true }),
    ));
    assert_eq!(replayed_clip["ticks_replayed"], 35);
    assert_eq!(replayed_clip["checkpoints_verified"], 2);
    assert_eq!(replayed_clip["final_blake3_digest"], digest_at_35);

    let cli_verified =
        run_cli_replay_tapes(&TAPE_VTABLE, tape_dir.path(), Some("mover3d")).expect("CLI replay");
    assert_eq!(cli_verified, 1);

    // 4. `observe_view` (`orbit`, `turntable_4`, `ortho_top_map`, `before_after`),
    //    `audit_region` (`visual_health` + `render_status` + CLI `run_cli_audit`),
    //    and `capture_clip` (custom `width`/`height` + `sequence` + WAV + `AudioTelemetry` + optional `.mp4`).
    if RenderBridge::new_headless(128, 128, 32.0).is_err() {
        eprintln!("skipping GPU observe_view/audit_region/capture_clip checks: no wgpu adapter");
        return;
    }

    let crate_eid = rt
        .world_manager
        .prefabs
        .spawn_prefab("test_crate", &mut rt.world, &mut rt.world_manager.lineage)
        .unwrap();
    let bot = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("clip_player"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            bot,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(10.0, 0.9, 16.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world.insert_component(bot, Mover3d::default()).unwrap();
    rt.world
        .insert_component(
            bot,
            Camera3d {
                active: true,
                priority: 10,
                ..Camera3d::default()
            },
        )
        .unwrap();

    let emitter = rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("hum_emitter"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    rt.world
        .insert_component(
            emitter,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(15.0, 1.0, 16.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            emitter,
            AudioEmitter3d {
                clip: AssetId(77),
                volume: 0.6,
                range: 25.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    rt.director_focus.pins.push(mycelium_protocol::SpatialPin {
        asset_path: None,
        name: "@1".into(),
        chunk: ChunkCoord::ZERO,
        local_pos: Vec3::new(16.0, 0.5, 16.0),
        global_pos: Some([16.0, 0.5, 16.0]),
        normal: Vec3::Y,
        material: "default".into(),
        entity: Some(crate_eid.raw()),
        lineage: rt.resolve_lineage_info(rt.world.entities().get(crate_eid).unwrap().lineage),
        walkable: true,
        nav_island: Some(0),
        world_aabb: None,
        components: None,
        thumbnail_path: None,
    });
    rt.director_focus
        .zones
        .push(mycelium_protocol::SpatialZone {
            name: "@zone_1".into(),
            center_chunk: ChunkCoord::ZERO,
            center_local: Vec3::new(16.0, 1.0, 16.0),
            half_extents: Vec3::new(6.0, 3.0, 6.0),
            cylinder: false,
        });

    let obs_orbit = parse_tool_json(rt.handle_tool(
        "observe_view",
        &json!({
            "width": 256,
            "height": 256,
            "orbit": { "pin": "@1", "distance": 6.0, "yaw": 45.0, "pitch": 25.0 },
            "channels": ["rgb", "annotated"]
        }),
    ));
    assert_eq!(obs_orbit["width"], 256);
    assert_eq!(obs_orbit["height"], 256);

    let obs_tt = parse_tool_json(rt.handle_tool(
        "observe_view",
        &json!({ "pin": "@1", "preset": "turntable_4", "width": 256, "height": 256 }),
    ));
    assert_eq!(obs_tt["width"], 256);

    let obs_ortho = parse_tool_json(rt.handle_tool(
        "observe_view",
        &json!({ "pin": "@1", "preset": "ortho_top_map", "width": 256, "height": 256 }),
    ));
    assert_eq!(obs_ortho["width"], 256);

    // Move `test_crate` slightly and render `before_after` -> 3-panel diff sheet (`width == 3 * 200 = 600`)!
    let _ = rt.handle_tool(
        "observe_view",
        &json!({ "pin": "@1", "width": 200, "height": 150 }),
    );
    let _ = rt.handle_tool(
        "patch_world",
        &json!({
            "op": "teleport",
            "entity": crate_eid.raw(),
            "fields": { "local_position": [17.0, 0.5, 16.0] }
        }),
    );
    let obs_ba = parse_tool_json(rt.handle_tool(
        "observe_view",
        &json!({ "pin": "@1", "preset": "before_after", "width": 200, "height": 150, "annotated": true }),
    ));
    assert_eq!(obs_ba["width"], 600);
    assert_eq!(obs_ba["height"], 150);

    // `audit_region` with sphere `bounds` returns `visual_health` + `render_status`!
    let audit = parse_tool_json(rt.handle_tool(
        "audit_region",
        &json!({
            "bounds": { "center": [16.0, 0.5, 16.0], "radius": 8.0 }
        }),
    ));
    assert_eq!(audit["passed"], true, "audit failed: {audit}");
    assert!(audit["visual_health"]["mean_luminance"].as_f64().unwrap() > 0.02);
    assert!(audit["visual_health"]["triangle_count"].as_u64().unwrap() > 0);
    assert!(audit["render_status"]["drawn_triangles"].as_u64().unwrap() > 0);

    // CLI `run_cli_audit` with `--region arena_yard` also passes cleanly!
    let cli_audit = run_cli_audit(
        &mut rt,
        &[
            "--audit".to_string(),
            "--region".to_string(),
            "arena_yard".to_string(),
        ],
    )
    .expect("CLI audit");
    assert_eq!(cli_audit["passed"], true);

    // `capture_clip` with custom `width`/`height` + `camera` + tactical `sequence`!
    let clip = parse_tool_json(rt.handle_tool(
        "capture_clip",
        &json!({
            "width": 320,
            "height": 180,
            "fps": 15,
            "include_audio": true,
            "camera": {
                "orbit": { "pin": "@1", "distance": 7.0, "yaw": 30.0, "pitch": 20.0 }
            },
            "sequence": [
                {
                    "step": "move_to",
                    "to": { "kind": "pin", "name": "@1" },
                    "arrival_radius": 2.5,
                    "sprint": true,
                    "timeout_ticks": 120
                },
                {
                    "step": "wait_ticks",
                    "ticks": 4
                }
            ]
        }),
    ));
    assert!(clip["frames_captured"].as_u64().unwrap() >= 2);
    let sheet_path = Path::new(clip["contact_sheet_png_path"].as_str().unwrap());
    let wav_path = Path::new(clip["wav_path"].as_str().unwrap());
    assert!(sheet_path.is_file());
    assert!(wav_path.is_file());
    let (sheet_w, _sheet_h) = read_png_dimensions(sheet_path);
    assert_eq!(sheet_w, 320 * 4);
    assert_eq!(clip["audio_telemetry"]["sample_rate_hz"], 48_000);
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        let mp4 = clip["mp4_path"]
            .as_str()
            .expect("expected mp4_path when ffmpeg is installed");
        assert!(Path::new(mp4).is_file());
    }
}

#[test]
fn control_poll_with_bridge_routes_shader_diagnostics_and_build_errors() {
    use std::net::TcpListener;

    let Ok(mut bridge) = RenderBridge::new_headless(128, 128, 32.0) else {
        eprintln!("skipping control_poll_with_bridge GPU test: no wgpu adapter");
        return;
    };

    let tmp = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest::default(),
    )
    .unwrap();
    rt.configure_render_bridge(&mut bridge);

    // Push an invalid WGSL shader via `apply_dev_content_files` + `reload_changed_files` + `sync_chunks_to_render_bridge`
    // and verify `shader_diagnostics` captures the structured WGSL compile error!
    use base64::Engine as _;
    let bad_wgsl =
        "fn material_surface(s: MaterialSurface) -> MaterialSurface { let broken = ; return s; }";
    let _ = rt.apply_dev_content_files(vec![mycelium_protocol::ContentFile {
        path: "shaders/broken.wgsl".into(),
        bytes_base64: Some(base64::engine::general_purpose::STANDARD.encode(bad_wgsl.as_bytes())),
    }]);
    let _ = rt.reload_changed_files(&["shaders/broken.wgsl".to_string()]);
    rt.sync_chunks_to_render_bridge(&mut bridge).unwrap();
    assert_eq!(rt.shader_diagnostics.len(), 1);
    assert_eq!(
        rt.shader_diagnostics[0].file.as_deref(),
        Some("shaders/broken.wgsl")
    );

    // Verify `poll_control_with_bridge` over a real loopback WebSocket forwards the WGSL `GameMessage::Diagnostic`
    // and handles `HostMessage::BuildDiagnostics`!
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        // Receive Hello
        let _hello = ws.read().unwrap();
        ws.send(tungstenite::Message::Text(
            serde_json::to_string(&HostMessage::BuildDiagnostics { error_count: 4 })
                .unwrap()
                .into(),
        ))
        .unwrap();
        // Read forwarded WGSL diagnostic
        let msg = ws.read().unwrap();
        let txt = msg.into_text().unwrap();
        serde_json::from_str::<GameMessage>(txt.as_str()).unwrap()
    });

    let client = mycelium_engine::control::ControlClient::connect_native(
        &format!("ws://{addr}"),
        None,
        "standalone",
        "DiagTest",
    )
    .unwrap();

    // Give the WS thread a brief moment to deliver `BuildDiagnostics`
    for _ in 0..40 {
        let _ = rt.poll_control_with_bridge(&client, Some(&mut bridge));
        if rt.host_compile_errors == 4 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rt.host_compile_errors, 4);
    let received_diag = server_thread.join().unwrap();
    assert!(
        matches!(received_diag, GameMessage::Diagnostic(ref d) if d.file.as_deref() == Some("shaders/broken.wgsl")),
        "expected forwarded WGSL GameMessage::Diagnostic, got {received_diag:?}"
    );
}
