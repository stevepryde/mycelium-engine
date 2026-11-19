//! Nybl behaviour hosting and handlers (issue #4).

mod common;

use common::{int, load, load_clean};
use mycelium_core::{DiagnosticKind, Target, Value, World};

const COUNTER: (&str, &str) = (
    "counter.component.ron",
    "(fields: (n: (type: Int, default: 5), seen: (type: Int), label: (type: Str)))",
);
const THING: (&str, &str) = ("thing.prefab.ron", "(components: (transform: ()))");
const POKE: (&str, &str) = (
    "poke.event.ron",
    "(payload: (which: (type: Int), other: (type: Entity)))",
);
const OK: (&str, &str) = ("ok.event.ron", "()");

fn poke(world: &mut World, which: i64) {
    world
        .send("poke", Target::Broadcast, &[("which", Value::Int(which))])
        .unwrap();
    world.step();
}

const FRAGILE: &str = r#"components("counter")

pub fn on_poke(me, event) {
    me.counter.n = 99
    set(event.other, "counter", "n", 50)
    send("ok")
    spawn("thing")
    let drawn = random()
    panic("half way")
    me.counter.n = 100
    return me
}

pub fn on_ok(me, event) {
    me.counter.seen += 1
    return me
}
"#;

/// WORLD-8, issue #4: a handler that raises an error half way through
/// leaves its entity's components as they were before the call, and
/// nothing else it asked for happens either.
#[test]
fn a_handler_that_fails_half_way_changes_nothing() {
    let files = [
        COUNTER,
        THING,
        POKE,
        OK,
        ("fragile.behaviour.nybl", FRAGILE),
        ("fragile.prefab.ron", "(behaviours: [\"fragile\"])"),
        ("bystander.prefab.ron", "(components: (counter: (n: 7)))"),
    ];
    let mut world = load_clean(&files);
    let fragile = world.spawn("fragile", None).unwrap();
    let bystander = world.spawn("bystander", None).unwrap();
    let before = world.entities().count();

    world
        .send(
            "poke",
            Target::Entity(fragile),
            &[("other", Value::Entity(Some(bystander)))],
        )
        .unwrap();
    world.step();

    assert_eq!(
        int(&world, fragile, "counter", "n"),
        5,
        "the handler's own change"
    );
    assert_eq!(
        int(&world, bystander, "counter", "n"),
        7,
        "its change to another entity"
    );
    assert_eq!(
        int(&world, fragile, "counter", "seen"),
        0,
        "the event it sent"
    );
    assert_eq!(world.entities().count(), before, "the entity it spawned");

    let diagnostics = world.drain_diagnostics();
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(report.kind, DiagnosticKind::Script);
    assert_eq!(report.file, "fragile.behaviour.nybl");
    assert_eq!(report.line, Some(9));
    assert!(report.message.contains("half way"), "{}", report.message);

    // The random draw it made is undone too: the stream continues as in a
    // world where the handler never ran.
    let mut untouched = load_clean(&files);
    assert_eq!(world.random(), untouched.random());

    // The game continues, and so does that script.
    world.send("ok", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(int(&world, fragile, "counter", "seen"), 1);
    assert_eq!(world.drain_diagnostics(), []);
}

/// WORLD-8, issue #4: a failure is reported once per source location.
#[test]
fn a_failure_is_reported_once_per_source_location() {
    let script = r#"components("counter")

pub fn on_poke(me, event) {
    if event.which == 1 {
        panic("first place")
    }
    if event.which == 2 {
        panic("second place")
    }
    me.counter.seen += 1
    return me
}
"#;
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        ("flaky.behaviour.nybl", script),
        ("flaky.prefab.ron", "(behaviours: [\"flaky\"])"),
    ]);
    let flaky = world.spawn("flaky", None).unwrap();

    for _ in 0..5 {
        poke(&mut world, 1);
    }
    let lines: Vec<_> = world
        .drain_diagnostics()
        .iter()
        .map(|report| report.line)
        .collect();
    assert_eq!(lines, [Some(5)]);

    // A different location is a different report; the first stays quiet.
    poke(&mut world, 2);
    poke(&mut world, 1);
    poke(&mut world, 2);
    let lines: Vec<_> = world
        .drain_diagnostics()
        .iter()
        .map(|report| report.line)
        .collect();
    assert_eq!(lines, [Some(8)]);

    // Through all of it the game kept running.
    poke(&mut world, 0);
    assert_eq!(int(&world, flaky, "counter", "seen"), 1);
}

