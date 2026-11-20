//! Behaviour sides and the roles that run them (NET-2, NET-6; D-36).

mod common;

use common::{int, load, only, source, world_in};
use mycelium_core::{DiagnosticKind, Role, Target, Value, World, run_tests};

/// One entity with a behaviour on each side. Each counts the pokes it
/// hears, `rule` and `look` each answer an ask, and `both` puts the two
/// asks and keeps the answers.
const GAME: &[(&str, &str)] = &[
    ("game.ron", r#"(start_scene: "stage")"#),
    ("poke.event.ron", "()"),
    ("rule.component.ron", "(fields: (pokes: (type: Int)))"),
    ("look.component.ron", "(fields: (pokes: (type: Int)))"),
    (
        "both.component.ron",
        "(fields: (pokes: (type: Int), rule: (type: Str), look: (type: Str)))",
    ),
    (
        "rule_says.ask.ron",
        r#"(answer: (type: Str, default: "nobody"))"#,
    ),
    (
        "look_says.ask.ron",
        r#"(answer: (type: Str, default: "nobody"))"#,
    ),
    (
        "rule.behaviour.nybl",
        r#"components("rule")

pub fn on_poke(me, event) {
    me.rule.pokes += 1
    return me
}

pub fn answer_rule_says(me, params) {
    return "rule"
}
"#,
    ),
    (
        "look.behaviour.nybl",
        r#"side("presentation")
components("look")

pub fn on_poke(me, event) {
    me.look.pokes += 1
    return me
}

pub fn answer_look_says(me, params) {
    return "look"
}
"#,
    ),
    (
        "both.behaviour.nybl",
        r#"components("both")
side("any")

pub fn on_poke(me, event) {
    me.both.pokes += 1
    me.both.rule = ask(me.id, "rule_says")
    me.both.look = ask(me.id, "look_says")
    return me
}
"#,
    ),
    (
        "stage.prefab.ron",
        r#"(behaviours: ["rule", "look", "both"])"#,
    ),
];

/// What the entity shows after one poke: the pokes each behaviour counted,
/// `None` where its component is not there, and the answers `both` got.
fn poked(world: &mut World) -> ([Option<i64>; 3], String, String) {
    world.send("poke", Target::Broadcast, &[]).unwrap();
    world.step();
    assert_eq!(world.drain_diagnostics(), []);
    let stage = only(world, "both");
    let pokes = ["rule", "look", "both"].map(|component| {
        world
            .component(stage, component)
            .map(|_| int(world, stage, component, "pokes"))
    });
    let said = |field| match world.field(stage, "both", field) {
        Some(Value::Str(text)) => text.clone(),
        other => panic!("{other:?}"),
    };
    (pokes, said("rule"), said("look"))
}

/// NET-6: standalone runs every behaviour, a server all but presentation,
/// and a client presentation and those that need neither. That goes for
/// answers as for handlers, and every role has the same entity with the
/// same behaviours.
#[test]
fn each_role_runs_the_behaviours_of_its_sides() {
    let content = source(GAME);
    let mut standalone = world_in(Role::Standalone, &content);
    let mut server = world_in(Role::Server, &content);
    let mut client = world_in(Role::Client, &content);
    client
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();
    let stage = only(&server, "both");
    for world in [&standalone, &server, &client] {
        assert_eq!(world.behaviours(stage), ["rule", "look", "both"]);
    }

    assert_eq!(
        poked(&mut standalone),
        ([Some(1), Some(1), Some(1)], "rule".into(), "look".into())
    );
    assert_eq!(
        poked(&mut server),
        ([Some(1), Some(0), Some(1)], "rule".into(), "nobody".into())
    );
    // The client has no `rule` component: it is not replicated, and no
    // behaviour that runs there declares it.
    assert_eq!(
        poked(&mut client),
        ([None, Some(1), Some(1)], "nobody".into(), "look".into())
    );
}

/// D-36: a side that is not one of the three, or is stated twice, is a
/// load error at its line, and `side` is for the top of the script only.
#[test]
fn a_side_that_cannot_be_read_is_reported_at_its_line() {
    for (script, line) in [
        ("components(\"rule\")\nside(\"server\")\n", 2),
        ("side(\"any\")\nside(\"presentation\")\n", 2),
        ("side()\n", 1),
    ] {
        let mut files = GAME.to_vec();
        files.retain(|(path, _)| *path != "stage.prefab.ron");
        files.push(("odd.behaviour.nybl", script));
        files.push(("stage.prefab.ron", "(behaviours: [\"both\"])"));
        let (world, reports) = load(&files);
        assert_eq!(reports.len(), 1, "{script}: {reports:?}");
        assert_eq!(reports[0].kind, DiagnosticKind::Content, "{script}");
        assert_eq!(reports[0].file, "odd.behaviour.nybl", "{script}");
        assert_eq!(reports[0].line, Some(line), "{script}");
        assert!(!world.definitions().behaviours.contains_key("odd"));
    }

    let mut files = GAME.to_vec();
    files.push((
        "late.behaviour.nybl",
        "pub fn on_poke(me, event) {\n    side(\"any\")\n    return me\n}\n",
    ));
    files.retain(|(path, _)| *path != "stage.prefab.ron");
    files.push(("stage.prefab.ron", "(behaviours: [\"late\"])"));
    let (mut world, reports) = load(&files);
    assert_eq!(reports, []);
    world.send("poke", Target::Broadcast, &[]).unwrap();
    world.step();
    let reports = world.drain_diagnostics();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].kind, DiagnosticKind::Script);
    assert_eq!(reports[0].line, Some(2));
}

