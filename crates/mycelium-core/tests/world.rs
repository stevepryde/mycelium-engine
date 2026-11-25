//! Entities, components, hierarchy and content validation (issues #2, #3).

mod common;

use common::{load, load_clean};
use mycelium_core::{DiagnosticKind, EntityId, FileKind, Value, World};
use sgl_core::math::Vec3;

const HEALTH: (&str, &str) = (
    "actors/health.component.ron",
    r#"(
    description: "Hit points.",
    fields: (
        hp: (type: Int, default: 10),
        regen: (type: Float),
        tags: (type: List(Str)),
    ),
)"#,
);

/// WORLD-1, issue #2: a component value that does not match its
/// declaration is rejected with file and line.
#[test]
fn a_prefab_value_of_the_wrong_type_is_rejected_with_file_and_line() {
    let prefab = r#"// An actor.
(
    components: (
        health: (
            regen: 0.5,
            hp: "ten",
        ),
    ),
)"#;
    let (world, diagnostics) = load(&[HEALTH, ("actors/actor.prefab.ron", prefab)]);

    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(report.kind, DiagnosticKind::Content);
    assert_eq!(report.file, "actors/actor.prefab.ron");
    assert_eq!(report.line, Some(6));
    assert!(report.message.contains("Int"), "{}", report.message);
    // Nothing of the rejected file is in use.
    assert!(!world.definitions().prefabs.contains_key("actor"));
}

/// WORLD-1: the declaration itself is validated, each problem at its line.
#[test]
fn a_bad_declaration_is_rejected_with_file_and_line() {
    let cases = [
        // A default that is not of the declared type.
        (
            "(\n    fields: (\n        hp: (type: Int, default: 1.5),\n    ),\n)",
            3,
        ),
        // A type that does not exist.
        (
            "(\n    fields: (\n        hp: (type: Integer),\n    ),\n)",
            3,
        ),
        // A field of the declaration that does not exist.
        ("(\n    fields: (),\n    defaults: (),\n)", 3),
        // RON that does not parse: the list on line 2 is never closed.
        ("(\n    fields: [,\n)", 2),
    ];
    for (content, line) in cases {
        let (world, diagnostics) = load(&[("health.component.ron", content)]);
        let [report] = diagnostics.as_slice() else {
            panic!("expected one report for {content:?}, got {diagnostics:?}");
        };
        assert_eq!(
            (report.kind, report.file.as_str(), report.line),
            (DiagnosticKind::Content, "health.component.ron", Some(line)),
            "{content:?}: {}",
            report.message
        );
        assert!(!world.definitions().components.contains_key("health"));
    }
}

/// WORLD-1: a value set from Rust is validated the same way.
#[test]
fn a_value_set_from_rust_is_checked_against_the_declaration() {
    let mut world = load_clean(&[HEALTH]);
    let id = world.create_entity(None).unwrap();
    world.insert_component(id, "health").unwrap();
    assert_eq!(world.field(id, "health", "hp"), Some(&Value::Int(10)));

    assert!(
        world
            .set_field(id, "health", "hp", Value::Str("ten".into()))
            .is_err()
    );
    assert!(
        world
            .set_field(id, "health", "hp", Value::Float(1.5))
            .is_err()
    );
    assert!(
        world
            .set_field(id, "health", "regen", Value::Float(f64::NAN))
            .is_err()
    );
    assert!(
        world
            .set_field(id, "health", "tags", Value::List(vec![Value::Int(1)]))
            .is_err()
    );
    assert!(
        world
            .set_field(id, "health", "mana", Value::Int(1))
            .is_err()
    );
    assert_eq!(world.field(id, "health", "hp"), Some(&Value::Int(10)));

    world.set_field(id, "health", "hp", Value::Int(3)).unwrap();
    // An integer is accepted where a float is declared, and stored as one.
    world
        .set_field(id, "health", "regen", Value::Int(2))
        .unwrap();
    assert_eq!(world.field(id, "health", "hp"), Some(&Value::Int(3)));
    assert_eq!(world.field(id, "health", "regen"), Some(&Value::Float(2.0)));
}

const FAMILY: &[(&str, &str)] = &[
    (
        "family.prefab.ron",
        r#"(
    components: (transform: (position: (100.0, 50.0))),
    children: [
        (
            components: (transform: (position: (10.0, 0.0))),
            children: [
                (components: (transform: (position: (0.0, 5.0)))),
            ],
        ),
        (components: (transform: ())),
    ],
)"#,
    ),
    ("loner.prefab.ron", "(components: (transform: ()))"),
];

