//! Modules and wiring (issue #7; WORLD-5, WORLD-20, WORLD-21).

mod common;

use std::collections::BTreeSet;

use common::{int, load, load_clean, source};
use mycelium_core::{Diagnostic, DiagnosticKind, Target, WiringCycle, WiringStep, World};

const COUNTER: (&str, &str) = (
    "counter.component.ron",
    "(fields: (n: (type: Int, default: 5)))",
);
const POKE: (&str, &str) = ("poke.event.ron", "()");

fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

/// The reports about `file`, as (kind, line).
fn about(diagnostics: &[Diagnostic], file: &str) -> Vec<(DiagnosticKind, Option<u32>)> {
    diagnostics
        .iter()
        .filter(|report| report.file == file)
        .map(|report| (report.kind, report.line))
        .collect()
}

/// WORLD-5: behaviours share code through modules, and a module may import
/// another.
#[test]
fn a_behaviour_calls_functions_from_the_modules_it_imports() {
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        (
            "feature/maths.module.nybl",
            "use scale\n\nconst STEP = 3\n\nfn grow(n) {\n    return double(n) + STEP\n}\n",
        ),
        ("scale.module.nybl", "fn double(n) {\n    return n * 2\n}\n"),
        (
            "grower.behaviour.nybl",
            "use maths\n\ncomponents(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = grow(me.counter.n)\n    return me\n}\n",
        ),
        ("grower.prefab.ron", "(behaviours: [\"grower\"])"),
    ]);
    let grower = world.spawn("grower", None).unwrap();
    world.send("poke", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(int(&world, grower, "counter", "n"), 13);
    assert_eq!(world.drain_diagnostics(), []);

    // Both modules are part of what the behaviour derives from.
    let defs = world.definitions();
    assert_eq!(
        defs.behaviours["grower"].modules,
        names(&["maths", "scale"])
    );
    assert_eq!(defs.modules["maths"].imports, names(&["scale"]));
    assert_eq!(defs.modules["maths"].file, "feature/maths.module.nybl");
}

/// WORLD-5: a behaviour never imports another behaviour.
#[test]
fn a_behaviour_cannot_import_a_behaviour() {
    let (world, diagnostics) = load(&[
        COUNTER,
        POKE,
        ("helper.behaviour.nybl", "fn shared() {\n    return 1\n}\n"),
        (
            "greedy.behaviour.nybl",
            "components(\"counter\")\nuse helper\n\npub fn on_poke(me, event) {\n    me.counter.n = shared()\n    return me\n}\n",
        ),
        (
            "sneaky.module.nybl",
            "use helper\n\nfn relay() {\n    return shared()\n}\n",
        ),
    ]);
    assert_eq!(
        about(&diagnostics, "greedy.behaviour.nybl"),
        [(DiagnosticKind::Content, Some(2))]
    );
    assert!(diagnostics[0].message.contains("behaviour"));
    // Nor can a module be the way round.
    assert_eq!(
        about(&diagnostics, "sneaky.module.nybl"),
        [(DiagnosticKind::Content, Some(1))]
    );
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    assert!(!world.definitions().behaviours.contains_key("greedy"));
    assert!(!world.definitions().modules.contains_key("sneaky"));
}

/// A module holds no state: a top-level `let`, or anything else that would
/// run when it is imported, does not load. Neither does what imports it.
#[test]
fn a_module_with_state_does_not_load() {
    let (world, diagnostics) = load(&[
        COUNTER,
        POKE,
        (
            "tally.module.nybl",
            "const START = 1\nlet total = 0\n\nfn add(n) {\n    total += n\n    return total\n}\n",
        ),
        (
            "eager.module.nybl",
            "fn ready() {\n    return true\n}\n\nready()\n",
        ),
        (
            "user.behaviour.nybl",
            "\n\nuse tally\n\npub fn on_poke(me, event) {\n    return me\n}\n",
        ),
    ]);
    assert_eq!(
        about(&diagnostics, "tally.module.nybl"),
        [(DiagnosticKind::Content, Some(2))]
    );
    assert_eq!(
        about(&diagnostics, "eager.module.nybl"),
        [(DiagnosticKind::Content, Some(5))]
    );
    assert_eq!(
        about(&diagnostics, "user.behaviour.nybl"),
        [(DiagnosticKind::Content, Some(3))]
    );
    assert!(world.definitions().modules.is_empty());
    assert!(world.definitions().behaviours.is_empty());
}

