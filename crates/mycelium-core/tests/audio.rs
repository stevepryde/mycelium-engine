//! Engine-level audio components (`audio_listener`, `audio_source3d`),
//! ephemeral `SoundCue` queue, and Nybl `play_sound` / `play_sound_at` host
//! functions (issue #18).

mod common;

use common::{load_clean, source, world_in};
use mycelium_core::{Role, SoundCue, Update, Value, World};

#[test]
fn audio_listener_and_source3d_defaults_snapshot_and_replication() {
    let mut world = load_clean(&[(
        "room.prefab.ron",
        r#"(
            children: [
                (name: "ear", components: (transform3d: (), audio_listener: ())),
                (name: "torch", components: (transform3d: (position: (4.0, 1.0, -2.0)), audio_source3d: ())),
            ],
        )"#,
    )]);
    world.load_scene("room").unwrap();

    let ear = world.singleton("ear").unwrap();
    let torch = world.singleton("torch").unwrap();

    // audio_listener defaults
    assert_eq!(world.field(ear, "audio_listener", "active"), Some(&Value::Bool(true)));
    assert_eq!(world.field(ear, "audio_listener", "volume"), Some(&Value::Float(1.0)));
    assert_eq!(world.field(ear, "audio_listener", "muted"), Some(&Value::Bool(false)));
    assert_eq!(world.field(ear, "audio_listener", "paused"), Some(&Value::Bool(false)));

    // audio_source3d defaults
    assert_eq!(
        world.field(torch, "audio_source3d", "clip"),
        Some(&Value::Str(String::new()))
    );
    assert_eq!(world.field(torch, "audio_source3d", "volume"), Some(&Value::Float(1.0)));
    assert_eq!(world.field(torch, "audio_source3d", "range"), Some(&Value::Float(16.0)));
    assert_eq!(world.field(torch, "audio_source3d", "looping"), Some(&Value::Bool(true)));
    assert_eq!(world.field(torch, "audio_source3d", "playing"), Some(&Value::Bool(true)));

    // Both components are replicated.
    assert!(world.definitions().components["audio_listener"].replicated);
    assert!(world.definitions().components["audio_source3d"].replicated);

    // Mutate fields, snapshot/restore, and verify persistence.
    world.set_field(ear, "audio_listener", "volume", Value::Float(0.75)).unwrap();
    world.set_field(ear, "audio_listener", "muted", Value::Bool(true)).unwrap();
    world
        .set_field(
            torch,
            "audio_source3d",
            "clip",
            Value::Str("audio/torch.wav".into()),
        )
        .unwrap();
    world.set_field(torch, "audio_source3d", "range", Value::Float(24.0)).unwrap();

    let saved = world.snapshot();
    world.set_field(ear, "audio_listener", "muted", Value::Bool(false)).unwrap();
    world.set_field(torch, "audio_source3d", "range", Value::Float(1.0)).unwrap();
    world.restore(&saved).unwrap();

    assert_eq!(world.field(ear, "audio_listener", "volume"), Some(&Value::Float(0.75)));
    assert_eq!(world.field(ear, "audio_listener", "muted"), Some(&Value::Bool(true)));
    assert_eq!(
        world.field(torch, "audio_source3d", "clip"),
        Some(&Value::Str("audio/torch.wav".into()))
    );
    assert_eq!(world.field(torch, "audio_source3d", "range"), Some(&Value::Float(24.0)));

    // Verify replication to a client world carries both audio components.
    let files = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        (
            "room.prefab.ron",
            r#"(
                children: [
                    (name: "ear", components: (transform3d: (), audio_listener: (volume: 0.6))),
                    (name: "torch", components: (transform3d: (), audio_source3d: (clip: "audio/fire.wav", range: 12.0))),
                ],
            )"#,
        ),
    ]);
    let mut server = world_in(Role::Server, &files);
    let mut client = world_in(Role::Client, &files);
    let Update::Snapshot(bytes) = server.replicate() else {
        panic!("expected initial snapshot");
    };
    client.apply_snapshot(&bytes).unwrap();
    let client_ear = client.singleton("ear").unwrap();
    let client_torch = client.singleton("torch").unwrap();
    assert_eq!(
        client.field(client_ear, "audio_listener", "volume"),
        Some(&Value::Float(0.6))
    );
    assert_eq!(
        client.field(client_torch, "audio_source3d", "clip"),
        Some(&Value::Str("audio/fire.wav".into()))
    );
    assert_eq!(
        client.field(client_torch, "audio_source3d", "range"),
        Some(&Value::Float(12.0))
    );
}

