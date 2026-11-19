//! Events, effects, loop bounds and the step order (issues #5, #8).

mod common;

use common::{float, int, load, load_clean};
use mycelium_core::{DiagnosticKind, EntityId, System, Target, Value, World};

/// A root entity with a `log` the tests' scripts append to, so the order
/// handlers ran in can be read back.
const LOG: &[(&str, &str)] = &[
    ("game.ron", "(root: \"session\", tick_rate: 50)"),
    (
        "log.component.ron",
        "(fields: (entries: (type: List(Int))))",
    ),
    ("session.prefab.ron", "(components: (log: ()))"),
];

/// Nybl appended to a script so it can write to the log.
const NOTE: &str = r#"
fn note(n) {
    let entries = get(root(), "log").entries
    entries.push(n)
    set(root(), "log", "entries", entries)
}
"#;

fn with_log(files: &[(&str, &str)]) -> World {
    let all: Vec<(&str, &str)> = LOG.iter().chain(files).copied().collect();
    load_clean(&all)
}

fn log(world: &World) -> Vec<i64> {
    let entries = world.field(world.root(), "log", "entries").unwrap();
    entries
        .as_list()
        .unwrap()
        .iter()
        .map(|entry| entry.as_i64().unwrap())
        .collect()
}

const A_TO_D: [(&str, &str); 4] = [
    ("a.event.ron", "()"),
    ("b.event.ron", "()"),
    ("c.event.ron", "()"),
    ("d.event.ron", "()"),
];

/// WORLD-9: delivery is queued, never re-entrant. The events a handler
/// sends wait behind those already queued instead of running inside it.
#[test]
fn events_are_delivered_first_in_first_out() {
    let script = format!(
        "pub fn on_a(me, event) {{\n    send(\"b\")\n    send(\"c\")\n    note(1)\n    return me\n}}\n\
         pub fn on_b(me, event) {{\n    send(\"d\")\n    note(2)\n    return me\n}}\n\
         pub fn on_c(me, event) {{\n    note(3)\n    return me\n}}\n\
         pub fn on_d(me, event) {{\n    note(4)\n    return me\n}}\n{NOTE}"
    );
    let mut files = A_TO_D.to_vec();
    files.push(("relay.behaviour.nybl", &script));
    files.push(("relay.prefab.ron", "(behaviours: [\"relay\"])"));
    let mut world = with_log(&files);
    world.spawn("relay", None).unwrap();

    world.send("a", Target::Broadcast, &[]).unwrap();
    world.step();

    // `d`, sent while handling `b`, waits behind `c`.
    assert_eq!(log(&world), [1, 2, 3, 4]);
}

/// WORLD-9: one event reaches its recipients in a deterministic order:
/// ascending entity id, then the order behaviours were attached in.
#[test]
fn a_broadcast_reaches_entities_in_id_order_and_behaviours_in_attachment_order() {
    let zeta =
        format!("pub fn on_a(me, event) {{\n    note(me.id * 10 + 1)\n    return me\n}}\n{NOTE}");
    let alpha =
        format!("pub fn on_a(me, event) {{\n    note(me.id * 10 + 2)\n    return me\n}}\n{NOTE}");
    let mut world = with_log(&[
        ("a.event.ron", "()"),
        ("zeta.behaviour.nybl", &zeta),
        ("alpha.behaviour.nybl", &alpha),
        // Attached in an order that is not alphabetical.
        ("both.prefab.ron", "(behaviours: [\"zeta\", \"alpha\"])"),
    ]);
    let ids: Vec<i64> = (0..3)
        .map(|_| world.spawn("both", None).unwrap().0 as i64)
        .collect();

    world.send("a", Target::Broadcast, &[]).unwrap();
    world.step();

    let expected: Vec<i64> = ids
        .iter()
        .flat_map(|id| [id * 10 + 1, id * 10 + 2])
        .collect();
    assert_eq!(log(&world), expected);
}

/// WORLD-9: an event addressed to one entity reaches that entity only.
#[test]
fn an_addressed_event_reaches_only_its_target() {
    let script = format!("pub fn on_a(me, event) {{\n    note(me.id)\n    return me\n}}\n{NOTE}");
    let mut world = with_log(&[
        ("a.event.ron", "()"),
        ("ear.behaviour.nybl", &script),
        (
            "tree.prefab.ron",
            "(behaviours: [\"ear\"], children: [(behaviours: [\"ear\"], children: [(behaviours: [\"ear\"])])])",
        ),
    ]);
    let top = world.spawn("tree", None).unwrap();
    let middle = world.children(top)[0];

    world.send("a", Target::Entity(middle), &[]).unwrap();
    world.step();

    // Neither its parent nor its child hears it.
    assert_eq!(log(&world), [middle.0 as i64]);
}

