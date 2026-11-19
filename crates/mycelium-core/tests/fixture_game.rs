//! The fixture game under `tests/fixtures/game`, loaded from disk.

mod common;

use common::{float, int};
use mycelium_core::{DiskSource, EntityId, EntityInfo, Target, Value, World};

fn fixture(seed: u64) -> World {
    let source = DiskSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/game"));
    let mut world = World::new(seed);
    let clean = world.load_project(&source);
    assert_eq!(
        world.drain_diagnostics(),
        [],
        "the fixture game should load cleanly"
    );
    assert!(clean);
    world
}

fn paddles(world: &World) -> (EntityId, EntityId) {
    let found: Vec<EntityId> = world.entities_with(&["paddle"]).collect();
    assert_eq!(found.len(), 2);
    (found[0], found[1])
}

/// WORLD-3, issue #3: a scene built from nested prefabs with overrides
/// loads into the world. `court` nests `paddle` twice and `ball`, and
/// `ball` nests `glow`.
#[test]
fn a_scene_of_nested_prefabs_applies_each_override() {
    let world = fixture(1);
    let scene = world.scene().expect("the start scene is loaded");
    assert_eq!(world.scene_name(), Some("court"));
    assert_eq!(world.parent(scene), Some(world.root()));

    let (left, right) = paddles(&world);
    assert_eq!(world.parent(left), Some(scene));
    // The scene overrides one field of the left paddle's transform; the
    // paddle prefab's own scale survives beside it.
    assert_eq!(
        world.field(left, "transform", "position"),
        Some(&Value::Vec2(-360.0, 0.0))
    );
    assert_eq!(
        world.field(left, "transform", "scale"),
        Some(&Value::Vec2(1.0, 4.0))
    );
    // Not overridden by the scene: the prefab's value, not the declared
    // default of 240.
    assert_eq!(float(&world, left, "paddle", "speed"), 300.0);
    // Given by neither the scene nor the prefab: the declared default.
    assert_eq!(float(&world, left, "paddle", "limit"), 200.0);
    assert_eq!(
        world.field(left, "paddle", "side"),
        Some(&Value::Str("left".into()))
    );

    // The scene overrides the right paddle's prefab values.
    assert_eq!(float(&world, right, "paddle", "speed"), 150.0);
    assert_eq!(
        world.field(right, "paddle", "side"),
        Some(&Value::Str("right".into()))
    );

    // Two levels down: the glow the ball prefab nests, with the ball's
    // override of its position and the glow prefab's own scale.
    let ball = common::only(&world, "ball");
    let [glow] = world.children(ball) else {
        panic!("the ball should have one child");
    };
    assert_eq!(
        world.field(*glow, "transform", "position"),
        Some(&Value::Vec2(0.0, -4.0))
    );
    assert_eq!(
        world.field(*glow, "transform", "scale"),
        Some(&Value::Vec2(2.0, 2.0))
    );
    assert_eq!(float(&world, ball, "ball", "speed"), 180.0);
}

/// WORLD-3, issue #3: changing scene keeps the root entity's components.
#[test]
fn the_root_entity_keeps_its_components_across_a_scene_change() {
    let mut world = fixture(1);
    let root = world.root();
    let old_scene = world.scene().unwrap();
    let (left, _) = paddles(&world);
    world
        .send(
            "goal",
            Target::Broadcast,
            &[("side", Value::Str("right".into()))],
        )
        .unwrap();
    world
        .send(
            "goal",
            Target::Broadcast,
            &[("side", Value::Str("right".into()))],
        )
        .unwrap();
    world.step();
    assert_eq!(int(&world, root, "score", "right"), 2);

    world.load_scene("menu").unwrap();
    world.step();

    assert_eq!(world.scene_name(), Some("menu"));
    assert!(!world.contains(old_scene));
    assert!(!world.contains(left));
    assert_eq!(world.entities_with(&["paddle"]).count(), 0);
    assert_eq!(world.entities_with(&["ball"]).count(), 0);
    assert_eq!(world.root(), root);
    assert_eq!(int(&world, root, "score", "right"), 2);
    assert_eq!(world.behaviours(root), ["scorekeeper"]);
    // The new scene is there, under the same root.
    let scene = world.scene().unwrap();
    assert_eq!(world.parent(scene), Some(root));
    assert_eq!(world.children(scene).len(), 1);
}

/// Play the fixture for `steps`, moving the left paddle on a fixed script
/// of inputs, and return every entity.
fn play(seed: u64, steps: u64) -> Vec<EntityInfo> {
    let mut world = fixture(seed);
    let (left, _) = paddles(&world);
    for step in 0..steps {
        if step % 7 < 3 {
            let direction = if step % 2 == 0 { 1.0 } else { -0.5 };
            world
                .send(
                    "move",
                    Target::Entity(left),
                    &[("direction", Value::Float(direction))],
                )
                .unwrap();
        }
        world.step();
    }
    assert_eq!(world.drain_diagnostics(), []);
    world
        .entities()
        .map(|id| world.entity_info(id).unwrap())
        .collect()
}

/// WORLD-10, issue #8: two runs of one scene with the same seed and the
/// same input produce the same component values.
#[test]
fn the_same_seed_and_input_give_the_same_world() {
    // Long enough for the ball to leave the court and be served again, so
    // the run includes random draws, spawns and removals.
    let first = play(42, 600);
    let second = play(42, 600);
    assert_eq!(first, second);

    let score = first[0].components["score"].clone();
    let goals = score["left"].as_i64().unwrap() + score["right"].as_i64().unwrap();
    assert!(
        goals > 0,
        "the run should be long enough to score: {score:?}"
    );
}

/// WORLD-10: randomness comes from the seed, so another seed serves the
/// ball differently.
#[test]
fn a_different_seed_gives_a_different_world() {
    assert_ne!(play(42, 30), play(43, 30));
}
