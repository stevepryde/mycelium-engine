//! Evaluating Nybl against a live world (issue #18; AUTH-9).

mod common;

use common::{int, load_clean, only};
use mycelium_core::{EntityId, EntityInfo, Value, World};
use serde_json::json;

const GAME: &[(&str, &str)] = &[
    ("game.ron", r#"(root: "session", start_scene: "court")"#),
    (
        "score.component.ron",
        "(fields: (left: (type: Int, default: 3), right: (type: Int), serving: (type: Str, default: \"left\")))",
    ),
    ("goal.event.ron", "(payload: (side: (type: Str)))"),
    (
        "keeper.behaviour.nybl",
        r#"components("score")

pub fn on_goal(me, event) {
    if event.side == "left" {
        me.score.left += 1
    } else {
        me.score.right += 1
    }
    return me
}
"#,
    ),
    ("session.prefab.ron", r#"(behaviours: ["keeper"])"#),
    (
        "ball.prefab.ron",
        "(components: (transform: (position: (4.0, -2.5))))",
    ),
    ("court.prefab.ron", r#"(children: [(prefab: "ball")])"#),
    ("menu.prefab.ron", "()"),
    (
        "sums.module.nybl",
        "fn halve(n) {\n    let parts = [n]\n    return parts[1]\n}\n",
    ),
];

fn game() -> World {
    let mut world = load_clean(GAME);
    world.step();
    world
}

fn entities(world: &World) -> Vec<EntityInfo> {
    world
        .entities()
        .map(|id| world.entity_info(id).unwrap())
        .collect()
}

/// A snippet reads the live world with the script read API, and its last
/// expression comes back as plain JSON.
#[test]
fn a_snippet_reads_a_component() {
    let mut world = game();
    let before = entities(&world);

    let read = world.eval(r#"get(root(), "score")"#).unwrap();
    assert_eq!(
        read.value,
        json!({"left": 3, "right": 0, "serving": "left"})
    );
    let read = world
        .eval("let ball = find(\"transform\")[0]\nprint(\"ball\", ball)\nget(ball, \"transform\").position")
        .unwrap();
    assert_eq!(read.value, json!({"x": 4.0, "y": -2.5}));
    let ball = only(&world, "transform");
    assert_eq!(read.output, [format!("ball {ball}")]);
    let read = world.eval("[tick(), scene() == none, 1.5]").unwrap();
    assert_eq!(read.value, json!([1, false, 1.5]));
    // A snippet that ends in a statement has no value.
    assert_eq!(world.eval("let x = 1").unwrap().value, json!(null));

    assert_eq!(entities(&world), before, "reading changes nothing");
}

/// A snippet's requests are carried out when it ends: a component is set,
/// an entity is spawned, an event is queued for the next step.
#[test]
fn a_snippet_changes_the_world() {
    let mut world = game();
    let count = world.entities().count();

    let done = world
        .eval(
            r#"set(root(), "score", "right", 5)
send("goal", {"side": "left"})
spawn("ball", {"transform": {"position": vec2(1, 2)}})"#,
        )
        .unwrap();

    let spawned = EntityId(done.value.as_u64().unwrap());
    assert_eq!(world.entities().count(), count + 1);
    assert_eq!(world.parent(spawned), world.scene());
    assert_eq!(
        world.field(spawned, "transform", "position"),
        Some(&Value::Vec2(1.0, 2.0))
    );
    assert_eq!(int(&world, world.root(), "score", "right"), 5);
    // The event is delivered by the next step, to the keeper.
    assert_eq!(int(&world, world.root(), "score", "left"), 3);
    world.step();
    assert_eq!(int(&world, world.root(), "score", "left"), 4);

    // No step is in progress, so a scene loads at once.
    world.eval(r#"load_scene("menu")"#).unwrap();
    assert_eq!(world.scene_name(), Some("menu"));
    assert_eq!(world.drain_diagnostics(), []);
}

/// A failing snippet reports its line and changes nothing: not what it set
/// or spawned or sent before the failure, and not the random stream.
#[test]
fn a_failing_snippet_changes_nothing() {
    let (mut world, mut twin) = (game(), game());

    let error = world
        .eval(
            r#"set(root(), "score", "right", 5)
spawn("ball")
send("goal", {"side": "right"})
remove(find("transform")[0])
print("so far")
let roll = random()
get(root(), "no_such_component")"#,
        )
        .unwrap_err();

    assert_eq!(error.line, Some(7));
    assert!(
        error.message.contains("no_such_component"),
        "{}",
        error.message
    );
    assert_eq!(error.output, ["so far"]);
    assert_eq!(entities(&world), entities(&twin));
    world.step();
    twin.step();
    assert_eq!(entities(&world), entities(&twin));
    assert_eq!(world.random(), twin.random());
    assert_eq!(world.drain_diagnostics(), []);
}

/// A snippet that does not parse, a request that names something that is
/// not there, and a failure inside a module all come back with the line.
#[test]
fn a_snippet_error_has_its_line() {
    let mut world = game();

    let error = world.eval("let a = 1\nlet b = (a +\n").unwrap_err();
    assert!(error.line.is_some_and(|line| line >= 2), "{error:?}");

    // Between steps nothing can have removed the entity in the meantime,
    // so naming one that is not there is a mistake.
    let error = world
        .eval("let a = 1\nset(77, \"score\", \"left\", 1)")
        .unwrap_err();
    assert_eq!(error.line, Some(2));
    assert!(error.message.contains("77"), "{}", error.message);

    let error = world.eval("use sums\nhalve(4)").unwrap_err();
    assert_eq!(error.line, Some(3), "the line in sums.module.nybl");
    assert!(error.message.contains("sums"), "{}", error.message);

    // The engine's random stream is the only one.
    assert!(world.eval("rand(6)").is_err());
}

/// A snippet's requests are carried out in order when it ends, so it may
/// name an entity it asked for a line before.
#[test]
fn a_snippet_may_use_an_entity_it_just_spawned() {
    let mut world = game();
    let read = world
        .eval("let ball = spawn(\"ball\")\nset(ball, \"transform\", \"rotation\", 2.5)\nspawn_child(ball, \"ball\")")
        .unwrap();
    let child = EntityId(read.value.as_u64().unwrap());
    let ball = world.parent(child).unwrap();
    assert_eq!(
        world.field(ball, "transform", "rotation"),
        Some(&Value::Float(2.5))
    );
    assert_eq!(world.drain_diagnostics(), []);
}