/// Issue #7, WORLD-20: event and ask names in a script are literal. A
/// computed name fails to load, with file and line.
#[test]
fn a_computed_event_or_ask_name_fails_to_load_with_file_and_line() {
    let (world, diagnostics) = load(&[
        COUNTER,
        POKE,
        ("ok.event.ron", "()"),
        ("size.ask.ron", "(answer: (type: Int))"),
        (
            "computed.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_poke(me, event) {\n    let name = \"o\" + \"k\"\n    send(name)\n    return me\n}\n",
        ),
        (
            "addressed.behaviour.nybl",
            "pub fn on_poke(me, event) {\n    send_to(me.id, pick())\n    return me\n}\n\nfn pick() {\n    return \"ok\"\n}\n",
        ),
        (
            "curious.behaviour.nybl",
            "const ASK = \"size\"\n\npub fn on_poke(me, event) {\n    let size = ask(me.id,\n        ASK)\n    return me\n}\n",
        ),
        ("relay.module.nybl", "fn relay(name) {\n    send(name)\n}\n"),
        (
            "literal.behaviour.nybl",
            "pub fn on_poke(me, event) {\n    send(\"ok\")\n    return me\n}\n",
        ),
    ]);
    assert_eq!(
        about(&diagnostics, "computed.behaviour.nybl"),
        [(DiagnosticKind::Content, Some(5))]
    );
    assert_eq!(
        about(&diagnostics, "addressed.behaviour.nybl"),
        [(DiagnosticKind::Content, Some(2))]
    );
    assert_eq!(
        about(&diagnostics, "curious.behaviour.nybl"),
        [(DiagnosticKind::Content, Some(4))]
    );
    assert_eq!(
        about(&diagnostics, "relay.module.nybl"),
        [(DiagnosticKind::Content, Some(2))]
    );
    assert_eq!(diagnostics.len(), 4, "{diagnostics:?}");
    let loaded: Vec<&String> = world.definitions().behaviours.keys().collect();
    assert_eq!(loaded, ["literal"]);
    assert!(world.definitions().modules.is_empty());
}

const ALARM: (&str, &str) = ("alarm.event.ron", "()");
const QUIET: (&str, &str) = ("quiet.event.ron", "()");
const MOOD: (&str, &str) = ("mood.ask.ron", "(answer: (type: Str))");

/// WORLD-20, WORLD-16: the wiring is read from each script and the modules
/// it imports, and can be queried: who handles and sends each event, who
/// answers and puts each ask.
#[test]
fn the_wiring_is_read_from_scripts_and_their_modules() {
    let world = load_clean(&[
        POKE,
        ALARM,
        QUIET,
        MOOD,
        (
            "bell.module.nybl",
            "fn ring(who) {\n    send_to(who, \"alarm\")\n}\n\nfn mood_of(who) {\n    return ask(who, \"mood\")\n}\n",
        ),
        (
            "sentry.behaviour.nybl",
            "use bell as b\n\npub fn on_poke(me, event) {\n    watch(me)\n    return me\n}\n\npub fn on_quiet(me, event) {\n    return me\n}\n\nfn watch(me) {\n    if b.mood_of(me.id) == \"wary\" {\n        b.ring(me.id)\n    }\n}\n",
        ),
        (
            "crowd.behaviour.nybl",
            "pub fn on_alarm(me, event) {\n    send(\"quiet\")\n    return me\n}\n\npub fn answer_mood(me, params) {\n    return \"wary\"\n}\n",
        ),
    ]);
    let wiring = world.wiring();
    assert_eq!(wiring.events["poke"].handled_by, names(&["sentry"]));
    assert_eq!(wiring.events["poke"].sent_by, names(&[]));
    assert_eq!(wiring.events["alarm"].sent_by, names(&["sentry"]));
    assert_eq!(wiring.events["alarm"].handled_by, names(&["crowd"]));
    assert_eq!(wiring.events["quiet"].sent_by, names(&["crowd"]));
    assert_eq!(wiring.events["quiet"].handled_by, names(&["sentry"]));
    assert_eq!(wiring.asks["mood"].put_by, names(&["sentry"]));
    assert_eq!(wiring.asks["mood"].answered_by, names(&["crowd"]));
    // An engine event nobody handles is still listed.
    assert_eq!(wiring.events["tick"].handled_by, names(&[]));

    // Each behaviour's own side, handler by handler: `on_quiet` sends
    // nothing, so poke -> alarm -> quiet is a chain and not a cycle.
    let sentry = &world.definitions().behaviours["sentry"];
    assert_eq!(sentry.sends["poke"], names(&["alarm"]));
    assert_eq!(sentry.sends["quiet"], names(&[]));
    assert_eq!(sentry.puts, names(&["mood"]));
    assert_eq!(sentry.modules, names(&["bell"]));
    let crowd = &world.definitions().behaviours["crowd"];
    assert_eq!(crowd.answers, names(&["mood"]));
    assert_eq!(wiring.cycles, []);
}

fn step(event: &str, behaviour: &str) -> WiringStep {
    WiringStep {
        event: event.to_string(),
        behaviour: behaviour.to_string(),
    }
}