/// ARCH-4, issue #4: a runaway script ends with a diagnostic, not a hang,
/// and the handlers after it still run.
#[test]
fn a_runaway_script_is_stopped_and_reported() {
    let script = r#"components("counter")

fn dive(depth) {
    return dive(depth + 1)
}

pub fn on_poke(me, event) {
    me.counter.n = 1
    if event.which == 1 {
        while true {
            me.counter.n += 1
        }
    }
    if event.which == 2 {
        dive(0)
    }
    return me
}

pub fn on_ok(me, event) {
    me.counter.seen += 1
    return me
}
"#;
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        OK,
        ("runaway.behaviour.nybl", script),
        ("runaway.prefab.ron", "(behaviours: [\"runaway\"])"),
    ]);
    let runaway = world.spawn("runaway", None).unwrap();

    // An endless loop and an endless recursion, each in a step that also
    // carries an ordinary event behind it.
    for which in [1, 2] {
        world
            .send("poke", Target::Broadcast, &[("which", Value::Int(which))])
            .unwrap();
        world.send("ok", Target::Broadcast, &[]).unwrap();
        world.step();

        let diagnostics = world.drain_diagnostics();
        let [report] = diagnostics.as_slice() else {
            panic!("expected one report, got {diagnostics:?}");
        };
        assert_eq!(report.kind, DiagnosticKind::Script);
        assert_eq!(report.file, "runaway.behaviour.nybl");
        assert!(report.line.is_some());
        assert_eq!(
            int(&world, runaway, "counter", "n"),
            5,
            "a stopped handler changes nothing"
        );
        assert_eq!(int(&world, runaway, "counter", "seen"), which);
    }
}

/// ARCH-4: a script that never finishes loading is stopped the same way.
#[test]
fn a_script_that_runs_away_while_loading_is_reported() {
    let (world, diagnostics) = load(&[("spin.behaviour.nybl", "const N = 1\nwhile true {\n}\n")]);
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(
        (report.kind, report.file.as_str()),
        (DiagnosticKind::Content, "spin.behaviour.nybl")
    );
    assert!(!world.definitions().behaviours.contains_key("spin"));
}

/// WORLD-6: a handler receives its entity's declared components and the
/// event payload, and its changes are applied when it returns.
#[test]
fn a_handler_receives_its_components_and_the_payload() {
    let script = r#"components("counter", "transform")

pub fn on_poke(me, event) {
    me.counter.n = me.counter.n * 10 + event.which
    let id = me.id
    me.counter.label = "entity {id}"
    me.transform.position.x += 2.5
    return me
}
"#;
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        ("reader.behaviour.nybl", script),
        // The prefab gives neither component: the behaviour's declaration
        // does, with declared defaults.
        ("reader.prefab.ron", "(behaviours: [\"reader\"])"),
    ]);
    let reader = world.spawn("reader", None).unwrap();
    assert_eq!(int(&world, reader, "counter", "n"), 5);

    poke(&mut world, 3);

    assert_eq!(int(&world, reader, "counter", "n"), 53);
    assert_eq!(
        world.field(reader, "counter", "label"),
        Some(&Value::Str(format!("entity {reader}")))
    );
    assert_eq!(
        world.field(reader, "transform", "position"),
        Some(&Value::Vec2(2.5, 0.0))
    );
}