/// WORLD-7: everything a handler asks for happens after it returns. Inside
/// the handler the world is as it was when the handler started.
#[test]
fn effects_apply_after_the_handler_returns() {
    let script = r#"components("probe")

pub fn on_a(me, event) {
    let other = me.probe.other
    set(other, "probe", "value", 50)
    me.probe.value_seen = get(other, "probe").value
    let spawned = spawn("target")
    me.probe.spawned = spawned
    me.probe.spawned_existed = get(spawned, "probe") != none
    return me
}
"#;
    let mut world = load_clean(&[
        ("a.event.ron", "()"),
        (
            "probe.component.ron",
            "(fields: (value: (type: Int, default: 7), value_seen: (type: Int), other: (type: Entity), spawned: (type: Entity), spawned_existed: (type: Bool, default: true)))",
        ),
        ("probe.behaviour.nybl", script),
        ("prober.prefab.ron", "(behaviours: [\"probe\"])"),
        ("target.prefab.ron", "(components: (probe: ()))"),
    ]);
    let prober = world.spawn("prober", None).unwrap();
    let other = world.spawn("target", None).unwrap();
    world
        .set_field(prober, "probe", "other", Value::Entity(Some(other)))
        .unwrap();

    world.send("a", Target::Entity(prober), &[]).unwrap();
    world.step();

    // During the call: the old value, and no spawned entity yet.
    assert_eq!(int(&world, prober, "probe", "value_seen"), 7);
    assert_eq!(
        world.field(prober, "probe", "spawned_existed"),
        Some(&Value::Bool(false))
    );
    // After it: both requests carried out, the spawn under the id it was
    // given.
    assert_eq!(int(&world, other, "probe", "value"), 50);
    let spawned = world
        .field(prober, "probe", "spawned")
        .unwrap()
        .as_entity()
        .unwrap();
    assert!(world.contains(spawned));
    assert_eq!(int(&world, spawned, "probe", "value"), 7);
}

/// WORLD-9: the engine sends events for entity lifecycle and scene changes.
#[test]
fn the_engine_sends_lifecycle_and_scene_events() {
    let script = format!(
        "components(\"transform\")\n\
         pub fn on_spawned(me, event) {{\n    note(1)\n    return me\n}}\n\
         pub fn on_removed(me, event) {{\n    note(2)\n    spawn(\"husk\", {{\"transform\": me.transform}})\n    return me\n}}\n\
         pub fn on_scene_loaded(me, event) {{\n    if event.scene == \"second\" {{\n        note(3)\n    }}\n    return me\n}}\n{NOTE}"
    );
    let mut world = with_log(&[
        ("mayfly.behaviour.nybl", &script),
        (
            "mayfly.prefab.ron",
            "(components: (transform: (position: (8.0, 9.0))), behaviours: [\"mayfly\"])",
        ),
        ("husk.prefab.ron", "(components: (transform: ()))"),
        ("first.prefab.ron", "(children: [(prefab: \"mayfly\")])"),
        ("second.prefab.ron", "()"),
    ]);
    // An entity apart from the scene, to hear the scene change.
    let watcher = world.spawn("mayfly", None).unwrap();
    world.load_scene("first").unwrap();
    world.step();
    assert_eq!(
        log(&world),
        [1, 1],
        "each new entity is told it was spawned"
    );

    // Loading another scene removes the first one's entities. Each hears
    // `removed` while it still has its components, then is deleted.
    world.load_scene("second").unwrap();
    world.step();
    assert_eq!(log(&world), [1, 1, 2, 3]);
    let husk = world
        .entities_with(&["transform"])
        .find(|id| *id != watcher)
        .expect("the removed entity left a husk");
    assert_eq!(
        world.field(husk, "transform", "position"),
        Some(&Value::Vec2(8.0, 9.0))
    );
    assert_eq!(world.behaviours(husk), [] as [String; 0]);
}

const RALLY: &[(&str, &str)] = &[
    ("ping.event.ron", "()"),
    ("pong.event.ron", "()"),
    ("rally.component.ron", "(fields: (hits: (type: Int)))"),
    (
        "pinger.behaviour.nybl",
        "components(\"rally\")\n\npub fn on_ping(me, event) {\n    me.rally.hits += 1\n    send(\"pong\")\n    return me\n}\n",
    ),
    (
        "ponger.behaviour.nybl",
        "components(\"rally\")\n\npub fn on_pong(me, event) {\n    me.rally.hits += 1\n    send(\"ping\")\n    return me\n}\n",
    ),
    ("pinger.prefab.ron", "(behaviours: [\"pinger\"])"),
    ("ponger.prefab.ron", "(behaviours: [\"ponger\"])"),
];

