//! Input actions as world state, and the window settings in `game.ron`
//! (issue #11; WORLD-9, WORLD-12).

mod common;

use common::{float, int, load, load_clean};
use mycelium_core::{DiagnosticKind, Value};

const GAME: (&str, &str) = (
    "game.ron",
    r##"(
    actions: (
        jump: ["Space", "PadSouth"],
        steer: ["GamepadLeftStickX"],
    ),
    canvas: (320, 180),
    background: "#10a0ff",
)"##,
);
const PILOT: (&str, &str) = (
    "pilot.component.ron",
    "(fields: (pressed: (type: Int), released: (type: Int), held: (type: Bool), steer: (type: Float), last: (type: Str)))",
);
const PILOT_SCRIPT: (&str, &str) = (
    "pilot.behaviour.nybl",
    r#"components("pilot")

pub fn on_action_pressed(me, event) {
    me.pilot.pressed += 1
    me.pilot.last = event.action
    return me
}

pub fn on_action_released(me, event) {
    me.pilot.released += 1
    me.pilot.last = event.action
    return me
}

pub fn on_tick(me, event) {
    me.pilot.held = action_held("jump")
    me.pilot.steer = action_value("steer")
    return me
}
"#,
);
const PILOT_PREFAB: (&str, &str) = ("pilot.prefab.ron", "(behaviours: [\"pilot\"])");

/// Issue #11: actions are bound in RON, and the bindings are the client's
/// to interpret, so they are kept as written. WORLD-16: they are queryable.
#[test]
fn game_ron_declares_actions_and_window_settings() {
    let world = load_clean(&[GAME]);
    let settings = &world.definitions().settings;
    assert_eq!(settings.actions["jump"], ["Space", "PadSouth"]);
    assert_eq!(settings.actions["steer"], ["GamepadLeftStickX"]);
    assert_eq!(settings.actions.len(), 2);
    assert_eq!(settings.canvas, (320, 180));
    assert_eq!(settings.background, "#10a0ff");
}

/// WORLD-9, WORLD-12: pressing and releasing an action sends its event
/// once each, and a handler reads whether it is held and its analog value.
#[test]
fn pressing_and_releasing_an_action_sends_one_event_each() {
    let mut world = load_clean(&[GAME, PILOT, PILOT_SCRIPT, PILOT_PREFAB]);
    let pilot = world.spawn("pilot", None).unwrap();
    let counts = |world: &mycelium_core::World| {
        (
            int(world, pilot, "pilot", "pressed"),
            int(world, pilot, "pilot", "released"),
            world.field(pilot, "pilot", "held").cloned(),
        )
    };

    world.step();
    assert_eq!(counts(&world), (0, 0, Some(Value::Bool(false))));

    // Pressed: one event, and held from then on, however often the app
    // repeats the same state.
    world.set_action("jump", true, 1.0);
    world.step();
    assert_eq!(counts(&world), (1, 0, Some(Value::Bool(true))));
    assert_eq!(
        world.field(pilot, "pilot", "last"),
        Some(&Value::Str("jump".to_string()))
    );
    world.set_action("jump", true, 1.0);
    world.step();
    world.step();
    assert_eq!(counts(&world), (1, 0, Some(Value::Bool(true))));

    // Released: one event.
    world.set_action("jump", false, 0.0);
    world.step();
    assert_eq!(counts(&world), (1, 1, Some(Value::Bool(false))));
    world.set_action("jump", false, 0.0);
    world.step();
    assert_eq!(counts(&world), (1, 1, Some(Value::Bool(false))));

    // An axis moves without being pressed: the value is read, no event.
    world.set_action("steer", false, 0.25);
    world.step();
    assert_eq!(float(&world, pilot, "pilot", "steer"), 0.25);
    assert_eq!(counts(&world), (1, 1, Some(Value::Bool(false))));

    assert_eq!(world.drain_diagnostics(), []);
}

/// D-35: an action pressed and released between two steps is held, with
/// the value it was pressed with, for exactly one step, and is released in
/// the step after.
#[test]
fn a_tap_between_two_steps_is_held_for_one_step() {
    let mut world = load_clean(&[GAME, PILOT, PILOT_SCRIPT, PILOT_PREFAB]);
    let pilot = world.spawn("pilot", None).unwrap();
    let seen = |world: &mycelium_core::World| {
        (
            int(world, pilot, "pilot", "pressed"),
            int(world, pilot, "pilot", "released"),
            world.field(pilot, "pilot", "held").cloned(),
            float(world, pilot, "pilot", "steer"),
        )
    };
    world.set_action("jump", true, 1.0);
    world.set_action("jump", false, 0.0);
    world.set_action("steer", true, 0.75);
    world.set_action("steer", false, 0.0);
    world.step();
    assert_eq!(seen(&world), (2, 0, Some(Value::Bool(true)), 0.75));
    world.step();
    assert_eq!(seen(&world), (2, 2, Some(Value::Bool(false)), 0.0));
    world.step();
    assert_eq!(seen(&world), (2, 2, Some(Value::Bool(false)), 0.0));

    // Pressed again before the step, the release is taken back.
    world.set_action("jump", true, 1.0);
    world.set_action("jump", false, 0.0);
    world.set_action("jump", true, 1.0);
    world.step();
    world.step();
    assert_eq!(seen(&world), (3, 2, Some(Value::Bool(true)), 0.0));
    assert_eq!(world.drain_diagnostics(), []);
}

