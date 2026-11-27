//! Snapshot and restore (issue #12; WORLD-14).

mod common;

use common::{int, only, source};
use mycelium_core::{Contact2d, EntityId, EntityInfo, MemorySource, Target, Value, World};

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

const COUNTER: (&str, &str) = ("counter.component.ron", "(fields: (n: (type: Int)))");
const POKE: (&str, &str) = ("poke.event.ron", "()");
const ADDER: (&str, &str) = (
    "adder.behaviour.nybl",
    "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n += 1\n    return me\n}\n",
);
const ADDER_PREFAB: (&str, &str) = ("adder.prefab.ron", "(behaviours: [\"adder\"])");

fn poke(world: &mut World) {
    world.send("poke", Target::Broadcast, &[]).unwrap();
    world.step();
}

/// WORLD-14: a world's own snapshot restores into that world, whatever
/// state its content is in. Here a prefab attaches a behaviour whose script
/// has never loaded. The entity does not carry it until it loads.
#[test]
fn a_world_restores_its_own_snapshot_while_a_behaviour_has_not_loaded() {
    let broken = (
        "adder.behaviour.nybl",
        "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n +=\n",
    );
    let mut world = World::new(1);
    assert!(!world.load_project(&source(&[COUNTER, POKE, broken, ADDER_PREFAB])));
    let adder = world.spawn("adder", None).unwrap();
    world.step();
    world.drain_diagnostics();

    world.restore(&world.snapshot()).unwrap();
    assert_eq!(world.behaviours(adder), [] as [String; 0]);

    // The script is mended: the entity built from the prefab runs it.
    let mended = source(&[COUNTER, POKE, ADDER, ADDER_PREFAB]);
    let report = world.reload(&mended, &["adder.behaviour.nybl".to_string()]);
    assert_eq!(report.failed, []);
    assert_eq!(world.behaviours(adder), ["adder"]);
    poke(&mut world);
    assert_eq!(int(&world, adder, "counter", "n"), 1);
    world.restore(&world.snapshot()).unwrap();
    assert_eq!(world.drain_diagnostics(), []);
}

/// WORLD-14: deleting content never leaves a world that cannot restore its
/// own snapshot. A prefab and its behaviour deleted under a live entity
/// stay loaded; a behaviour that goes is taken off the entities that still
/// had it; a scene change that is waiting keeps its prefab.
#[test]
fn a_world_restores_its_own_snapshot_after_content_is_deleted() {
    let menu = ("menu.prefab.ron", "(components: (counter: (n: 9)))");
    let asker = (
        "usher.behaviour.nybl",
        "pub fn on_poke(me, event) {\n    load_scene(\"menu\")\n    return me\n}\n",
    );
    let usher = ("usher.prefab.ron", "(behaviours: [\"usher\"])");
    let all = [COUNTER, POKE, ADDER, ADDER_PREFAB, menu, asker, usher];
    let mut world = World::new(1);
    assert!(world.load_project(&source(&all)));
    let adder = world.spawn("adder", None).unwrap();
    world.spawn("usher", None).unwrap();
    let with_adder = world.snapshot();

    // The prefab and its behaviour go while the entity lives.
    let files = source(&[COUNTER, POKE, menu, asker, usher]);
    let gone = ["adder.prefab.ron", "adder.behaviour.nybl"].map(str::to_string);
    world.reload(&files, &gone);
    world.restore(&world.snapshot()).unwrap();

    // The prefab stops attaching the behaviour and the entity loses it. An
    // older snapshot brings the entity back as it was, carrying it; then
    // the behaviour's file goes, with no prefab left to keep it.
    let bare = files
        .clone()
        .with("adder.prefab.ron", "()")
        .with(ADDER.0, ADDER.1);
    world.reload(&bare, &gone);
    assert_eq!(world.behaviours(adder), [] as [String; 0]);
    world.restore(&with_adder).unwrap();
    assert_eq!(world.behaviours(adder), ["adder"]);
    let bare = files.clone().with("adder.prefab.ron", "()");
    let report = world.reload(&bare, &["adder.behaviour.nybl".to_string()]);
    assert_eq!(report.failed, []);
    assert!(!world.definitions().behaviours.contains_key("adder"));
    world.restore(&world.snapshot()).unwrap();

    // A handler asks for a scene whose prefab file then goes, before the
    // step that loads it.
    poke(&mut world);
    let without_menu = source(&[COUNTER, POKE, asker, usher]).with("adder.prefab.ron", "()");
    world.reload(&without_menu, &["menu.prefab.ron".to_string()]);
    world.restore(&world.snapshot()).unwrap();
    world.drain_diagnostics();
    world.step();
    assert_eq!(world.scene_name(), Some("menu"));
    assert_eq!(world.drain_diagnostics(), []);
}