/// WORLD-2, issue #2: removing a parent removes its children.
#[test]
fn removing_a_parent_removes_its_children() {
    let mut world = load_clean(FAMILY);
    let parent = world.spawn("family", None).unwrap();
    let loner = world.spawn("loner", None).unwrap();
    let children = world.children(parent).to_vec();
    assert_eq!(children.len(), 2);
    let grandchild = world.children(children[0])[0];

    assert!(world.remove(children[0]));
    world.step();
    // The removed child took its own child with it, and nothing else.
    assert!(!world.contains(children[0]));
    assert!(!world.contains(grandchild));
    assert_eq!(world.children(parent), [children[1]]);

    assert!(world.remove(parent));
    world.step();
    let left: Vec<EntityId> = world.entities().collect();
    assert_eq!(left, [world.root(), loner]);
}

/// WORLD-2, issue #2: a child's transform is relative to its parent.
#[test]
fn a_child_transform_is_relative_to_its_parent() {
    let mut world = load_clean(FAMILY);
    let parent = world.spawn("family", None).unwrap();
    let child = world.children(parent)[0];
    let grandchild = world.children(child)[0];

    // Unrotated: positions add up down the chain.
    let place = world.world_transform(grandchild);
    assert_eq!((place.position.x, place.position.y), (110.0, 55.0));
    // The child's own transform is untouched by its parent's.
    assert_eq!(world.transform(child).unwrap().position.x, 10.0);

    // Turn the parent a quarter turn anticlockwise and double its size:
    // the child's offset of (10, 0) becomes (0, 20).
    let quarter = std::f64::consts::FRAC_PI_2;
    world
        .set_field(parent, "transform", "rotation", Value::Float(quarter))
        .unwrap();
    world
        .set_field(parent, "transform", "scale", Value::Vec2(2.0, 2.0))
        .unwrap();
    let place = world.world_transform(child);
    assert!((place.position.x - 100.0).abs() < 1e-3, "{place:?}");
    assert!((place.position.y - 70.0).abs() < 1e-3, "{place:?}");
    assert!((place.rotation - quarter as f32).abs() < 1e-6);
    assert_eq!((place.scale.x, place.scale.y), (2.0, 2.0));
}

#[test]
fn a_scripted_3d_move_survives_restore_and_replication() {
    use mycelium_core::{Role, Target, Update};
    let content = common::source(&[
        ("shift.event.ron", "(payload: (by: (type: Vec3)))"),
        (
            "move_child.behaviour.nybl",
            r#"
components("transform3d")
export_var("last", "Vec3", vec3(0, 0, 0))
pub fn on_shift(me, event) {
    let p = me.transform3d.position
    me.transform3d.position = vec3(p.x + event.by.x, p.y + event.by.y, p.z + event.by.z)
    set_var("last", me.transform3d.position)
    return me
}
"#,
        ),
        (
            "family.prefab.ron",
            r#"(
            components: (transform3d: (position: (10, 2, 3),
                rotation: (1.5707963267948966, 1.5707963267948966, 0), scale: (2, 1, 3))),
            children: [(components: (transform: (position: (100, 200))), children: [(
                components: (transform3d: (rotation: (0, 0, 0.7853981633974483))),
                behaviours: ["move_child"],
            )])],
        )"#,
        ),
    ]);
    let mut server = common::world_in(Role::Server, &content);
    let parent = server.spawn("family", None).unwrap();
    let child = server.children(server.children(parent)[0])[0];
    let mut client = common::world_in(Role::Client, &content);
    client
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();

    server
        .send(
            "shift",
            Target::Entity(child),
            &[("by", Value::Vec3(1.0, 2.0, 3.0))],
        )
        .unwrap();
    server.step();
    assert_eq!(server.drain_diagnostics(), []);
    let Update::Delta(bytes) = server.replicate() else {
        panic!("expected a move delta")
    };
    client.apply_delta(&bytes).unwrap();
    let mut restored = common::world_in(Role::Server, &content);
    restored.restore(&server.snapshot()).unwrap();
    assert_eq!(
        restored.exports()["move_child"]["last"],
        Value::Vec3(1.0, 2.0, 3.0)
    );

    for world in [&server, &restored, &client] {
        let matrix = world.world_transform3d(child);
        // Parent scales the moved offset to (2, 2, 9). Its two quarter turns
        // take that to (9, 2, 2) before translation. The 2D ancestor has no effect.
        assert!(
            matrix
                .transform_point3(Vec3::ZERO)
                .abs_diff_eq(Vec3::new(19.0, 4.0, 5.0), 1e-5)
        );
        // Child turns +X 45 degrees before the parent's non-uniform scaling.
        let root2 = std::f32::consts::SQRT_2;
        assert!(
            matrix
                .transform_vector3(Vec3::X)
                .abs_diff_eq(Vec3::new(0.0, root2, root2 * 0.5), 1e-5)
        );
        assert_eq!(
            world.world_transform(child).position.to_array(),
            [100.0, 200.0]
        );
    }
}