/// An action nobody declared is reported, from the app and from a script,
/// and changes nothing.
#[test]
fn an_undeclared_action_is_reported() {
    let mut world = load_clean(&[
        GAME,
        PILOT,
        PILOT_SCRIPT,
        PILOT_PREFAB,
        ("poke.event.ron", "()"),
        (
            "typo.behaviour.nybl",
            "components(\"pilot\")\n\npub fn on_poke(me, event) {\n    me.pilot.held = action_held(\"jmup\")\n    return me\n}\n",
        ),
        ("typo.prefab.ron", "(behaviours: [\"typo\"])"),
    ]);
    let pilot = world.spawn("pilot", None).unwrap();
    world.spawn("typo", None).unwrap();

    world.set_action("fly", true, 1.0);
    world.step();
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Input);
    assert!(diagnostics[0].message.contains("fly"));
    assert_eq!(int(&world, pilot, "pilot", "pressed"), 0);

    world
        .send("poke", mycelium_core::Target::Broadcast, &[])
        .unwrap();
    world.step();
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Script);
    assert_eq!(diagnostics[0].file, "typo.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(4));
    assert!(diagnostics[0].message.contains("jmup"));
}

/// NET-4: an input value is from 0 to 1, which is all a key, a button or
/// half a stick axis can give. Any other is reported and changes nothing,
/// for the local player as for any.
#[test]
fn a_value_no_device_gives_is_reported_and_ignored() {
    let mut world = load_clean(&[GAME, PILOT, PILOT_SCRIPT, PILOT_PREFAB]);
    let pilot = world.spawn("pilot", None).unwrap();
    world.set_action("steer", true, 0.5);
    world.step();
    let before = world.snapshot();
    for value in [50.0, 1.000_001, -0.5, 1e300, f64::INFINITY, f64::NAN] {
        world.set_action("steer", true, value);
        world.set_action("jump", true, value);
        assert_eq!(world.snapshot(), before, "{value}");
        let reports = world.drain_diagnostics();
        assert_eq!(reports.len(), 2, "{value}: {reports:?}");
        assert_eq!(reports[0].kind, DiagnosticKind::Input, "{value}");
    }
    // The ends of the range are values.
    world.set_action("steer", true, 1.0);
    world.step();
    assert_eq!(float(&world, pilot, "pilot", "steer"), 1.0);
    world.set_action("steer", false, 0.0);
    world.step();
    assert_eq!(float(&world, pilot, "pilot", "steer"), 0.0);
    assert_eq!(world.drain_diagnostics(), []);
}

/// Scripts cannot fake input: the action events are the engine's to send.
#[test]
fn a_script_cannot_send_an_action_event() {
    let mut world = load_clean(&[
        GAME,
        PILOT,
        PILOT_SCRIPT,
        PILOT_PREFAB,
        ("poke.event.ron", "()"),
        (
            "faker.behaviour.nybl",
            "pub fn on_poke(me, event) {\n    send(\"action_pressed\", {\"action\": \"jump\"})\n    return me\n}\n",
        ),
        ("faker.prefab.ron", "(behaviours: [\"faker\"])"),
    ]);
    let pilot = world.spawn("pilot", None).unwrap();
    world.spawn("faker", None).unwrap();
    world
        .send("poke", mycelium_core::Target::Broadcast, &[])
        .unwrap();
    world.step();
    world.step();
    assert_eq!(int(&world, pilot, "pilot", "pressed"), 0);
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].file, "faker.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(2));
}

/// Settings that cannot be used are reported at their line.
#[test]
fn bad_window_settings_are_reported_with_their_line() {
    for (text, line) in [
        ("(\n  background: \"blue\",\n)", 2),
        ("(\n  background: \"#12345\",\n)", 2),
        ("(\n\n  canvas: (0, 180),\n)", 3),
        ("(canvas: (320, 180, 2))", 1),
        ("(\n  actions: (\n    jump: \"Space\",\n  ),\n)", 3),
        ("(\n  actions: (\n    Jump: [\"Space\"],\n  ),\n)", 3),
    ] {
        let (_, diagnostics) = load(&[("game.ron", text)]);
        assert_eq!(diagnostics.len(), 1, "{text}: {diagnostics:?}");
        assert_eq!(diagnostics[0].kind, DiagnosticKind::Content, "{text}");
        assert_eq!(diagnostics[0].file, "game.ron", "{text}");
        assert_eq!(diagnostics[0].line, Some(line), "{text}");
    }
}