/// A snapshot whose entities do not hold together is refused, and the
/// world carries on as it was: a scene, parent or child that is not in the
/// snapshot, a parent and child that disagree, parents that form a cycle,
/// a root with a parent.
#[test]
fn a_snapshot_that_does_not_hold_together_is_refused() {
    let mut world = game(7, &source(GAME));
    world.step();
    let [first, second, _] = drifters(&world)[..] else {
        panic!("the pond holds three drifters");
    };
    let scene = world.scene().unwrap();
    let root = world.root();
    let before = world.snapshot();
    let json = |id: EntityId| serde_json::json!(id.0);
    type Edit<'a> = Box<dyn Fn(&mut serde_json::Value) + 'a>;
    // An entity of the snapshot, by id.
    fn entity(snapshot: &mut serde_json::Value, id: EntityId) -> &mut serde_json::Value {
        snapshot["entities"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entity| entity["id"] == id.0)
            .unwrap()
    }
    let cases: [(&str, Edit); 7] = [
        ("scene", Box::new(|s| s["scene"] = serde_json::json!(4000))),
        (
            "parent",
            Box::new(|s| entity(s, first)["parent"] = serde_json::json!(4000)),
        ),
        (
            "child",
            Box::new(|s| entity(s, first)["children"] = serde_json::json!([4000])),
        ),
        // The second drifter claims the first, whose parent is the scene.
        (
            "child",
            Box::new(|s| entity(s, second)["children"] = serde_json::json!([first.0])),
        ),
        // The scene no longer lists the first drifter.
        (
            "child",
            Box::new(|s| {
                let children = entity(s, scene)["children"].as_array_mut().unwrap();
                children.retain(|child| *child != first.0);
            }),
        ),
        // The first two drifters are each other's parent, and say so.
        (
            "cycle",
            Box::new(|s| {
                let children = entity(s, scene)["children"].as_array_mut().unwrap();
                children.retain(|child| *child != first.0 && *child != second.0);
                entity(s, first)["parent"] = json(second);
                entity(s, first)["children"] = serde_json::json!([second.0]);
                entity(s, second)["parent"] = json(first);
                entity(s, second)["children"] = serde_json::json!([first.0]);
            }),
        ),
        (
            "root",
            Box::new(|s| {
                entity(s, root)["parent"] = json(first);
                entity(s, first)["children"] = serde_json::json!([root.0]);
            }),
        ),
    ];
    for (index, (reason, edit)) in cases.iter().enumerate() {
        let mut snapshot: serde_json::Value = serde_json::from_str(&before).unwrap();
        edit(&mut snapshot);
        let refusal = world.restore(&snapshot.to_string()).unwrap_err();
        assert!(
            refusal.contains(reason),
            "case {index}: `{refusal}` should mention `{reason}`"
        );
        assert_eq!(world.snapshot(), before, "case {index}");
    }
}