/// WORLD-1, WORLD-6: what a handler returns is validated against the
/// declarations, and a handler that does not return its components is told
/// so instead of silently changing nothing.
#[test]
fn what_a_handler_returns_is_validated() {
    let script = r#"components("counter")

pub fn on_poke(me, event) {
    me.counter.seen = 1
    if event.which == 1 {
        me.counter.n = "many"
        return me
    }
    if event.which == 2 {
        me.counter.n = 2.5
        return me
    }
    me.counter.n = 3
}
"#;
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        ("sloppy.behaviour.nybl", script),
        ("sloppy.prefab.ron", "(behaviours: [\"sloppy\"])"),
    ]);
    let sloppy = world.spawn("sloppy", None).unwrap();

    // A wrong type, reported at the handler.
    poke(&mut world, 1);
    let diagnostics = world.drain_diagnostics();
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(
        (report.kind, report.file.as_str(), report.line),
        (DiagnosticKind::Script, "sloppy.behaviour.nybl", Some(3))
    );
    assert!(report.message.contains("counter.n"), "{}", report.message);

    // A float for an Int, then no `return me` at all. In every case the
    // entity keeps what it had.
    poke(&mut world, 2);
    poke(&mut world, 0);
    assert_eq!(int(&world, sloppy, "counter", "n"), 5);
    assert_eq!(int(&world, sloppy, "counter", "seen"), 0);
}

/// A handler that forgets `return me` is reported with what to do.
#[test]
fn a_handler_that_returns_nothing_is_reported() {
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        (
            "forgetful.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = 3\n}\n",
        ),
        ("forgetful.prefab.ron", "(behaviours: [\"forgetful\"])"),
    ]);
    world.spawn("forgetful", None).unwrap();
    poke(&mut world, 0);
    let diagnostics = world.drain_diagnostics();
    let [report] = diagnostics.as_slice() else {
        panic!("expected one report, got {diagnostics:?}");
    };
    assert_eq!(
        (report.kind, report.line),
        (DiagnosticKind::Script, Some(3))
    );
    assert!(report.message.contains("return me"), "{}", report.message);
}

/// WORLD-1, WORLD-7: a request with a value that does not match its
/// declaration fails the handler at the line that made it.
#[test]
fn a_request_that_does_not_match_a_declaration_fails_at_its_line() {
    let script = r#"components("counter")

pub fn on_poke(me, event) {
    me.counter.seen = 1
    if event.which == 1 {
        send("poke", {"which": "one"})
    }
    if event.which == 2 {
        send("poke", {"whch": 1})
    }
    if event.which == 3 {
        send("shout")
    }
    if event.which == 4 {
        set(me.id, "counter", "n", "many")
    }
    if event.which == 5 {
        spawn("thing", {"transform": {"position": 3}})
    }
    if event.which == 6 {
        spawn("nothing")
    }
    if event.which == 7 {
        send("tick")
    }
    return me
}
"#;
    let mut world = load_clean(&[
        COUNTER,
        THING,
        POKE,
        ("careless.behaviour.nybl", script),
        ("careless.prefab.ron", "(behaviours: [\"careless\"])"),
    ]);
    let careless = world.spawn("careless", None).unwrap();
    let before = world.entities().count();

    for (which, line) in [(1, 6), (2, 9), (3, 12), (4, 15), (5, 18), (6, 21), (7, 24)] {
        poke(&mut world, which);
        let diagnostics = world.drain_diagnostics();
        let [report] = diagnostics.as_slice() else {
            panic!("case {which}: expected one report, got {diagnostics:?}");
        };
        assert_eq!(
            (report.kind, report.file.as_str(), report.line),
            (
                DiagnosticKind::Script,
                "careless.behaviour.nybl",
                Some(line)
            ),
            "case {which}: {}",
            report.message
        );
    }
    assert_eq!(int(&world, careless, "counter", "seen"), 0);
    assert_eq!(world.entities().count(), before);
}