#[test]
fn active_audio_listener_selection_and_camera3d_fallback() {
    let mut world = load_clean(&[(
        "stage.prefab.ron",
        r#"(
            children: [
                (name: "cam", components: (transform3d: (), camera3d: ())),
                (
                    name: "rig",
                    children: [
                        (name: "ear_a", components: (transform3d: (), audio_listener: ())),
                    ],
                ),
                (name: "ear_b", components: (transform3d: (), audio_listener: ())),
            ],
        )"#,
    )]);
    world.load_scene("stage").unwrap();

    let cam = world.singleton("cam").unwrap();
    let rig = world.singleton("rig").unwrap();
    let ear_a = world.singleton("ear_a").unwrap();
    let ear_b = world.singleton("ear_b").unwrap();

    // Lowest live enabled entity with active audio_listener wins.
    assert_eq!(world.active_audio_listener(), Some(ear_a));

    // Deactivating ear_a switches to ear_b.
    world.set_field(ear_a, "audio_listener", "active", Value::Bool(false)).unwrap();
    assert_eq!(world.active_audio_listener(), Some(ear_b));

    // Re-activating ear_a, then disabling its ancestor rig skips ear_a.
    world.set_field(ear_a, "audio_listener", "active", Value::Bool(true)).unwrap();
    assert_eq!(world.active_audio_listener(), Some(ear_a));
    world.set_enabled(rig, false).unwrap();
    assert_eq!(world.active_audio_listener(), Some(ear_b));

    // Disabling ear_b falls back to active_camera3d().
    world.set_enabled(ear_b, false).unwrap();
    assert_eq!(world.active_audio_listener(), Some(cam));

    // Removing the camera yields None.
    assert!(world.remove(cam));
    assert_eq!(world.active_audio_listener(), None);
}

#[test]
fn audio_components_survive_hot_reload() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "cave")"#),
        (
            "cave.prefab.ron",
            r#"(
                children: [
                    (name: "bed", components: (audio_source3d: (clip: "audio/old.wav", range: 0.0, volume: 0.5))),
                ],
            )"#,
        ),
    ]);
    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    let bed = world.singleton("bed").unwrap();
    assert_eq!(
        world.field(bed, "audio_source3d", "clip"),
        Some(&Value::Str("audio/old.wav".into()))
    );

    let updated = files.with(
        "cave.prefab.ron",
        r#"(
            children: [
                (name: "bed", components: (audio_source3d: (clip: "audio/new.wav", range: 0.0, volume: 0.8))),
            ],
        )"#,
    );
    let report = world.reload(&updated, &["cave.prefab.ron".to_string()]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(
        world.field(bed, "audio_source3d", "clip"),
        Some(&Value::Str("audio/new.wav".into()))
    );
    assert_eq!(
        world.field(bed, "audio_source3d", "volume"),
        Some(&Value::Float(0.8))
    );
}

#[test]
fn nybl_play_sound_and_play_sound_at_queue_drain_and_run_headless() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "stage")"#),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (name: "auth_sfx", behaviours: ["auth_sfx"]),
                    (name: "pres_sfx", behaviours: ["pres_sfx"]),
                ],
            )"#,
        ),
        (
            "auth_sfx.behaviour.nybl",
            r#"
pub fn on_tick(me, event) {
    play_sound("audio/ui.wav", 0.75)
    play_sound_at("audio/step.wav", vec3(1.0, 2.0, -3.0), 12.0, 0.5)
    return me
}
"#,
        ),
        (
            "pres_sfx.behaviour.nybl",
            r#"side("presentation")
pub fn on_tick(me, event) {
    play_sound("audio/chime.wav", 0.4)
    return me
}
"#,
        ),
    ]);

    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    // Headless World::step executes silently with zero audio hardware dependency.
    world.step();
    assert_eq!(world.drain_diagnostics(), []);

    let cues = world.drain_sound_cues();
    assert_eq!(
        cues,
        vec![
            SoundCue {
                clip: "audio/ui.wav".to_string(),
                position: None,
                range: 0.0,
                volume: 0.75,
            },
            SoundCue {
                clip: "audio/step.wav".to_string(),
                position: Some((1.0, 2.0, -3.0)),
                range: 12.0,
                volume: 0.5,
            },
            SoundCue {
                clip: "audio/chime.wav".to_string(),
                position: None,
                range: 0.0,
                volume: 0.4,
            },
        ]
    );
    // Draining again yields empty.
    assert!(world.drain_sound_cues().is_empty());

    // Presentation behaviour can also queue cues on a client role.
    let mut server = world_in(Role::Server, &files);
    let mut client = world_in(Role::Client, &files);
    let Update::Snapshot(bytes) = server.replicate() else {
        panic!("expected snapshot");
    };
    client.apply_snapshot(&bytes).unwrap();
    client.step();
    assert_eq!(client.drain_diagnostics(), []);
    assert_eq!(client.role(), Role::Client);
    assert_eq!(
        client.drain_sound_cues(),
        vec![SoundCue {
            clip: "audio/chime.wav".to_string(),
            position: None,
            range: 0.0,
            volume: 0.4,
        }]
    );
}

