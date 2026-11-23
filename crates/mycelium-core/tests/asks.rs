//! Asks: a typed question put to one entity and answered inside the same
//! handler call (issue #6; WORLD-17, WORLD-18, WORLD-22).

mod common;

use common::{int, load, load_clean};
use mycelium_core::{DiagnosticKind, EntityId, Target, Value, World};

const STATS: (&str, &str) = (
    "stats.component.ron",
    "(fields: (armour: (type: Int, default: 3), seen: (type: Int), note: (type: Int)))",
);
const DAMAGE: (&str, &str) = (
    "damage.ask.ron",
    "(description: \"What a hit would cost.\", params: (amount: (type: Int, default: 2)), answer: (type: Int, default: -1))",
);
const PROBE: (&str, &str) = (
    "probe.event.ron",
    "(payload: (target: (type: Entity), amount: (type: Int, default: 10)))",
);

/// Puts `damage` to the probed entity and keeps the answer.
const ATTACKER: (&str, &str) = (
    "attacker.behaviour.nybl",
    r#"components("stats")

pub fn on_probe(me, event) {
    me.stats.note = 1
    me.stats.seen = ask(event.target, "damage", {"amount": event.amount})
    return me
}
"#,
);
const ATTACKER_PREFAB: (&str, &str) = ("attacker.prefab.ron", "(behaviours: [\"attacker\"])");

const DEFENDER: (&str, &str) = (
    "defender.behaviour.nybl",
    r#"components("stats")

pub fn answer_damage(me, params) {
    return params.amount - me.stats.armour
}
"#,
);

fn probe(world: &mut World, asker: EntityId, target: EntityId) {
    world
        .send(
            "probe",
            Target::Entity(asker),
            &[("target", Value::Entity(Some(target)))],
        )
        .unwrap();
    world.step();
}

/// Issue #6: a behaviour receives another entity's answer within one
/// handler call. WORLD-17: with no answerer the declared default comes
/// back, and parameters left out take their declared defaults.
#[test]
fn a_behaviour_receives_another_entitys_answer_in_the_same_call() {
    let mut world = load_clean(&[
        STATS,
        DAMAGE,
        PROBE,
        ATTACKER,
        ATTACKER_PREFAB,
        DEFENDER,
        (
            "defender.prefab.ron",
            "(components: (stats: (armour: 4)), behaviours: [\"defender\"])",
        ),
        ("rock.prefab.ron", "(components: (stats: ()))"),
        (
            "lazy.behaviour.nybl",
            "components(\"stats\")\n\npub fn on_probe(me, event) {\n    me.stats.seen = ask(event.target, \"damage\")\n    return me\n}\n",
        ),
        ("lazy.prefab.ron", "(behaviours: [\"lazy\"])"),
    ]);
    let attacker = world.spawn("attacker", None).unwrap();
    let defender = world.spawn("defender", None).unwrap();
    let rock = world.spawn("rock", None).unwrap();
    let lazy = world.spawn("lazy", None).unwrap();

    // 10 asked of an entity with 4 armour, answered within the one step.
    probe(&mut world, attacker, defender);
    assert_eq!(int(&world, attacker, "stats", "seen"), 6);

    // Nothing on the rock answers: the ask's default.
    probe(&mut world, attacker, rock);
    assert_eq!(int(&world, attacker, "stats", "seen"), -1);

    // `amount` left out is its declared default, 2.
    probe(&mut world, lazy, defender);
    assert_eq!(int(&world, lazy, "stats", "seen"), -2);

    // An entity that is gone answers nothing.
    assert!(world.remove(defender));
    world.step();
    probe(&mut world, attacker, defender);
    assert_eq!(int(&world, attacker, "stats", "seen"), -1);
    assert_eq!(world.drain_diagnostics(), []);

    // WORLD-16: the ask is declared and queryable.
    let ask = &world.definitions().asks["damage"];
    assert_eq!(ask.default, Value::Int(-1));
    assert_eq!(ask.params.fields[0].name, "amount");
}

/// A world with a defender whose answer is `body`, an attacker, and a
/// listener that counts `ok` events.
fn world_with_answer(body: &str) -> (World, EntityId, EntityId) {
    let answerer = format!(
        "components(\"stats\")\n\npub fn answer_damage(me, params) {{\n    {body}\n    return 5\n}}\n"
    );
    let mut world = load_clean(&[
        STATS,
        DAMAGE,
        PROBE,
        ATTACKER,
        ATTACKER_PREFAB,
        ("ok.event.ron", "()"),
        ("thing.prefab.ron", "(components: (transform: ()))"),
        ("meddler.behaviour.nybl", &answerer),
        ("meddler.prefab.ron", "(behaviours: [\"meddler\"])"),
        (
            "listener.behaviour.nybl",
            "components(\"stats\")\n\npub fn on_ok(me, event) {\n    me.stats.seen += 1\n    return me\n}\n",
        ),
        ("listener.prefab.ron", "(behaviours: [\"listener\"])"),
    ]);
    let attacker = world.spawn("attacker", None).unwrap();
    let meddler = world.spawn("meddler", None).unwrap();
    world.spawn("listener", None).unwrap();
    (world, attacker, meddler)
}