/// ARCH-3, ARCH-4, WORLD-10: a script cannot keep state outside the world
/// or reach randomness the engine does not seed, and a handler must name a
/// declared event.
#[test]
fn a_script_that_steps_outside_the_sandbox_does_not_load() {
    let cases = [
        // State in the script instance: lost on reload, never saved.
        (
            "let total = 0\npub fn on_tick(me, event) {\n    return me\n}\n",
            1,
        ),
        // Nybl's own random generator, which the world's seed does not drive.
        (
            "pub fn on_tick(me, event) {\n    let roll = rand(6)\n    return me\n}\n",
            2,
        ),
        ("pub fn on_tik(me, event) {\n    return me\n}\n", 1),
        ("pub fn on_tick(me) {\n    return me\n}\n", 1),
        ("components(\"helth\")\n", 1),
        // World access while loading, before there is a handler call.
        ("const START = time()\n", 1),
    ];
    for (script, line) in cases {
        let (world, diagnostics) = load(&[COUNTER, ("probe.behaviour.nybl", script)]);
        let [report] = diagnostics.as_slice() else {
            panic!("expected one report for {script:?}, got {diagnostics:?}");
        };
        assert_eq!(
            (report.kind, report.file.as_str(), report.line),
            (DiagnosticKind::Content, "probe.behaviour.nybl", Some(line)),
            "{script:?}: {}",
            report.message
        );
        assert!(!world.definitions().behaviours.contains_key("probe"));
    }
}

/// WORLD-4: a behaviour is one file attached by prefabs, and serves every
/// entity it is attached to with that entity's own components.
#[test]
fn one_behaviour_serves_every_entity_it_is_attached_to() {
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        (
            "adder.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n += event.which\n    return me\n}\n",
        ),
        (
            "small.prefab.ron",
            "(components: (counter: (n: 1)), behaviours: [\"adder\"])",
        ),
        (
            "large.prefab.ron",
            "(components: (counter: (n: 100)), behaviours: [\"adder\"])",
        ),
        (
            "pair.prefab.ron",
            "(children: [(prefab: \"small\"), (prefab: \"large\")])",
        ),
    ]);
    let pair = world.spawn("pair", None).unwrap();
    let [small, large] = world.children(pair) else {
        panic!("the pair should have two children");
    };
    let (small, large) = (*small, *large);

    poke(&mut world, 4);

    assert_eq!(int(&world, small, "counter", "n"), 5);
    assert_eq!(int(&world, large, "counter", "n"), 104);
}

/// The host API a script reads the world through: hierarchy, queries and
/// the seeded random stream.
#[test]
fn a_script_reads_the_hierarchy_and_draws_bounded_randoms() {
    let script = r#"components("report")

pub fn on_poke(me, event) {
    let kids = children(me.id)
    me.report.kids = kids
    me.report.parent_of_first = parent(kids[0])
    me.report.own_parent = parent(me.id)
    me.report.found = find("report", "transform")
    me.report.scene = scene()
    me.report.grandchild = spawn_child(kids[1], "leaf")
    let rolls = []
    for i in range(200) {
        rolls.push(random_int(3, 6))
    }
    me.report.rolls = rolls
    me.report.fraction = random_range(10, 20)
    return me
}
"#;
    let mut world = load_clean(&[
        POKE,
        (
            "report.component.ron",
            "(fields: (kids: (type: List(Entity)), parent_of_first: (type: Entity), own_parent: (type: Entity), found: (type: List(Entity)), scene: (type: Entity), grandchild: (type: Entity), rolls: (type: List(Int)), fraction: (type: Float)))",
        ),
        ("reporter.behaviour.nybl", script),
        (
            "leaf.prefab.ron",
            "(components: (report: (), transform: ()))",
        ),
        (
            "top.prefab.ron",
            "(behaviours: [\"reporter\"], children: [(prefab: \"leaf\"), (components: (transform: ()))])",
        ),
    ]);
    let top = world.spawn("top", None).unwrap();
    let kids = world.children(top).to_vec();

    poke(&mut world, 0);
    assert_eq!(world.drain_diagnostics(), []);

    let field = |name: &str| world.field(top, "report", name).unwrap().clone();
    let entities = |ids: &[_]| Value::List(ids.iter().map(|id| Value::Entity(Some(*id))).collect());
    assert_eq!(field("kids"), entities(&kids));
    assert_eq!(field("parent_of_first"), Value::Entity(Some(top)));
    assert_eq!(field("own_parent"), Value::Entity(None));
    // Only the first child had both components when the handler ran.
    assert_eq!(field("found"), entities(&kids[..1]));
    assert_eq!(field("scene"), Value::Entity(None));
    let grandchild = field("grandchild").as_entity().unwrap();
    assert_eq!(world.parent(grandchild), Some(kids[1]));

    // random_int(3, 6) is 3, 4 or 5, and over 200 draws it is each of them.
    let mut rolls: Vec<i64> = field("rolls")
        .as_list()
        .unwrap()
        .iter()
        .map(|roll| roll.as_i64().unwrap())
        .collect();
    assert_eq!(rolls.len(), 200);
    rolls.sort_unstable();
    rolls.dedup();
    assert_eq!(rolls, [3, 4, 5]);
    let fraction = field("fraction").as_f64().unwrap();
    assert!((10.0..20.0).contains(&fraction), "{fraction}");
}

