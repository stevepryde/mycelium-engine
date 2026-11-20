//! Behaviour sides and the roles that run them (NET-2, NET-6; D-36).

mod common;

use common::{int, load, only, source, world_in};
use mycelium_core::{DiagnosticKind, Role, Target, Value, World};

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
