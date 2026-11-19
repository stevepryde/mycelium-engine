//! The trace of events, handlers and what they changed (issue #17; AUTH-9).

mod common;

use common::{int, load_clean};
use mycelium_core::{
    DiagnosticKind, EntityId, Target, TraceChange, TraceEvent, TraceSend, TraceSpawn, Value, World,
};
use serde_json::json;

/// A button whose press is carried to the scorekeeper on the root entity,
/// which counts it; and a bumper that sets another entity's field.
const GAME: &[(&str, &str)] = &[
    ("game.ron", r#"(root: "session")"#),
    (
        "score.component.ron",
        "(fields: (total: (type: Int), last: (type: Str)))",
    ),
    ("lamp.component.ron", "(fields: (lit: (type: Bool)))"),
    ("press.event.ron", "(payload: (who: (type: Str)))"),
    ("score_up.event.ron", "(payload: (amount: (type: Int)))"),
    ("bump.event.ron", "()"),
    ("burst.event.ron", "()"),
    ("fumble.event.ron", "()"),
    (
        "button.behaviour.nybl",
        r#"pub fn on_press(me, event) {
    send_to(root(), "score_up", {"amount": 2})
    return me
}

pub fn on_bump(me, event) {
    set(find("lamp")[0], "lamp", "lit", true)
    return me
}

pub fn on_burst(me, event) {
    let spark = spawn("spark")
    remove(me.id)
    send("bump")
    load_scene("spark")
    return me
}

pub fn on_fumble(me, event) {
    send("bump")
    panic("dropped it")
}
"#,
    ),
    (
        "scorekeeper.behaviour.nybl",
        r#"components("score")

pub fn on_score_up(me, event) {
    me.score.total += event.amount
    return me
}

pub fn on_press(me, event) {
    me.score.last = event.who
    return me
}
"#,
    ),
    ("session.prefab.ron", r#"(behaviours: ["scorekeeper"])"#),
    ("button.prefab.ron", r#"(behaviours: ["button"])"#),
    ("lamp.prefab.ron", "(components: (lamp: ()))"),
    (
        "spark.behaviour.nybl",
        "pub fn on_spawned(me, event) {\n    return me\n}\n",
    ),
    ("spark.prefab.ron", r#"(behaviours: ["spark"])"#),
];

/// The game with a button and a lamp, tracing.
fn game() -> (World, EntityId, EntityId) {
    let mut world = load_clean(GAME);
    let button = world.spawn("button", None).unwrap();
    let lamp = world.spawn("lamp", None).unwrap();
    world.set_tracing(true);
    (world, button, lamp)
}

fn press(world: &mut World, button: EntityId) {
    let who = [("who", Value::Str("thumb".into()))];
    world.send("press", Target::Entity(button), &who).unwrap();
    world.step();
}

fn one(mut events: Vec<TraceEvent>) -> TraceEvent {
    assert_eq!(events.len(), 1, "{events:?}");
    events.remove(0)
}

/// Issue #17: the trace says which handler changed a given component
/// field, from what to what, and what caused the event that handler was
/// handling.
#[test]
fn the_trace_names_the_handler_that_changed_a_field_and_what_caused_its_event() {
    let (mut world, button, _) = game();
    press(&mut world, button);
    assert_eq!(int(&world, world.root(), "score", "total"), 2);
    let root = world.root();

    // Who changed `score.total` on the root entity?
    let changing: Vec<TraceEvent> = world
        .trace(Some(root), None)
        .into_iter()
        .filter(|event| {
            event.handlers.iter().any(|handler| {
                handler
                    .changes
                    .iter()
                    .any(|change| change.component == "score" && change.field == "total")
            })
        })
        .collect();
    let event = one(changing);

    assert_eq!(event.event, "score_up");
    assert_eq!(event.tick, 1);
    assert_eq!(event.target, Some(root));
    assert_eq!(event.payload["amount"], Value::Int(2));
    assert_eq!(event.handlers.len(), 1);
    let handler = &event.handlers[0];
    assert_eq!(
        (handler.entity, handler.behaviour.as_str()),
        (root, "scorekeeper")
    );
    assert_eq!(
        handler.changes,
        [TraceChange {
            entity: root,
            component: "score".into(),
            field: "total".into(),
            old: Value::Int(0),
            new: Value::Int(2),
        }]
    );
    // What caused that `score_up`: the button's handler of `press`, at the
    // line of its `send_to`.
    let cause = event.cause.unwrap();
    assert_eq!(cause.event, "press");
    assert_eq!(
        (cause.entity, cause.behaviour.as_str(), cause.line),
        (button, "button", 2)
    );
    let pressed = one(world.trace(None, Some("press")));
    assert_eq!(cause.id, pressed.id);
    assert!(pressed.id < event.id, "newest last");
    // The press came from outside, and its handler on the button sent the
    // event.
    assert_eq!(pressed.cause, None);
    assert_eq!(pressed.target, Some(button));
    assert_eq!(
        pressed.handlers[0].sent,
        [TraceSend {
            event: "score_up".into(),
            target: Some(root),
            payload: [("amount".to_string(), Value::Int(2))].into(),
        }]
    );
}

/// A handler that sets a field of another entity is the handler that
/// changed it.
#[test]
fn a_set_on_another_entity_is_traced_to_the_handler_that_asked() {
    let (mut world, button, lamp) = game();
    world.send("bump", Target::Broadcast, &[]).unwrap();
    world.step();

    let event = one(world.trace(Some(lamp), None));

    assert_eq!((event.event.as_str(), event.target), ("bump", None));
    assert_eq!(event.handlers.len(), 1);
    assert_eq!(event.handlers[0].entity, button);
    assert_eq!(
        event.handlers[0].changes,
        [TraceChange {
            entity: lamp,
            component: "lamp".into(),
            field: "lit".into(),
            old: Value::Bool(false),
            new: Value::Bool(true),
        }]
    );
}

/// What a handler asked for is in its record: spawns, removals, events and
/// a scene change. The events its requests cause name it as their cause.
#[test]
fn requests_are_traced_and_name_their_cause() {
    let (mut world, button, _) = game();
    world.send("burst", Target::Entity(button), &[]).unwrap();
    world.step();

    let burst = one(world.trace(None, Some("burst")));
    let handler = &burst.handlers[0];
    let spark = handler.spawned[0].id;
    assert_eq!(
        handler.spawned,
        [TraceSpawn {
            id: spark,
            prefab: "spark".into(),
            parent: world.root()
        }]
    );
    assert_eq!(handler.removed, [button]);
    assert_eq!(handler.sent.len(), 1);
    assert_eq!(handler.sent[0].event, "bump");
    assert_eq!(handler.scene.as_deref(), Some("spark"));
    assert_eq!(handler.changes, []);

    let spawned = one(world.trace(Some(spark), Some("spawned")));
    let cause = spawned.cause.unwrap();
    assert_eq!(
        (cause.id, cause.event.as_str(), cause.line),
        (burst.id, "burst", 12)
    );
    assert_eq!(spawned.handlers[0].behaviour, "spark");
    // The button was removed before `bump` was delivered, so nothing
    // handled it; it was delivered all the same.
    let bump = one(world.trace(None, Some("bump")));
    assert_eq!(bump.cause.unwrap().line, 14);
    assert_eq!(bump.handlers, []);
}

/// A handler that fails is in the trace with its failure, every time, and
/// with nothing changed or requested.
#[test]
fn a_failing_handler_is_traced_with_its_failure() {
    let (mut world, button, _) = game();
    for _ in 0..2 {
        world.send("fumble", Target::Entity(button), &[]).unwrap();
        world.step();
    }

    let fumbles = world.trace(None, Some("fumble"));
    assert_eq!(fumbles.len(), 2);
    for fumble in &fumbles {
        let handler = &fumble.handlers[0];
        assert_eq!(handler.sent, []);
        assert_eq!(handler.failures.len(), 1);
        let failure = &handler.failures[0];
        assert_eq!(failure.kind, DiagnosticKind::Script);
        assert_eq!(
            (failure.file.as_str(), failure.line),
            ("button.behaviour.nybl", Some(21))
        );
        assert!(failure.message.contains("dropped it"));
    }
    assert_eq!(world.trace(None, Some("bump")), []);
    // The diagnostics still report the line once.
    assert_eq!(world.drain_diagnostics().len(), 1);
}

/// The trace is filtered by entity and by event name, and of a broadcast
/// only the handler runs that touched the entity are returned.
#[test]
fn the_trace_is_filtered_by_entity_and_event() {
    let (mut world, button, lamp) = game();
    let who = [("who", Value::Str("all".into()))];
    world.send("press", Target::Broadcast, &who).unwrap();
    world.step();
    let root = world.root();

    // The broadcast reached the scorekeeper on the root and the button.
    let press = one(world.trace(None, Some("press")));
    let ran: Vec<EntityId> = press
        .handlers
        .iter()
        .map(|handler| handler.entity)
        .collect();
    assert_eq!(ran, [root, button]);
    assert_eq!(
        one(world.trace(Some(button), Some("press"))).handlers.len(),
        1
    );
    // The button's handler sent `score_up` to the root, so the press
    // touched the root through both handlers.
    assert_eq!(
        one(world.trace(Some(root), Some("press"))).handlers.len(),
        2
    );
    assert_eq!(world.trace(Some(lamp), None), []);
    assert_eq!(world.trace(None, Some("no_such_event")), []);
    let names: Vec<String> = world
        .trace(None, None)
        .into_iter()
        .map(|event| event.event)
        .collect();
    assert_eq!(names, ["press", "score_up"]);
    // It serialises as plain JSON.
    let json = serde_json::to_value(world.trace(None, Some("score_up"))).unwrap();
    assert_eq!(json[0]["handlers"][0]["changes"][0]["new"], json!(2));
    assert_eq!(json[0]["cause"]["behaviour"], json!("button"));
}

/// Off by default, and off records nothing.
#[test]
fn tracing_is_off_until_switched_on_and_off_records_nothing() {
    let mut world = load_clean(GAME);
    let button = world.spawn("button", None).unwrap();
    assert!(!world.tracing());

    press(&mut world, button);
    assert_eq!(int(&world, world.root(), "score", "total"), 2);
    assert_eq!(world.trace(None, None), []);

    world.set_tracing(true);
    assert_eq!(world.trace(None, None), [], "nothing from before it was on");
    press(&mut world, button);
    assert_eq!(world.trace(None, None).len(), 2);

    world.set_tracing(false);
    assert_eq!(world.trace(None, None), []);
    press(&mut world, button);
    assert_eq!(world.trace(None, None), []);
    assert_eq!(int(&world, world.root(), "score", "total"), 6);
}

/// The trace is bounded: of each event name it keeps the newest 4,096
/// records, an event and a handler run being one each, and drops the
/// oldest events.
#[test]
fn the_trace_is_bounded_and_keeps_the_newest() {
    let (mut world, button, _) = game();
    // Each press is a `press` and a `score_up`, with a handler run each.
    for _ in 0..3000 {
        press(&mut world, button);
    }

    for name in ["press", "score_up"] {
        let trace = world.trace(None, Some(name));
        let records: usize = trace.iter().map(|event| 1 + event.handlers.len()).sum();
        assert!(records <= 4096, "{records} records of `{name}` kept");
        assert!(records > 4000, "{records} records of `{name}` kept");
        assert_eq!(trace.last().unwrap().tick, 3000);
    }
    let trace = world.trace(None, None);
    let newest = trace.last().unwrap();
    assert_eq!(newest.event, "score_up");
    assert_eq!(newest.id, 6000, "ids count every event delivered");
    assert!(trace.windows(2).all(|pair| pair[0].id < pair[1].id));
}

/// Three watches with a `tick` handler that counts while the watch runs
/// and does nothing while it is stopped; `nudge` starts and stops one.
/// Returns the world, tracing, and the watches.
fn watches() -> (World, [EntityId; 3]) {
    let mut world = load_clean(&[
        (
            "watch.component.ron",
            "(fields: (ticks: (type: Int), running: (type: Bool)))",
        ),
        ("nudge.event.ron", "()"),
        (
            "watch.behaviour.nybl",
            r#"components("watch")

pub fn on_tick(me, event) {
    if me.watch.running {
        me.watch.ticks += 1
    }
    return me
}

pub fn on_nudge(me, event) {
    me.watch.running = !me.watch.running
    return me
}
"#,
        ),
        ("watch.prefab.ron", r#"(behaviours: ["watch"])"#),
    ]);
    let watches = [(); 3].map(|()| world.spawn("watch", None).unwrap());
    world.set_tracing(true);
    (world, watches)
}

fn nudge(world: &mut World, watch: EntityId) {
    world.send("nudge", Target::Entity(watch), &[]).unwrap();
}

fn names(events: &[TraceEvent]) -> Vec<&str> {
    events.iter().map(|event| event.event.as_str()).collect()
}

/// Two minutes of play, at 60 steps a second.
const TWO_MINUTES: usize = 2 * 60 * 60;

/// What happened to an entity is still in the trace minutes later, in a
/// game whose entities handle `tick`: a `tick` handler that changed, asked
/// for and failed nothing leaves no record, so the steps in which nothing
/// happened do not push out the ones in which something did.
#[test]
fn tick_handlers_that_do_nothing_leave_what_happened_in_the_trace() {
    let (mut world, [first, second, _]) = watches();
    // The first watch runs for ten steps. Nothing else ever happens.
    nudge(&mut world, first);
    for _ in 0..10 {
        world.step();
    }
    nudge(&mut world, first);
    for _ in 0..TWO_MINUTES {
        world.step();
    }
    assert_eq!(int(&world, first, "watch", "ticks"), 10);

    let happened = world.trace(Some(first), None);
    let mut expected = vec!["nudge"];
    expected.extend(["tick"; 10]);
    expected.push("nudge");
    assert_eq!(names(&happened), expected);
    let ticks: Vec<u64> = happened.iter().map(|event| event.tick).collect();
    assert_eq!(ticks, [1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    // Nothing happened to the second watch, though its handler ran every
    // step; and of each `tick` only the handler that counted is kept.
    assert_eq!(world.trace(Some(second), None), []);
    for tick in world.trace(None, Some("tick")) {
        let ran: Vec<EntityId> = tick.handlers.iter().map(|ran| ran.entity).collect();
        assert_eq!(ran, [first], "tick {}", tick.tick);
    }
}

/// A handler that changes something every step fills only the records of
/// its own event: what else happened, however long ago, stays.
#[test]
fn a_busy_event_does_not_push_other_events_out_of_the_trace() {
    let (mut world, [first, second, _]) = watches();
    nudge(&mut world, first);
    nudge(&mut world, second);
    world.step();
    nudge(&mut world, second);
    // The first watch counts every step from here on.
    for _ in 0..TWO_MINUTES {
        world.step();
    }

    let happened = world.trace(Some(second), None);
    assert_eq!(names(&happened), ["nudge", "nudge"]);
    assert_eq!((happened[0].tick, happened[1].tick), (1, 2));
    // The busy event is bounded, and keeps its newest.
    let ticks = world.trace(None, Some("tick"));
    let records: usize = ticks.iter().map(|event| 1 + event.handlers.len()).sum();
    assert!(records <= 4096, "{records} records of `tick` kept");
    assert!(records > 4000, "{records} records of `tick` kept");
    assert_eq!(ticks.last().unwrap().tick, world.tick());
    // Everything is still oldest first.
    let all = world.trace(None, None);
    assert!(all.windows(2).all(|pair| pair[0].id < pair[1].id));
    assert_eq!(all.len(), ticks.len() + 3);
}