/// Start a rally that never ends, and return how many events were handled
/// in the step it started in.
fn rally(game: &str, chain_bound: i64) {
    let mut files = RALLY.to_vec();
    files.push(("game.ron", game));
    let mut world = load_clean(&files);
    let pinger = world.spawn("pinger", None).unwrap();
    let ponger = world.spawn("ponger", None).unwrap();
    let hits =
        |world: &World| int(world, pinger, "rally", "hits") + int(world, ponger, "rally", "hits");

    world.send("ping", Target::Broadcast, &[]).unwrap();
    world.step();

    // The chain stopped at the bound, in the step it started.
    assert_eq!(hits(&world), chain_bound);
    let diagnostics = world.drain_diagnostics();
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(report.kind, DiagnosticKind::EventDropped);
    // The report names the cycle, and where the dropped event was sent.
    assert!(
        report.message.contains("ping -> pong -> ping"),
        "{}",
        report.message
    );
    assert!(report.file.ends_with(".behaviour.nybl"));
    assert_eq!(report.line, Some(5));

    // Nothing carries over: the next step is quiet, and the game still
    // answers a new event.
    world.step();
    assert_eq!(hits(&world), chain_bound);
    world.send("pong", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(hits(&world), chain_bound * 2);
}

/// WORLD-21, issue #5: two behaviours that answer each other's events
/// without end stop at the chain bound in the step they started; the game
/// keeps running and the report names the cycle.
#[test]
fn an_endless_rally_stops_at_the_chain_bound() {
    rally("()", 64);
}

/// WORLD-21, issue #5: the chain bound can be changed in `game.ron`.
#[test]
fn the_chain_bound_is_set_in_game_ron() {
    rally("(max_event_chain: 10)", 10);
}

const DOUBLER: &[(&str, &str)] = &[
    ("grow.event.ron", "()"),
    ("ok.event.ron", "()"),
    (
        "colony.component.ron",
        "(fields: (size: (type: Int), oks: (type: Int)))",
    ),
    (
        "doubler.behaviour.nybl",
        "components(\"colony\")\n\npub fn on_grow(me, event) {\n    me.colony.size += 1\n    send_to(me.id, \"grow\")\n    send_to(me.id, \"grow\")\n    return me\n}\n\npub fn on_ok(me, event) {\n    me.colony.oks += 1\n    return me\n}\n",
    ),
    ("doubler.prefab.ron", "(behaviours: [\"doubler\"])"),
];

fn doubling(game: &str, step_bound: i64) {
    let mut files = DOUBLER.to_vec();
    files.push(("game.ron", game));
    let mut world = load_clean(&files);
    let doubler = world.spawn("doubler", None).unwrap();

    world.send("grow", Target::Entity(doubler), &[]).unwrap();
    world.step();

    assert_eq!(int(&world, doubler, "colony", "size"), step_bound);
    let diagnostics = world.drain_diagnostics();
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {} of them", diagnostics.len());
    };
    assert_eq!(report.kind, DiagnosticKind::EventDropped);
    assert!(report.message.contains("grow"), "{}", report.message);

    // The dropped events are gone, and the game keeps running.
    world.send("ok", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(int(&world, doubler, "colony", "size"), step_bound);
    assert_eq!(int(&world, doubler, "colony", "oks"), 1);
}

/// WORLD-21, issue #5: a handler that sends two events for each one it
/// receives stops at the per-step bound.
#[test]
fn a_doubling_handler_stops_at_the_per_step_bound() {
    doubling("()", 10_000);
}

/// WORLD-21, issue #5: the per-step bound can be changed in `game.ron`.
#[test]
fn the_per_step_bound_is_set_in_game_ron() {
    doubling("(max_events_per_step: 50)", 50);
}

/// WORLD-21, D-25: a handler may send the event it is handling.
#[test]
fn a_handler_may_send_the_event_it_is_handling() {
    let mut world = load_clean(&[
        ("countdown.event.ron", "(payload: (left: (type: Int)))"),
        ("fuse.component.ron", "(fields: (burned: (type: Int)))"),
        (
            "fuse.behaviour.nybl",
            "components(\"fuse\")\n\npub fn on_countdown(me, event) {\n    me.fuse.burned += 1\n    if event.left > 1 {\n        send_to(me.id, \"countdown\", {\"left\": event.left - 1})\n    }\n    return me\n}\n",
        ),
        ("fuse.prefab.ron", "(behaviours: [\"fuse\"])"),
    ]);
    let fuse = world.spawn("fuse", None).unwrap();

    world
        .send(
            "countdown",
            Target::Entity(fuse),
            &[("left", Value::Int(5))],
        )
        .unwrap();
    world.step();

    assert_eq!(int(&world, fuse, "fuse", "burned"), 5);
    assert_eq!(world.drain_diagnostics(), []);
}

/// Appends 2 to the log and sends `c`, from the system slot.
struct Marker;

impl System for Marker {
    fn run(&mut self, world: &mut World) {
        let root = world.root();
        let mut entries = world
            .field(root, "log", "entries")
            .unwrap()
            .as_list()
            .unwrap()
            .to_vec();
        entries.push(Value::Int(2));
        world
            .set_field(root, "log", "entries", Value::List(entries))
            .unwrap();
        world.send("c", Target::Broadcast, &[]).unwrap();
    }
}

/// WORLD-10, issue #8: the step order is fixed. Events from outside, then
/// `tick`, then what they cause; then engine systems; then what the
/// systems cause.
#[test]
fn a_step_runs_in_the_documented_order() {
    let script = format!(
        "pub fn on_a(me, event) {{\n    note(0)\n    send(\"b\")\n    return me\n}}\n\
         pub fn on_tick(me, event) {{\n    note(1)\n    return me\n}}\n\
         pub fn on_b(me, event) {{\n    note(11)\n    return me\n}}\n\
         pub fn on_c(me, event) {{\n    note(3)\n    return me\n}}\n{NOTE}"
    );
    let mut files = A_TO_D.to_vec();
    files.push(("order.behaviour.nybl", &script));
    files.push(("order.prefab.ron", "(behaviours: [\"order\"])"));
    let mut world = with_log(&files);
    world.add_system(Box::new(Marker));
    world.spawn("order", None).unwrap();

    world.send("a", Target::Broadcast, &[]).unwrap();
    world.step();

    assert_eq!(log(&world), [0, 1, 11, 2, 3]);
}

/// WORLD-10, issue #8: time reaches scripts from the engine: a count of
/// fixed steps, not a clock.
#[test]
fn time_comes_from_the_step_counter() {
    let mut world = load_clean(&[
        ("game.ron", "(tick_rate: 50)"),
        (
            "clock.component.ron",
            "(fields: (tick: (type: Int), time: (type: Float), dt: (type: Float), event_dt: (type: Float)))",
        ),
        (
            "clock.behaviour.nybl",
            "components(\"clock\")\n\npub fn on_tick(me, event) {\n    me.clock.tick = tick()\n    me.clock.time = time()\n    me.clock.dt = dt()\n    me.clock.event_dt = event.dt\n    return me\n}\n",
        ),
        ("clock.prefab.ron", "(behaviours: [\"clock\"])"),
    ]);
    let clock = world.spawn("clock", None).unwrap();

    for _ in 0..3 {
        world.step();
    }

    assert_eq!(int(&world, clock, "clock", "tick"), 3);
    assert!((float(&world, clock, "clock", "time") - 0.06).abs() < 1e-12);
    assert_eq!(float(&world, clock, "clock", "dt"), 0.02);
    assert_eq!(float(&world, clock, "clock", "event_dt"), 0.02);
    assert_eq!(world.tick(), 3);
}

/// WORLD-7: a scene change a script asks for happens at a fixed point, the
/// start of the next step, not in the middle of the one that asked.
#[test]
fn a_script_changes_scene_at_the_start_of_the_next_step() {
    let mut world = load_clean(&[
        ("game.ron", "(start_scene: \"first\")"),
        ("leave.event.ron", "()"),
        (
            "door.behaviour.nybl",
            "pub fn on_leave(me, event) {\n    load_scene(\"second\")\n    return me\n}\n",
        ),
        ("first.prefab.ron", "(behaviours: [\"door\"])"),
        ("second.prefab.ron", "()"),
    ]);
    let first: EntityId = world.scene().unwrap();

    world.send("leave", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(world.scene_name(), Some("first"));
    assert!(world.contains(first));

    world.step();
    assert_eq!(world.scene_name(), Some("second"));
    assert!(!world.contains(first));
}

/// WORLD-9: an event from outside is checked against its declaration.
#[test]
fn an_event_from_outside_is_checked_against_its_declaration() {
    let (mut world, _) = load(&[(
        "hit.event.ron",
        "(payload: (amount: (type: Int, default: 1)))",
    )]);
    assert!(
        world
            .send("hit", Target::Broadcast, &[("amount", Value::Int(3))])
            .is_ok()
    );
    assert!(world.send("hit", Target::Broadcast, &[]).is_ok());
    assert!(
        world
            .send(
                "hit",
                Target::Broadcast,
                &[("amount", Value::Str("3".into()))]
            )
            .is_err()
    );
    assert!(
        world
            .send("hit", Target::Broadcast, &[("damage", Value::Int(3))])
            .is_err()
    );
    assert!(world.send("miss", Target::Broadcast, &[]).is_err());
}