/// An entity a handler has asked for can be the parent of another it asks
/// for, as it can be the target of `set` and `send_to`: every request is
/// applied in order once the handler returns.
#[test]
fn a_handler_may_spawn_a_child_under_an_entity_it_just_spawned() {
    let mut world = load_clean(&[
        COUNTER,
        THING,
        POKE,
        (
            "maker.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_poke(me, event) {\n    let outer = spawn(\"thing\")\n    let inner = spawn_child(outer, \"thing\")\n    me.counter.n = outer\n    me.counter.seen = spawn_child(inner, \"thing\")\n    return me\n}\n",
        ),
        ("maker.prefab.ron", "(behaviours: [\"maker\"])"),
    ]);
    let maker = world.spawn("maker", None).unwrap();
    poke(&mut world, 0);

    assert_eq!(world.drain_diagnostics(), []);
    let id = |field| mycelium_core::EntityId(int(&world, maker, "counter", field) as u64);
    let (outer, innermost) = (id("n"), id("seen"));
    let [inner] = world.children(outer)[..] else {
        panic!("the outer entity has one child");
    };
    assert_eq!(world.children(inner), [innermost]);
    assert_eq!(world.parent(innermost), Some(inner));
}

/// Scripts cannot send what the engine declares: not the events of its
/// built-in systems, and not an event the embedding app declared from Rust.
/// The handler that tries fails at that line, and no such event arrives.
#[test]
fn a_script_cannot_send_an_event_the_engine_declares() {
    let script = r#"components("counter")

pub fn on_poke(me, event) {
    if event.which == 1 {
        send_to(me.id, "timer")
    }
    if event.which == 2 {
        send_to(me.id, "collision", {"other": me.id})
    }
    if event.which == 3 {
        send("quake")
    }
    return me
}

pub fn on_timer(me, event) {
    me.counter.seen += 1
    return me
}

pub fn on_collision(me, event) {
    me.counter.seen += 1
    return me
}

pub fn on_quake(me, event) {
    me.counter.seen += 1
    return me
}
"#;
    let mut world = World::new(1);
    world
        .declare_event(mycelium_core::RecordDef::builtin(
            "quake",
            "The ground shook.",
            Vec::new(),
        ))
        .unwrap();
    assert!(world.load_project(&common::source(&[
        COUNTER,
        POKE,
        ("forger.behaviour.nybl", script),
        ("forger.prefab.ron", "(behaviours: [\"forger\"])"),
    ])));
    let forger = world.spawn("forger", None).unwrap();

    for (which, line) in [(1, 5), (2, 8), (3, 11)] {
        poke(&mut world, which);
        let diagnostics = world.drain_diagnostics();
        let [report] = diagnostics.as_slice() else {
            panic!("expected one report, got {diagnostics:?}");
        };
        assert_eq!(report.kind, DiagnosticKind::Script);
        assert_eq!(report.line, Some(line));
        assert!(report.message.contains("engine"), "{}", report.message);
    }
    world.step();
    assert_eq!(int(&world, forger, "counter", "seen"), 0);
}
