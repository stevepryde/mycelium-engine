//! A recorded state and a fix review are observations, never restores of live play.
#![cfg(feature = "dev")]

use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::ToolOutcome;
use serde_json::json;

fn mark_input(ctx: &mut SystemCtx<'_>) {
    if ctx.action_held(0, "mark") {
        let yaw = ctx.player_aim(0).yaw;
        let cursor = ctx.cursor_position() / ctx.viewport_size();
        let frame_time = ctx.frame_time_ms();
        ctx.spawn().with(WorldTransform3d {
            local_position: Vec3::new(yaw + cursor.x, cursor.y, frame_time),
            ..Default::default()
        });
    }
}

export_game!(
    components: [],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("mark_input", mark_input)],
    procgen: [],
    probes: [],
);

#[test]
fn review_survives_history_reset_and_leaves_live_inputs_and_world_intact() {
    let project = tempfile::tempdir().unwrap();
    let mut rt =
        EngineRuntime::new(logic_vtable(), SimRole::Standalone, project.path().into()).unwrap();
    rt.set_player_action(0, "mark", true, 1.);
    let mut recorded = Vec::new();
    for tick in 1..=14 {
        let t = tick as f32;
        rt.world.set_viewport_size(Vec2::new(700. + t, 500. - t));
        rt.world.set_cursor_position(Vec2::new(200. + t, t * 30.));
        rt.world.set_frame_time_ms(8. + t);
        rt.set_player_aim(0, t * 0.1, 0.);
        rt.step_once();
        recorded.push(rt.world.state_digest());
    }
    assert!(matches!(
        rt.handle_tool("save_tape", &json!({"path":"clip.tape.ron", "from":"live"})),
        ToolOutcome::Ok { .. }
    ));
    rt.set_player_action(0, "mark", false, 0.);
    rt.step_once();
    rt.inspect_history(Some(4)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), recorded[3]);

    std::fs::write(project.path().join("engine.ron"), "(title: \"Updated\")").unwrap();
    assert!(rt.reload_changed_files(&["engine.ron".into()]).is_empty());
    assert!(!rt.is_inspecting_history());
    assert!(rt.inspect_history(Some(4)).is_err());

    let live = rt.world.state_digest();
    let controls = rt.world.capture_action_frame(rt.world.tick());
    rt.review_tape("clip.tape.ron", 4, 11).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), recorded[3]);
    rt.advance_review(1. / 60.).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), recorded[4]);
    rt.advance_review(1.).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), recorded[10]);
    assert_eq!(rt.world.state_digest(), live);
    assert_eq!(rt.world.capture_action_frame(rt.world.tick()), controls);
    rt.inspect_history(None).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), live);
    rt.step_once();
    assert_eq!(rt.world.entities().live_count(), 14);
}

#[test]
fn seeking_across_chunk_eviction_restores_only_the_preview_geometry() {
    let project = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        project.path().into(),
        RuntimeManifest {
            tick_hz: 10,
            ..Default::default()
        },
    )
    .unwrap();
    let chunk = ChunkCoord::new(7, 0, 13);
    rt.world_manager.queue_chunk(chunk);
    rt.world_manager.flush_all_pending_for_tests(&mut rt.world);
    for _ in 0..5 {
        rt.step_once();
    }
    rt.world_manager.evict_chunk(chunk, &mut rt.world);
    for _ in 0..5 {
        rt.step_once();
    }
    rt.inspect_history(Some(3)).unwrap();
    assert!(
        rt.viewed_manager()
            .physics
            .static_chunks
            .contains_key(&chunk)
    );
    assert!(!rt.world_manager.physics.static_chunks.contains_key(&chunk));
    rt.inspect_history(Some(7)).unwrap();
    assert!(
        !rt.viewed_manager()
            .physics
            .static_chunks
            .contains_key(&chunk)
    );
    rt.inspect_history(None).unwrap();
    assert!(!rt.world_manager.physics.static_chunks.contains_key(&chunk));
}

#[test]
fn replay_crosses_edits_between_regular_checkpoints_including_partial_patches() {
    let project = tempfile::tempdir().unwrap();
    let mut rt =
        EngineRuntime::new(logic_vtable(), SimRole::Standalone, project.path().into()).unwrap();
    for _ in 0..11 {
        rt.step_once();
    }
    let before = rt.world.state_digest();
    rt.world.set_cursor_position(Vec2::new(123., 456.));
    rt.step_once();
    assert!(matches!(
        rt.handle_tool("patch_world", &json!({"op":"spawn","name":"first"})),
        ToolOutcome::Ok { .. }
    ));
    let controls = rt.world.capture_action_frame(rt.world.tick());
    rt.world.set_cursor_position(Vec2::ZERO);
    rt.step_once();
    let after_spawn = rt.world.state_digest();
    rt.step_once();
    assert!(matches!(
        rt.handle_tool(
            "patch_world",
            &json!({"op":"spawn","name":"second","component":"missing","fields":{}})
        ),
        ToolOutcome::Error { .. }
    ));
    rt.step_once();
    let after_error = rt.world.state_digest();
    rt.step_once();

    rt.inspect_history(Some(11)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), before);
    rt.inspect_history(Some(12)).unwrap();
    assert_eq!(rt.viewed_world().capture_action_frame(12), controls);
    rt.inspect_history(Some(13)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), after_spawn);
    rt.inspect_history(Some(15)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), after_error);
}

#[test]
fn tactical_ticks_leave_a_seekable_range_when_regular_recording_continues() {
    let project = tempfile::tempdir().unwrap();
    let mut rt =
        EngineRuntime::new(logic_vtable(), SimRole::Standalone, project.path().into()).unwrap();
    rt.set_player_action(0, "mark", true, 1.);
    rt.step_once();
    assert!(matches!(
        rt.handle_tool(
            "run_sequence",
            &json!({"steps":[{"step":"wait_ticks","ticks":3}]})
        ),
        ToolOutcome::Ok { .. }
    ));
    let after_sequence = rt.world.state_digest();
    assert_eq!(rt.world.tick(), 4);
    rt.step_once();
    let following = rt.world.state_digest();
    rt.step_once();

    for tick in rt.rewind.earliest_tick().unwrap()..4 {
        rt.inspect_history(Some(tick)).unwrap();
    }
    rt.inspect_history(Some(4)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), after_sequence);
    rt.inspect_history(Some(5)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), following);
}

#[test]
fn frequent_world_changes_keep_a_full_minute_seekable() {
    let project = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        project.path().into(),
        RuntimeManifest {
            tick_hz: 3,
            ..Default::default()
        },
    )
    .unwrap();
    rt.step_once();
    rt.checkpoint_director_edit();
    let start = rt.world.state_digest();
    for _ in 0..180 {
        rt.step_once();
        rt.checkpoint_director_edit();
    }
    rt.inspect_history(Some(1)).unwrap();
    assert_eq!(rt.viewed_world().state_digest(), start);
    assert!(rt.inspect_history(Some(0)).is_err());
}