#[test]
fn sound_cues_are_ephemeral_and_cleared_on_restore_and_load_scene() {
    let mut world = load_clean(&[
        ("scene_a.prefab.ron", "()"),
        ("scene_b.prefab.ron", "()"),
    ]);
    world.load_scene("scene_a").unwrap();

    world.push_sound_cue(SoundCue {
        clip: "audio/boom.wav".to_string(),
        position: None,
        range: 0.0,
        volume: 1.0,
    });
    // Snapshot must not serialize sound cues.
    let snapshot = world.snapshot();
    assert!(!snapshot.contains("boom.wav"), "snapshot must omit ephemeral sound cues: {snapshot}");

    // Restoring clears pending cues so stale cues never replay.
    world.push_sound_cue(SoundCue {
        clip: "audio/stale.wav".to_string(),
        position: None,
        range: 0.0,
        volume: 1.0,
    });
    world.restore(&snapshot).unwrap();
    assert!(world.drain_sound_cues().is_empty());

    // Loading a new scene clears pending cues.
    world.push_sound_cue(SoundCue {
        clip: "audio/old_scene.wav".to_string(),
        position: Some((1.0, 0.0, 0.0)),
        range: 8.0,
        volume: 0.9,
    });
    world.load_scene("scene_b").unwrap();
    assert!(world.drain_sound_cues().is_empty());
}

#[test]
fn play_sound_argument_validation_and_disallowed_in_ask() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "stage")"#),
        (
            "noisy.ask.ron",
            r#"(params: (), answer: (type: Bool, default: false))"#,
        ),
        (
            "noisy_at.ask.ron",
            r#"(params: (), answer: (type: Bool, default: false))"#,
        ),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (name: "answerer", behaviours: ["answerer"]),
                    (name: "asker", behaviours: ["asker"]),
                ],
            )"#,
        ),
        (
            "answerer.behaviour.nybl",
            r#"
pub fn answer_noisy(me, params) {
    play_sound("audio/bad.wav", 1.0)
    return true
}

pub fn answer_noisy_at(me, params) {
    play_sound_at("audio/bad.wav", vec3(1.0, 0.0, 0.0), 10.0, 1.0)
    return true
}
"#,
        ),
        (
            "asker.behaviour.nybl",
            r#"
pub fn on_tick(me, event) {
    let target = singleton("answerer")
    let _ = ask(target, "noisy")
    let _ = ask(target, "noisy_at")
    return me
}
"#,
        ),
    ]);

    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    // Calling play_sound or play_sound_at inside answer_<ask> fails cleanly and queues no cue.
    world.step();
    let diags = world.drain_diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("play_sound") && d.message.contains("answering an ask")),
        "expected play_sound ask-refusal diagnostic, got {diags:?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("play_sound_at") && d.message.contains("answering an ask")),
        "expected play_sound_at ask-refusal diagnostic, got {diags:?}"
    );
    assert!(world.drain_sound_cues().is_empty());

    // Negative volume, non-positive range, non-finite numbers, and Vec2 position are rejected.
    assert!(world.eval(r#"play_sound("a.wav", -0.1)"#).is_err());
    assert!(world.eval(r#"play_sound("a.wav", 0.0 / 0.0)"#).is_err());
    assert!(world.eval(r#"play_sound_at("a.wav", vec3(0, 0, 0), 0.0, 1.0)"#).is_err());
    assert!(world.eval(r#"play_sound_at("a.wav", vec3(0, 0, 0), -5.0, 1.0)"#).is_err());
    assert!(world.eval(r#"play_sound_at("a.wav", vec3(0, 0, 0), 10.0, -1.0)"#).is_err());
    assert!(world.eval(r#"play_sound_at("a.wav", vec2(1, 2), 10.0, 1.0)"#).is_err());
    assert!(world.drain_sound_cues().is_empty());
}

#[test]
fn sound_cues_do_not_accumulate_unbounded_across_headless_steps() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "stage")"#),
        (
            "stage.prefab.ron",
            r#"(children: [(name: "tick_sfx", behaviours: ["tick_sfx"])])"#,
        ),
        (
            "tick_sfx.behaviour.nybl",
            r#"
pub fn on_tick(me, event) {
    play_sound("audio/ping.wav", 0.5)
    return me
}
"#,
        ),
    ]);
    let mut world = World::new(1);
    assert!(world.load_project(&files));
    for _ in 0..200 {
        world.step();
    }
    let cues = world.drain_sound_cues();
    assert_eq!(cues.len(), 1, "only the most recent step's cues should remain");
}
