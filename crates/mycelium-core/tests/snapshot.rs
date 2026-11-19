//! Snapshot and restore (issue #12; WORLD-14).

mod common;

use common::{int, only, source};
use mycelium_core::{EntityId, EntityInfo, MemorySource, Target, Value, World};

/// A game whose every step depends on state a snapshot must carry: drifters
/// move by random amounts, count the events they are sent, follow an input
/// action, spawn on a press and ask for a scene change.
const GAME: &[(&str, &str)] = &[
    (
        "game.ron",
        r#"(root: "session", start_scene: "pond", actions: (fire: ["Space"]))"#,
    ),
    (
        "drifter.component.ron",
        r#"(fields: (
            nudges: (type: Int),
            pressed: (type: Int),
            held: (type: Bool),
            colour: (type: Str, default: "grey"),
            friend: (type: Entity),
            path: (type: List(Vec2)),
        ))"#,
    ),
    ("tally.component.ron", "(fields: (farewells: (type: Int)))"),
    ("nudge.event.ron", "(payload: (amount: (type: Int)))"),
    ("leave.event.ron", "()"),
    (
        "drifter.behaviour.nybl",
        r#"components("transform", "drifter")

pub fn on_tick(me, event) {
    me.transform.position.x += random_range(-1.0, 1.0)
    me.transform.position.y += random()
    me.drifter.held = action_held("fire")
    if tick() % 4 == 0 {
        let path = me.drifter.path
        path.push(me.transform.position)
        me.drifter.path = path
    }
    return me
}

pub fn on_nudge(me, event) {
    me.drifter.nudges += event.amount
    return me
}

pub fn on_action_pressed(me, event) {
    me.drifter.pressed += 1
    me.drifter.friend = spawn("drifter", {"drifter": {"colour": "spawned"}})
    return me
}

pub fn on_leave(me, event) {
    load_scene("shore")
    return me
}

pub fn on_removed(me, event) {
    set(root(), "tally", "farewells", get(root(), "tally").farewells + 1)
    return me
}
"#,
    ),
    (
        "drifter.prefab.ron",
        r#"(components: (drifter: (colour: "green")), behaviours: ["drifter"])"#,
    ),
    ("session.prefab.ron", "(components: (tally: ()))"),
    (
        "pond.prefab.ron",
        r#"(children: [(prefab: "drifter"), (prefab: "drifter"), (prefab: "drifter")])"#,
    ),
    ("shore.prefab.ron", r#"(children: [(prefab: "drifter")])"#),
];

fn game(seed: u64, files: &MemorySource) -> World {
    let mut world = World::new(seed);
    assert!(world.load_project(files), "the game should load cleanly");
    assert_eq!(world.drain_diagnostics(), []);
    world
}

/// Everything the read API shows of a world.
fn describe(world: &World) -> (u64, Option<EntityId>, Option<String>, Vec<EntityInfo>) {
    (
        world.tick(),
        world.scene(),
        world.scene_name().map(str::to_string),
        world
            .entities()
            .map(|id| world.entity_info(id).unwrap())
            .collect(),
    )
}

fn drifters(world: &World) -> Vec<EntityId> {
    world.entities_with(&["drifter"]).collect()
}

/// Issue #12: restoring a snapshot and stepping gives the same world as
/// stepping the original, down to the random draws, the queued events,
/// input, a removal in progress and what each entity was built from.
#[test]
fn a_restored_world_steps_exactly_as_the_original() {
    let files = source(GAME);
    let mut original = game(7, &files);
    for _ in 0..5 {
        original.step();
    }
    let [first, second, third] = drifters(&original)[..] else {
        panic!("the pond holds three drifters");
    };

    // Left waiting at the step boundary: an event from outside, a press, a
    // removal, and a field the game changed away from its prefab's value.
    original
        .send("nudge", Target::Entity(first), &[("amount", Value::Int(7))])
        .unwrap();
    original.set_action("fire", true, 1.0);
    assert!(original.remove(third));
    original
        .set_field(second, "drifter", "colour", Value::Str("painted".into()))
        .unwrap();

    let snapshot = original.snapshot();
    // A different seed and a different past: all of it must be replaced.
    let mut restored = game(1234, &files);
    for _ in 0..2 {
        restored.step();
    }
    restored.restore(&snapshot).unwrap();
    // A world that only shares the content and the inputs, to show that
    // the comparison below notices a different random stream.
    let mut stranger = game(8, &files);
    for _ in 0..5 {
        stranger.step();
    }

    original.step();
    restored.step();
    stranger.step();

    // The queued nudge and the press arrived in the restored world, once.
    assert_eq!(int(&restored, first, "drifter", "nudges"), 7);
    assert_eq!(int(&restored, first, "drifter", "pressed"), 1);
    assert_eq!(
        restored.field(first, "drifter", "held"),
        Some(&Value::Bool(true))
    );
    // The removal finished, and its `removed` handler ran.
    assert!(!restored.contains(third));
    assert_eq!(int(&restored, restored.root(), "tally", "farewells"), 1);
    assert_ne!(
        original.field(first, "transform", "position"),
        stranger.field(first, "transform", "position"),
        "the test game should depend on the random stream"
    );
    // The action is still held as far as the restored world knows, so
    // setting it held again is no new press.
    original.set_action("fire", true, 1.0);
    restored.set_action("fire", true, 1.0);
    original.step();
    restored.step();
    assert_eq!(int(&restored, first, "drifter", "pressed"), 1);

    for step in 0..30 {
        if step == 10 {
            // A handler asks for a scene change, which replaces the pond.
            original.send("leave", Target::Entity(first), &[]).unwrap();
            restored.send("leave", Target::Entity(first), &[]).unwrap();
        }
        original.step();
        restored.step();
        assert_eq!(
            describe(&original),
            describe(&restored),
            "after step {step}"
        );
    }
    assert_eq!(restored.scene_name(), Some("shore"));
    assert_eq!(restored.drain_diagnostics(), original.drain_diagnostics());
    // Every bit of state agrees, and so does the next random draw.
    assert_eq!(original.snapshot(), restored.snapshot());
    assert_eq!(original.random(), restored.random());
}