/// Issue #6, WORLD-18: a component write or effect while answering is
/// refused and reported, and the world is as it was.
#[test]
fn an_effect_while_answering_is_refused_and_changes_nothing() {
    let effects = [
        "set(me.id, \"stats\", \"armour\", 99)",
        "send(\"ok\")",
        "send_to(me.id, \"ok\")",
        "spawn(\"thing\")",
        "spawn_child(me.id, \"thing\")",
        "remove(me.id)",
        "load_scene(\"thing\")",
        "let drawn = random()",
        r#"set_var("counter", 99)"#,
    ];
    for effect in effects {
        let (mut world, attacker, meddler) = world_with_answer(effect);
        let before: Vec<EntityId> = world.entities().collect();
        probe(&mut world, attacker, meddler);
        world.step();

        // The answer after the refused call was never given: the asker has
        // the default, and its own handler still completed.
        assert_eq!(int(&world, attacker, "stats", "seen"), -1, "{effect}");
        assert_eq!(int(&world, attacker, "stats", "note"), 1, "{effect}");
        // Nothing the answer asked for happened.
        assert_eq!(int(&world, meddler, "stats", "armour"), 3, "{effect}");
        assert_eq!(world.entities().collect::<Vec<_>>(), before, "{effect}");
        let listener = world
            .entities()
            .find(|id| world.behaviours(*id) == ["listener"])
            .unwrap();
        assert_eq!(int(&world, listener, "stats", "seen"), 0, "{effect}");
        assert_eq!(world.scene(), None, "{effect}");

        // Reported once, against the answering script at the refused call.
        let diagnostics = world.drain_diagnostics();
        assert_eq!(diagnostics.len(), 1, "{effect}: {diagnostics:?}");
        assert_eq!(diagnostics[0].kind, DiagnosticKind::Script);
        assert_eq!(diagnostics[0].file, "meddler.behaviour.nybl");
        assert_eq!(diagnostics[0].line, Some(4), "{effect}");
    }
}

/// WORLD-18: the random stream is world state, so an answer does not move
/// it. Two worlds on one seed, one whose answer tries to draw, stay in step.
#[test]
fn answering_does_not_move_the_random_stream() {
    let (mut drew, attacker, meddler) = world_with_answer("let drawn = random()");
    let (mut plain, plain_attacker, plain_meddler) = world_with_answer("let nothing = 0");
    probe(&mut drew, attacker, meddler);
    probe(&mut plain, plain_attacker, plain_meddler);
    assert_eq!(int(&plain, plain_attacker, "stats", "seen"), 5);
    assert_eq!(drew.random(), plain.random());
}

/// WORLD-18: `me` in an answer is a copy that is never written back.
#[test]
fn an_answer_cannot_write_its_own_components() {
    let (mut world, attacker, meddler) = world_with_answer("me.stats.armour = 99");
    probe(&mut world, attacker, meddler);
    assert_eq!(int(&world, attacker, "stats", "seen"), 5);
    assert_eq!(int(&world, meddler, "stats", "armour"), 3);
}

/// An entity that both puts `damage` and answers it.
const ECHO: (&str, &str) = (
    "echo.behaviour.nybl",
    r#"components("stats")

pub fn on_probe(me, event) {
    me.stats.seen = ask(event.target, "damage")
    return me
}

pub fn answer_damage(me, params) {
    return 42
}
"#,
);

/// Issue #6, WORLD-22: an ask that would re-enter a script instance
/// already running is reported and returns the default.
#[test]
fn a_reentrant_ask_returns_the_default_and_is_reported() {
    let mut world = load_clean(&[
        STATS,
        DAMAGE,
        PROBE,
        ECHO,
        ("echo.prefab.ron", "(behaviours: [\"echo\"])"),
    ]);
    let first = world.spawn("echo", None).unwrap();
    let second = world.spawn("echo", None).unwrap();

    // One script instance serves both entities, so asking the second from
    // the first would run the script inside itself.
    probe(&mut world, first, second);
    assert_eq!(int(&world, first, "stats", "seen"), -1);
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Script);
    assert_eq!(diagnostics[0].file, "echo.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(4));
    assert!(diagnostics[0].message.contains("damage"));
}