const PING: (&str, &str) = ("ping.event.ron", "()");
const PONG: (&str, &str) = ("pong.event.ron", "()");
const PINGER: (&str, &str) = (
    "pinger.behaviour.nybl",
    "pub fn on_ping(me, event) {\n    send(\"pong\")\n    return me\n}\n",
);
const PONGER_QUIET: &str = "\npub fn on_pong(me, event) {\n    return me\n}\n";
const PONGER_LOUD: &str = "\npub fn on_pong(me, event) {\n    send(\"ping\")\n    return me\n}\n";

/// Issue #7, WORLD-21: saving a script that closes a cycle in the wiring
/// reports the cycle, with its path, before any event is sent.
#[test]
fn a_change_that_closes_a_cycle_reports_the_cycle_and_its_path() {
    let before = [
        PING,
        PONG,
        PINGER,
        ("ponger.behaviour.nybl", PONGER_QUIET),
        ("pair.prefab.ron", "(behaviours: [\"pinger\", \"ponger\"])"),
    ];
    let mut world = World::new(1);
    assert!(world.load_project(&source(&before)));
    world.spawn("pair", None).unwrap();
    assert_eq!(world.drain_diagnostics(), [], "ping -> pong ends there");
    assert_eq!(world.wiring().cycles, []);

    let mut after = before;
    after[3] = ("ponger.behaviour.nybl", PONGER_LOUD);
    let report = world.reload(&source(&after), &["ponger.behaviour.nybl".to_string()]);
    assert_eq!(report.failed, [], "a cycle is reported, not rejected");
    assert_eq!(world.tick(), 0, "no step has run, so no event was sent");

    let cycle = WiringCycle {
        steps: vec![step("ping", "pinger"), step("pong", "ponger")],
    };
    assert_eq!(world.wiring().cycles, [cycle]);
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Wiring);
    // Reported at the handler in the script that was just saved.
    assert_eq!(diagnostics[0].file, "ponger.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(2));
    let message = &diagnostics[0].message;
    let (ping, pong) = (message.find("ping").unwrap(), message.find("pong").unwrap());
    assert!(ping < pong, "the path starts at ping: {message}");
    assert!(message.contains("pinger") && message.contains("ponger"));

    // The cycle is news once. Saving the other script again adds nothing.
    let report = world.reload(&source(&after), &["pinger.behaviour.nybl".to_string()]);
    assert_eq!(report.failed, []);
    assert_eq!(world.drain_diagnostics(), []);

    // The run-time bound still holds: the game keeps running.
    world.send("ping", Target::Broadcast, &[]).unwrap();
    world.step();
    let dropped = world.drain_diagnostics();
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0].kind, DiagnosticKind::EventDropped);
}

/// WORLD-21: a cycle already there when the game loads is reported by the
/// load, and a handler that sends its own event is a cycle of one step.
#[test]
fn a_load_reports_the_cycles_it_introduces() {
    let (world, diagnostics) = load(&[
        PING,
        PONG,
        PINGER,
        ("ponger.behaviour.nybl", PONGER_LOUD),
        (
            "spreader.behaviour.nybl",
            "pub fn on_ping(me, event) {\n    return me\n}\n\npub fn on_pong(me, event) {\n    send(\"pong\")\n    return me\n}\n",
        ),
    ]);
    let kinds: Vec<DiagnosticKind> = diagnostics.iter().map(|report| report.kind).collect();
    assert_eq!(kinds, [DiagnosticKind::Wiring; 2], "{diagnostics:?}");
    assert_eq!(
        world.wiring().cycles,
        [
            WiringCycle {
                steps: vec![step("ping", "pinger"), step("pong", "ponger")],
            },
            // `spreader` also handles ping, but that handler sends nothing:
            // only its pong handler is on a cycle.
            WiringCycle {
                steps: vec![step("pong", "spreader")],
            },
        ]
    );
}

/// A failure inside a module is reported against the module's own file.
#[test]
fn a_failure_in_a_module_is_reported_at_the_module() {
    let mut world = load_clean(&[
        COUNTER,
        POKE,
        (
            "lib/risky.module.nybl",
            "fn check(n) {\n    if n > 0 {\n        panic(\"too big\")\n    }\n    return n\n}\n",
        ),
        (
            "careful.behaviour.nybl",
            "use risky\ncomponents(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = check(me.counter.n) + 1\n    return me\n}\n",
        ),
        ("careful.prefab.ron", "(behaviours: [\"careful\"])"),
    ]);
    let careful = world.spawn("careful", None).unwrap();
    world.send("poke", Target::Broadcast, &[]).unwrap();
    world.step();
    let diagnostics = world.drain_diagnostics();
    assert_eq!(
        about(&diagnostics, "lib/risky.module.nybl"),
        [(DiagnosticKind::Script, Some(3))]
    );
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(int(&world, careful, "counter", "n"), 5);
}