/// Issue #52: keyed child origins round-trip through snapshots as string steps
/// (alongside numeric index steps for unkeyed siblings) and continue matching
/// on hot reload after restore; empty key steps in corrupted snapshots are refused.
#[test]
fn keyed_origins_round_trip_through_snapshot_and_survive_reload() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "plaza")"#),
        (
            "actor.component.ron",
            r#"(fields: (talks: (type: Int), role: (type: Str, default: "guest")))"#,
        ),
        (
            "plaza.prefab.ron",
            r#"(
                children: [
                    (name: "deco", components: (actor: (role: "prop"))),
                    (key: "ada", name: "Ada", components: (actor: (role: "keeper"))),
                    (key: "ben", name: "Ben", components: (actor: (role: "courier"))),
                ],
            )"#,
        ),
    ]);
    let mut original = game(1, &files);
    let scene = original.scene().unwrap();
    let deco = original.child_named(scene, "deco").unwrap();
    let ada = original.child_named(scene, "Ada").unwrap();
    let ben = original.child_named(scene, "Ben").unwrap();
    original
        .set_field(ada, "actor", "talks", Value::Int(5))
        .unwrap();
    original
        .set_field(ben, "actor", "talks", Value::Int(9))
        .unwrap();

    let snapshot = original.snapshot();
    // Verify serialized origin paths stay JSON-compatible: numeric for unkeyed,
    // string for keyed.
    let parsed: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    let origin_path = |id: EntityId| {
        parsed["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == id.0)
            .unwrap()["origin"]["path"]
            .clone()
    };
    assert_eq!(origin_path(deco), serde_json::json!([0]));
    assert_eq!(origin_path(ada), serde_json::json!(["ada"]));
    assert_eq!(origin_path(ben), serde_json::json!(["ben"]));

    // Restore into a fresh world, then remove the decoration and reorder Ben
    // before Ada via hot reload.
    let mut restored = game(99, &files);
    restored.restore(&snapshot).unwrap();
    let edited = files.with(
        "plaza.prefab.ron",
        r#"(
            children: [
                (key: "ben", name: "Ben", components: (actor: (role: "head courier"))),
                (key: "ada", name: "Ada", components: (actor: (role: "head keeper"))),
            ],
        )"#,
    );
    let report = restored.reload(&edited, &["plaza.prefab.ron".to_string()]);
    assert_eq!(report.failed, []);
    restored.step();

    assert!(!restored.contains(deco));
    assert_eq!(restored.child_named(scene, "Ada"), Some(ada));
    assert_eq!(restored.child_named(scene, "Ben"), Some(ben));
    assert_eq!(int(&restored, ada, "actor", "talks"), 5);
    assert_eq!(int(&restored, ben, "actor", "talks"), 9);
    assert_eq!(
        restored.field(ada, "actor", "role"),
        Some(&Value::Str("head keeper".into()))
    );
    assert_eq!(
        restored.field(ben, "actor", "role"),
        Some(&Value::Str("head courier".into()))
    );

    // A corrupted snapshot with an empty string key in origin.path is refused.
    let mut bad = parsed;
    for entity in bad["entities"].as_array_mut().unwrap() {
        if entity["id"] == ada.0 {
            entity["origin"]["path"] = serde_json::json!([""]);
        }
    }
    let err = restored.restore(&bad.to_string()).unwrap_err();
    assert!(err.contains("empty key"), "{err}");
}

/// Issue #49: current post-movement 2D contacts persist across snapshot and
/// restore, while older snapshots without a `contacts` field still restore
/// cleanly.
#[test]
fn current_contacts_survive_snapshot_and_restore() {
    let files = source(&[
        (
            "floor.prefab.ron",
            r#"(components: (transform: (position: (0.0, 100.0)), collider: (size: (200.0, 16.0))))"#,
        ),
        (
            "courier.prefab.ron",
            r#"(components: (transform: (position: (0.0, 80.0)), motion: (velocity: (0.0, 300.0)), collider: (size: (16.0, 24.0))))"#,
        ),
    ]);
    let mut original = game(1, &files);
    let floor = original.spawn("floor", None).unwrap();
    let courier = original.spawn("courier", None).unwrap();
    original.step();

    let expected_courier = vec![Contact2d {
        other: floor,
        normal: (0.0, -1.0),
        trigger: false,
    }];
    let expected_floor = vec![Contact2d {
        other: courier,
        normal: (0.0, 1.0),
        trigger: false,
    }];
    assert_eq!(original.contacts(courier), expected_courier.as_slice());
    assert_eq!(original.contacts(floor), expected_floor.as_slice());

    let snap = original.snapshot();
    let mut restored = game(99, &files);
    restored.restore(&snap).unwrap();

    assert_eq!(restored.contacts(courier), expected_courier.as_slice());
    assert_eq!(restored.contacts(floor), expected_floor.as_slice());
    assert_eq!(
        restored.eval(&format!("contacts({})", courier.0)).unwrap().value,
        original.eval(&format!("contacts({})", courier.0)).unwrap().value
    );
    assert_eq!(restored.snapshot(), snap);

    // Backwards compatibility: a snapshot omitting `contacts` restores cleanly.
    let mut legacy: serde_json::Value = serde_json::from_str(&snap).unwrap();
    legacy.as_object_mut().unwrap().remove("contacts");
    let mut from_legacy = game(42, &files);
    from_legacy.restore(&legacy.to_string()).unwrap();
    assert_eq!(from_legacy.contacts(courier), &[]);
}