/// WORLD-18's reason: asks nest across different scripts. A re-entry at
/// the far end of a chain is refused there, and only there.
#[test]
fn asks_nest_across_different_scripts() {
    let files = [
        STATS,
        PROBE,
        (
            "total.ask.ron",
            "(params: (next: (type: Entity)), answer: (type: Int, default: -1))",
        ),
        ("depth.ask.ron", "(answer: (type: Int, default: -100))"),
        (
            "asker.behaviour.nybl",
            "components(\"stats\")\n\npub fn on_probe(me, event) {\n    me.stats.seen = ask(event.target, \"total\", {\"next\": me.stats.note})\n    return me\n}\n\npub fn answer_depth(me, params) {\n    return 7\n}\n",
        ),
        ("asker.prefab.ron", "(behaviours: [\"asker\"])"),
        (
            "relay.behaviour.nybl",
            "pub fn answer_total(me, params) {\n    return 1 + ask(params.next, \"depth\")\n}\n",
        ),
        ("relay.prefab.ron", "(behaviours: [\"relay\"])"),
        (
            "leaf.behaviour.nybl",
            "pub fn answer_depth(me, params) {\n    return 20\n}\n",
        ),
        ("leaf.prefab.ron", "(behaviours: [\"leaf\"])"),
    ];
    let mut world = load_clean(&files);
    let asker = world.spawn("asker", None).unwrap();
    let relay = world.spawn("relay", None).unwrap();
    let leaf = world.spawn("leaf", None).unwrap();

    // asker -> relay -> leaf: three scripts, two asks deep.
    world
        .set_field(asker, "stats", "note", Value::Int(leaf.0 as i64))
        .unwrap();
    probe(&mut world, asker, relay);
    assert_eq!(int(&world, asker, "stats", "seen"), 21);
    assert_eq!(world.drain_diagnostics(), []);

    // asker -> relay -> asker: the relay's ask would re-enter the asker's
    // script, so the relay gets the default of `depth` and still answers.
    world
        .set_field(asker, "stats", "note", Value::Int(asker.0 as i64))
        .unwrap();
    probe(&mut world, asker, relay);
    assert_eq!(int(&world, asker, "stats", "seen"), -99);
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].file, "relay.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(2));
}

/// Issue #6, WORLD-22: two behaviours on one entity answering the same ask
/// is an error. The asking handler fails at the ask and changes nothing.
#[test]
fn two_answerers_on_one_entity_is_an_error() {
    let mut world = load_clean(&[
        STATS,
        DAMAGE,
        PROBE,
        ATTACKER,
        ATTACKER_PREFAB,
        DEFENDER,
        (
            "shield.behaviour.nybl",
            "pub fn answer_damage(me, params) {\n    return 0\n}\n",
        ),
        (
            "knight.prefab.ron",
            "(behaviours: [\"defender\", \"shield\"])",
        ),
    ]);
    let attacker = world.spawn("attacker", None).unwrap();
    let knight = world.spawn("knight", None).unwrap();
    probe(&mut world, attacker, knight);

    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Script);
    assert_eq!(diagnostics[0].file, "attacker.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(5));
    assert!(diagnostics[0].message.contains("defender"));
    assert!(diagnostics[0].message.contains("shield"));
    // The handler failed: neither the answer nor its earlier write landed.
    assert_eq!(int(&world, attacker, "stats", "seen"), 0);
    assert_eq!(int(&world, attacker, "stats", "note"), 0);
}

/// WORLD-17: the answer is typed. An answer of the wrong type is reported
/// against the answerer and the asker gets the default.
#[test]
fn an_answer_of_the_wrong_type_is_reported_and_the_default_returned() {
    let mut world = load_clean(&[
        STATS,
        DAMAGE,
        PROBE,
        ATTACKER,
        ATTACKER_PREFAB,
        (
            "vague.behaviour.nybl",
            "pub fn answer_damage(me, params) {\n    return \"lots\"\n}\n",
        ),
        ("vague.prefab.ron", "(behaviours: [\"vague\"])"),
    ]);
    let attacker = world.spawn("attacker", None).unwrap();
    let vague = world.spawn("vague", None).unwrap();
    probe(&mut world, attacker, vague);
    assert_eq!(int(&world, attacker, "stats", "seen"), -1);
    let diagnostics = world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].file, "vague.behaviour.nybl");
    assert_eq!(diagnostics[0].line, Some(1));
}

/// An ask file is checked like any other definition, and an answer for an
/// ask nobody declared does not load.
#[test]
fn a_bad_ask_is_reported_with_file_and_line() {
    let (world, diagnostics) = load(&[
        (
            "typed.ask.ron",
            "(\n  answer: (type: Int, default: \"none\"),\n)",
        ),
        ("silent.ask.ron", "(params: (amount: (type: Int)))"),
        (
            "orphan.behaviour.nybl",
            "\npub fn answer_nothing(me, params) {\n    return 1\n}\n",
        ),
    ]);
    let at = |file: &str| {
        let found: Vec<_> = diagnostics.iter().filter(|d| d.file == file).collect();
        assert_eq!(found.len(), 1, "{file}: {diagnostics:?}");
        assert_eq!(found[0].kind, DiagnosticKind::Content);
        found[0].line
    };
    assert_eq!(at("typed.ask.ron"), Some(2));
    assert_eq!(at("silent.ask.ron"), Some(1));
    assert_eq!(at("orphan.behaviour.nybl"), Some(2));
    assert!(world.definitions().asks.is_empty());
    assert!(world.definitions().behaviours.is_empty());
}