#[test]
fn vec3_fields_reject_wrong_dimensions_and_nonfinite_coordinates() {
    let (_, reports) = load(&[(
        "bad.prefab.ron",
        "(components: (transform3d: (position: (1, 2))))",
    )]);
    assert_eq!(reports.len(), 1);
    assert!(reports[0].message.contains("Vec3"), "{reports:?}");
    let mut world = load_clean(&[]);
    let id = world.root();
    world.insert_component(id, "transform3d").unwrap();
    world.insert_component(id, "transform").unwrap();
    for invalid in [Value::Vec2(1.0, 2.0), Value::Vec3(1.0, 2.0, f64::NAN)] {
        assert!(
            world
                .set_field(id, "transform3d", "position", invalid)
                .is_err()
        );
    }
    assert!(
        world
            .eval(r#"set(root(), "transform", "position", vec3(1, 2, 3))"#)
            .is_err()
    );
}

/// WORLD-2, issue #2: a world with no hierarchy works.
#[test]
fn a_world_with_no_hierarchy_works() {
    let mut world = load_clean(&[
        ("counter.component.ron", "(fields: (n: (type: Int)))"),
        ("bump.event.ron", "()"),
        (
            "counter.behaviour.nybl",
            "components(\"counter\")\npub fn on_bump(me, event) {\n    me.counter.n += 1\n    return me\n}\n",
        ),
        (
            "counter.prefab.ron",
            "(components: (transform: (position: (3.0, 4.0))), behaviours: [\"counter\"])",
        ),
    ]);
    let a = world.spawn("counter", None).unwrap();
    let b = world.spawn("counter", None).unwrap();
    assert_eq!(world.parent(a), None);
    assert_eq!(world.parent(b), None);

    world
        .send("bump", mycelium_core::Target::Broadcast, &[])
        .unwrap();
    world.step();

    assert_eq!(common::int(&world, a, "counter", "n"), 1);
    assert_eq!(common::int(&world, b, "counter", "n"), 1);
    let place = world.world_transform(a);
    assert_eq!((place.position.x, place.position.y), (3.0, 4.0));
}

/// WORLD-19: what a file is comes from its name, not its folder.
#[test]
fn a_file_kind_comes_from_its_name_alone() {
    assert_eq!(FileKind::of("game.ron"), Some((FileKind::Settings, "game")));
    assert_eq!(
        FileKind::of("a/b/health.component.ron"),
        Some((FileKind::Component, "health"))
    );
    assert_eq!(
        FileKind::of("prefabs/hit.event.ron"),
        Some((FileKind::Event, "hit"))
    );
    assert_eq!(
        FileKind::of("ball.prefab.ron"),
        Some((FileKind::Prefab, "ball"))
    );
    assert_eq!(
        FileKind::of("events/ball.behaviour.nybl"),
        Some((FileKind::Behaviour, "ball"))
    );
    assert_eq!(FileKind::of("ball/sprite.png"), None);

    // The same definitions load from any folder.
    let world = load_clean(&[
        ("deep/down/health.component.ron", HEALTH.1),
        (
            "elsewhere/actor.prefab.ron",
            "(components: (health: (hp: 4)))",
        ),
    ]);
    assert!(world.definitions().components.contains_key("health"));
    assert!(world.definitions().prefabs.contains_key("actor"));
}

/// Bad content of every kind is reported against its own file and never
/// stops the rest of the game from loading or running.
#[test]
fn bad_content_is_reported_and_the_rest_still_loads() {
    let (mut world, diagnostics) = load(&[
        HEALTH,
        ("good.prefab.ron", "(components: (health: (hp: 2)))"),
        ("game.ron", "(start_scene: \"nowhere\",\n tick_rate: 0)"),
        ("broken.component.ron", "(fields: (hp: (type: Int)"),
        ("Shouty.component.ron", "()"),
        ("notes.ron", "()"),
        ("dup/health.component.ron", "()"),
        ("transform.component.ron", "()"),
        ("ghost.prefab.ron", "(prefab: \"missing\")"),
        ("a.prefab.ron", "(children: [(prefab: \"b\")])"),
        ("b.prefab.ron", "(children: [\n (prefab: \"a\")])"),
        ("mana.prefab.ron", "(components: (mana: ()))"),
        (
            "typo.behaviour.nybl",
            "pub fn on_tick(me, event) {\n    return me\n",
        ),
        (
            "deaf.behaviour.nybl",
            "pub fn on_nothing(me, event) {\n    return me\n}\n",
        ),
        ("binary.prefab.ron", "\u{0}"),
    ]);
    let reported = |file: &str| {
        diagnostics
            .iter()
            .filter(|report| report.file == file)
            .map(|report| {
                assert_eq!(report.kind, DiagnosticKind::Content);
                report.line
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(reported("game.ron"), [Some(2)]);
    assert_eq!(reported("broken.component.ron"), [Some(1)]);
    assert_eq!(reported("Shouty.component.ron"), [None]);
    assert_eq!(reported("notes.ron"), [None]);
    assert_eq!(reported("dup/health.component.ron"), [None]);
    assert_eq!(reported("transform.component.ron"), [None]);
    assert_eq!(reported("ghost.prefab.ron"), [Some(1)]);
    assert_eq!(reported("a.prefab.ron"), [Some(1)]);
    assert_eq!(reported("b.prefab.ron"), [Some(2)]);
    assert_eq!(reported("mana.prefab.ron"), [Some(1)]);
    assert_eq!(reported("typo.behaviour.nybl").len(), 1);
    assert_eq!(reported("deaf.behaviour.nybl"), [Some(1)]);
    assert_eq!(reported("binary.prefab.ron"), [Some(1)]);
    assert_eq!(reported("actors/health.component.ron"), []);
    assert_eq!(reported("good.prefab.ron"), []);

    // The good files are in use, and the world runs.
    let id = world.spawn("good", None).unwrap();
    assert_eq!(world.field(id, "health", "hp"), Some(&Value::Int(2)));
    // A prefab that contains itself still builds, without recursing.
    world.spawn("a", None).unwrap();
    world.step();
    assert_eq!(world.tick(), 1);
}

/// A world can be built in code with nothing loaded at all.
#[test]
fn an_empty_world_has_a_root_and_steps() {
    let mut world = World::new(7);
    let root = world.root();
    assert_eq!(world.entities().collect::<Vec<_>>(), [root]);
    assert!(!world.remove(root), "the root entity cannot be removed");
    world.step();
    assert!(world.contains(root));
    assert_eq!(world.drain_diagnostics(), []);
}

/// A removed entity is hidden at once: its parent no longer lists it, for
/// the rest of the step it was removed in and before the next one.
#[test]
fn a_removed_child_is_not_among_its_parents_children() {
    let mut world = load_clean(&[
        (
            "brood.component.ron",
            "(fields: (seen: (type: Int, default: -1)))",
        ),
        ("prune.event.ron", "()"),
        ("count.event.ron", "()"),
        (
            "nest.behaviour.nybl",
            "components(\"brood\")\n\npub fn on_prune(me, event) {\n    remove(children(me.id)[0])\n    send_to(me.id, \"count\")\n    return me\n}\n\npub fn on_count(me, event) {\n    me.brood.seen = children(me.id).len()\n    return me\n}\n",
        ),
        ("egg.prefab.ron", "()"),
        (
            "nest.prefab.ron",
            "(behaviours: [\"nest\"], children: [(prefab: \"egg\"), (prefab: \"egg\"), (prefab: \"egg\")])",
        ),
    ]);
    let nest = world.spawn("nest", None).unwrap();
    let [first, second, third] = world.children(nest)[..] else {
        panic!("the nest holds three eggs");
    };

    // Removed by a handler, and counted by a later handler of that step.
    world
        .send("prune", mycelium_core::Target::Entity(nest), &[])
        .unwrap();
    world.step();
    assert_eq!(world.drain_diagnostics(), []);
    assert_eq!(world.field(nest, "brood", "seen"), Some(&Value::Int(2)));
    assert!(!world.contains(first));

    // Removed between steps.
    assert!(world.remove(second));
    assert_eq!(world.children(nest), [third]);
    assert_eq!(world.entity_info(nest).unwrap().children, [third]);
    assert_eq!(
        world.eval(&format!("children({nest})")).unwrap().value,
        serde_json::json!([third.0])
    );
}

/// Entity ids start at 1. A field takes no entity, or the id of one that
/// may be gone, but not 0, which a snapshot could not give back.
#[test]
fn an_entity_field_does_not_take_id_zero() {
    let mut world = load_clean(&[("pal.component.ron", "(fields: (friend: (type: Entity)))")]);
    let id = world.create_entity(None).unwrap();
    world.insert_component(id, "pal").unwrap();
    let friend = |id| Value::Entity(Some(EntityId(id)));

    assert!(world.set_field(id, "pal", "friend", friend(0)).is_err());
    world.set_field(id, "pal", "friend", friend(900)).unwrap();
    world.restore(&world.snapshot()).unwrap();
    assert_eq!(world.field(id, "pal", "friend"), Some(&friend(900)));
}