/// D-36: the side is part of the script, so an edit to it reloads like
/// any other, and the role stops or starts running the behaviour.
#[test]
fn a_reload_changes_a_behaviours_side() {
    let content = source(GAME);
    let mut server = world_in(Role::Server, &content);
    assert_eq!(poked(&mut server).0, [Some(1), Some(0), Some(1)]);

    let edited = content
        .with(
            "rule.behaviour.nybl",
            "side(\"presentation\")\ncomponents(\"rule\")\n\npub fn on_poke(me, event) {\n    me.rule.pokes += 1\n    return me\n}\n",
        )
        .with(
            "look.behaviour.nybl",
            "components(\"look\")\n\npub fn on_poke(me, event) {\n    me.look.pokes += 1\n    return me\n}\n",
        );
    let changed = ["rule.behaviour.nybl", "look.behaviour.nybl"].map(str::to_string);
    let report = server.reload(&edited, &changed);
    assert_eq!((report.reloaded.len(), report.failed.len()), (2, 0));
    assert_eq!(poked(&mut server).0, [Some(1), Some(1), Some(2)]);
}

/// A thing with a replicated `mark` and a `note` that is not, and a
/// behaviour that does whatever it is told. `SIDE` is its side.
const THING: &[(&str, &str)] = &[
    ("game.ron", r#"(start_scene: "room")"#),
    (
        "mark.component.ron",
        "(replicated: true, fields: (n: (type: Int)))",
    ),
    ("note.component.ron", "(fields: (n: (type: Int)))"),
    ("poke.event.ron", "(payload: (what: (type: Str)))"),
    ("nudge.event.ron", "()"),
    (
        "thing.prefab.ron",
        r#"(components: (transform: (), mark: ()), behaviours: ["does"])"#,
    ),
    ("room.prefab.ron", r#"(children: [(prefab: "thing")])"#),
    ("other.prefab.ron", "()"),
    (
        "does.behaviour.nybl",
        r#"side("SIDE")
components("note", "mark", "transform")

pub fn on_poke(me, event) {
    me.note.n += 1
    if event.what == "mark" {
        me.mark.n = 99
    }
    if event.what == "set" {
        set(me.id, "mark", "n", 99)
    }
    if event.what == "spawn" {
        spawn("thing")
    }
    if event.what == "spawn_child" {
        spawn_child(me.id, "thing")
    }
    if event.what == "remove" {
        remove(me.id)
    }
    if event.what == "scene" {
        load_scene("other")
    }
    if event.what == "set_note" {
        set(me.id, "note", "n", 40)
    }
    return me
}

pub fn on_nudge(me, event) {
    me.transform.position.x = 5.0
    return me
}
"#,
    ),
];

fn thing(side: &str) -> Vec<(&'static str, String)> {
    let files = THING.iter();
    files
        .map(|(path, text)| (*path, text.replace("SIDE", side)))
        .collect()
}

/// What can be seen of the world a `does` behaviour may have changed.
fn seen(world: &World) -> (Vec<mycelium_core::EntityInfo>, Option<String>) {
    let entities = world.entities().map(|id| world.entity_info(id).unwrap());
    (entities.collect(), world.scene_name().map(str::to_string))
}

/// NET-11: only a behaviour that needs authority may change replicated
/// components, spawn, remove or change scene. One that states another side
/// is refused each of them in every role it runs in, standalone included,
/// at the line that asked, and changes nothing. What is not replicated it
/// changes freely.
#[test]
fn a_behaviour_that_needs_no_authority_changes_nothing_replicated() {
    for (side, role) in [
        ("presentation", Role::Standalone),
        ("any", Role::Standalone),
        ("any", Role::Server),
    ] {
        let files = thing(side);
        let files: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
        let mut world = world_in(role, &source(&files));
        world.step();
        let thing = only(&world, "mark");
        let poke = |world: &mut World, what: &str| {
            let sent = match what {
                "nudge" => world.send("nudge", Target::Broadcast, &[]),
                what => {
                    let what = Value::Str(what.to_string());
                    world.send("poke", Target::Broadcast, &[("what", what)])
                }
            };
            sent.unwrap();
            world.step();
            world.drain_diagnostics()
        };

        assert_eq!(poke(&mut world, "note"), [], "{side} {role:?}");
        assert_eq!(poke(&mut world, "set_note"), [], "{side} {role:?}");
        assert_eq!(int(&world, thing, "note", "n"), 40);
        let before = seen(&world);
        for (what, line, word) in [
            ("mark", 4, "mark"),
            ("nudge", 30, "transform"),
            ("set", 10, "set"),
            ("spawn", 13, "spawn"),
            ("spawn_child", 16, "spawn_child"),
            ("remove", 19, "remove"),
            ("scene", 22, "load_scene"),
        ] {
            let case = format!("{what} in a {side} behaviour, {role:?}");
            let reports = poke(&mut world, what);
            assert_eq!(reports.len(), 1, "{case}: {reports:?}");
            assert_eq!(reports[0].kind, DiagnosticKind::Script, "{case}");
            assert_eq!(reports[0].file, "does.behaviour.nybl", "{case}");
            assert_eq!(reports[0].line, Some(line), "{case}");
            assert!(reports[0].message.contains(word), "{case}: {reports:?}");
            assert!(reports[0].message.contains("authority"), "{reports:?}");
            // The handler failed, so it changed nothing: not its note.
            assert_eq!(seen(&world), before, "{case}");
        }
    }

    // The same behaviour with authority does every one of them.
    let files = thing("authority");
    let files: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let mut world = world_in(Role::Standalone, &source(&files));
    world.step();
    let thing = only(&world, "mark");
    for what in ["mark", "set", "spawn", "spawn_child"] {
        let what = Value::Str(what.to_string());
        world
            .send("poke", Target::Entity(thing), &[("what", what)])
            .unwrap();
        world.step();
    }
    world.send("nudge", Target::Entity(thing), &[]).unwrap();
    world.step();
    assert_eq!(int(&world, thing, "mark", "n"), 99);
    assert_eq!(world.transform(thing).unwrap().position.x, 5.0);
    assert_eq!(world.entities_with(&["mark"]).count(), 3);
    assert_eq!(world.children(thing).len(), 1);
    let scene = Value::Str("scene".to_string());
    world
        .send("poke", Target::Entity(thing), &[("what", scene)])
        .unwrap();
    world.step();
    world.step();
    assert_eq!(world.scene_name(), Some("other"));
    assert_eq!(world.drain_diagnostics(), []);
}

/// NET-11: because the rule holds standalone, a game test catches a
/// presentation behaviour that draws by changing a replicated component,
/// which would fail only on a client otherwise.
#[test]
fn a_game_test_catches_a_presentation_behaviour_that_changes_what_is_replicated() {
    let glow = |side: &str| {
        format!(
            "{side}components(\"rect\")\n\npub fn on_tick(me, event) {{\n    me.rect.color = \"#ff0000\"\n    return me\n}}\n"
        )
    };
    let test = "pub fn test_the_lamp_glows_red() {\n    let lamp = spawn(\"lamp\")\n    step()\n    assert_eq(get(lamp, \"rect\").color, \"#ff0000\")\n}\n";
    let run = |side: &str| {
        let glow = glow(side);
        let report = run_tests(
            &source(&[
                ("lamp.prefab.ron", r#"(behaviours: ["glow"])"#),
                ("glow.behaviour.nybl", &glow),
                ("lamp.test.nybl", test),
            ]),
            None,
        );
        assert_eq!(report.problems, []);
        report.tests.into_iter().next().unwrap()
    };
    let with_authority = run("");
    assert!(with_authority.passed, "{with_authority:?}");
    assert_eq!(with_authority.diagnostics, []);

    let presentation = run("side(\"presentation\")\n");
    assert!(!presentation.passed, "{presentation:?}");
    let [report] = &presentation.diagnostics[..] else {
        panic!("{presentation:?}");
    };
    assert_eq!(report.kind, DiagnosticKind::Script);
    assert_eq!(report.file, "glow.behaviour.nybl");
    assert!(report.message.contains("rect"), "{report:?}");
}