/// A scene change a handler asked for waits for the next step; a snapshot
/// taken while it waits carries it.
#[test]
fn a_pending_scene_change_survives_a_restore() {
    let files = source(GAME);
    let mut original = game(3, &files);
    let first = drifters(&original)[0];
    original.send("leave", Target::Entity(first), &[]).unwrap();
    original.step();
    assert_eq!(original.scene_name(), Some("pond"));

    let mut restored = game(3, &files);
    restored.restore(&original.snapshot()).unwrap();
    restored.step();

    assert_eq!(restored.scene_name(), Some("shore"));
    assert_eq!(drifters(&restored).len(), 1);
}

/// WORLD-13 across a restore: what each entity was built from is in the
/// snapshot, so an edit to its prefab still reaches a restored entity,
/// field by field.
#[test]
fn a_restored_entity_still_follows_its_prefab() {
    let mut files = source(GAME);
    let mut original = game(1, &files);
    let [first, second, _] = drifters(&original)[..] else {
        panic!("the pond holds three drifters");
    };
    original
        .set_field(second, "drifter", "colour", Value::Str("painted".into()))
        .unwrap();

    let mut restored = game(1, &files);
    restored.restore(&original.snapshot()).unwrap();
    files = files.with(
        "drifter.prefab.ron",
        r#"(components: (drifter: (colour: "blue")), behaviours: ["drifter"])"#,
    );
    let report = restored.reload(&files, &["drifter.prefab.ron".to_string()]);
    assert_eq!(report.failed, []);

    // The untouched field follows the prefab; the one the game changed
    // stays.
    assert_eq!(
        restored.field(first, "drifter", "colour"),
        Some(&Value::Str("blue".into()))
    );
    assert_eq!(
        restored.field(second, "drifter", "colour"),
        Some(&Value::Str("painted".into()))
    );
}

/// The game with one file replaced.
fn edited(path: &str, content: &str) -> MemorySource {
    source(GAME).with(path, content)
}

/// A snapshot that no longer fits the loaded definitions is refused with
/// the reason, and the world it was offered to carries on as if it never
/// had been.
#[test]
fn a_snapshot_that_no_longer_fits_is_refused_and_changes_nothing() {
    let mut original = game(7, &source(GAME));
    let first = drifters(&original)[0];
    original
        .send("nudge", Target::Entity(first), &[("amount", Value::Int(2))])
        .unwrap();
    let snapshot = original.snapshot();

    let drifter = |fields: &str| {
        format!(
            "(fields: ({fields}, pressed: (type: Int), held: (type: Bool), colour: (type: Str), friend: (type: Entity), path: (type: List(Vec2))))"
        )
    };
    let cases: [(MemorySource, &[&str]); 5] = [
        // A field's type changed under the values the snapshot holds.
        (
            edited("drifter.component.ron", &drifter("nudges: (type: Str)")),
            &["drifter.nudges", "Str"],
        ),
        // A field was renamed: the snapshot has one the component lacks.
        (
            edited("drifter.component.ron", &drifter("bumps: (type: Int)")),
            &["drifter", "nudges"],
        ),
        // A queued event's payload changed.
        (
            edited(
                "nudge.event.ron",
                "(payload: (amount: (type: Float), by: (type: Entity)))",
            ),
            &["nudge", "by"],
        ),
        // An action the snapshot may hold is gone, with the handler of its
        // event left in place.
        (
            edited("game.ron", r#"(root: "session", start_scene: "pond")"#).with(
                "drifter.behaviour.nybl",
                "components(\"transform\", \"drifter\")\n",
            ),
            &["fire"],
        ),
        // A behaviour the entities carry is not loaded.
        (
            edited("drifter.prefab.ron", "()").with("drifter.behaviour.nybl", "let broken ="),
            &["behaviour", "drifter"],
        ),
    ];
    original.set_action("fire", true, 1.0);
    let with_action = original.snapshot();

    for (index, (files, reason)) in cases.into_iter().enumerate() {
        let load = || {
            let mut world = World::new(5);
            world.load_project(&files);
            world.drain_diagnostics();
            for _ in 0..3 {
                world.step();
            }
            world
        };
        // Two worlds alike in every way; one is offered the snapshot.
        let (mut offered, mut twin) = (load(), load());
        let snapshot = if index == 3 { &with_action } else { &snapshot };

        let refusal = offered.restore(snapshot).unwrap_err();

        for word in reason {
            assert!(
                refusal.contains(word),
                "case {index}: `{refusal}` should mention `{word}`"
            );
        }
        for _ in 0..3 {
            offered.step();
            twin.step();
        }
        assert_eq!(describe(&offered), describe(&twin), "case {index}");
        assert_eq!(offered.random(), twin.random(), "case {index}");
    }
}

/// Text that is not a snapshot is refused like any other that does not
/// fit.
#[test]
fn text_that_is_not_a_snapshot_is_refused() {
    let mut world = game(1, &source(GAME));
    let before = describe(&world);

    assert!(world.restore("{\"entities\": 3}").is_err());
    assert!(world.restore("not json").is_err());

    assert_eq!(describe(&world), before);
    assert_eq!(only(&world, "tally"), world.root());
}
