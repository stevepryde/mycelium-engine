//! Hot reload (issue #14; WORLD-13, AUTH-6, AUTH-7).

mod common;

use std::collections::BTreeMap;

use common::{float, int};
use mycelium_core::{
    Diagnostic, DiagnosticKind, EntityId, FileKind, MemorySource, ReloadReport, Target, Value,
    World,
};

/// A running game and the files it was loaded from, to edit and reload.
struct Game {
    files: BTreeMap<String, String>,
    world: World,
}

impl Game {
    /// Load a game that must load cleanly.
    fn new(files: &[(&str, &str)]) -> Self {
        let mut game = Self {
            files: BTreeMap::new(),
            world: World::new(1),
        };
        game.files.insert("game.ron".to_string(), "()".to_string());
        for (path, content) in files {
            game.files.insert(path.to_string(), content.to_string());
        }
        assert!(game.world.load_project(&game.source()));
        assert_eq!(game.world.drain_diagnostics(), []);
        game
    }

    fn source(&self) -> MemorySource {
        self.files
            .iter()
            .fold(MemorySource::new(), |source, (path, content)| {
                source.with(path, content.as_str())
            })
    }

    /// Write files, `None` deleting one, and reload them.
    fn change(&mut self, changes: &[(&str, Option<&str>)]) -> ReloadReport {
        for (path, content) in changes {
            match content {
                Some(content) => self.files.insert(path.to_string(), content.to_string()),
                None => self.files.remove(*path),
            };
        }
        let changed: Vec<String> = changes.iter().map(|(path, _)| path.to_string()).collect();
        self.world.reload(&self.source(), &changed)
    }

    fn save(&mut self, path: &str, content: &str) -> ReloadReport {
        self.change(&[(path, Some(content))])
    }

    fn poke(&mut self) -> Vec<Diagnostic> {
        self.world.send("poke", Target::Broadcast, &[]).unwrap();
        self.world.step();
        self.world.drain_diagnostics()
    }
}

/// What a reload reloaded, as (kind, name).
fn reloaded(report: &ReloadReport) -> Vec<(FileKind, &str)> {
    report
        .reloaded
        .iter()
        .map(|entry| (entry.kind, entry.name.as_str()))
        .collect()
}

/// What a reload failed, as (file, line).
fn failed(report: &ReloadReport) -> Vec<(&str, Option<u32>)> {
    report
        .failed
        .iter()
        .map(|problem| {
            assert_eq!(problem.kind, DiagnosticKind::Content);
            (problem.file.as_str(), problem.line)
        })
        .collect()
}

const COUNTER: (&str, &str) = (
    "counter.component.ron",
    "(fields: (n: (type: Int, default: 5)))",
);
const POKE: (&str, &str) = ("poke.event.ron", "()");
const ADDER: &str = "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n += 1\n    return me\n}\n";
const ADDER_BY_TEN: &str = "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n += 10\n    return me\n}\n";
const ADDER_PREFAB: (&str, &str) = ("adder.prefab.ron", "(behaviours: [\"adder\"])");
/// Fails on every poke. A failure is reported once per source line for as
/// long as the script stays loaded (WORLD-8), so a second report of the
/// same line means the script was loaded again.
const FLAKY: &str = "pub fn on_poke(me, event) {\n    panic(\"boom\")\n}\n";
const FLAKY_PREFAB: (&str, &str) = ("flaky.prefab.ron", "(behaviours: [\"flaky\"])");

/// Issue #14: editing one behaviour script reloads that script only, and
/// entities keep their component values.
#[test]
fn editing_one_behaviour_reloads_that_script_only() {
    let mut game = Game::new(&[
        COUNTER,
        POKE,
        ("adder.behaviour.nybl", ADDER),
        ADDER_PREFAB,
        ("flaky.behaviour.nybl", FLAKY),
        FLAKY_PREFAB,
    ]);
    let adder = game.world.spawn("adder", None).unwrap();
    game.world.spawn("flaky", None).unwrap();
    assert_eq!(game.poke().len(), 1, "flaky fails and is reported");
    assert_eq!(game.poke(), [], "and is not reported twice");
    assert_eq!(int(&game.world, adder, "counter", "n"), 7);

    let report = game.save("adder.behaviour.nybl", ADDER_BY_TEN);
    assert_eq!(reloaded(&report), [(FileKind::Behaviour, "adder")]);
    assert_eq!(report.reloaded[0].file, "adder.behaviour.nybl");
    assert!(!report.reloaded[0].removed);
    assert_eq!(report.failed, []);
    // The entity kept its value, and the new code runs on it.
    assert_eq!(int(&game.world, adder, "counter", "n"), 7);
    // `flaky` was not loaded again: its failure is still old news.
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 17);

    // Loading `flaky` again does make its failure news.
    let report = game.save("flaky.behaviour.nybl", FLAKY);
    assert_eq!(reloaded(&report), [(FileKind::Behaviour, "flaky")]);
    let diagnostics = game.poke();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].file, "flaky.behaviour.nybl");
}

/// Issue #14: editing a module reloads exactly the behaviours that import
/// it, directly or through another module.
#[test]
fn editing_a_module_reloads_exactly_the_behaviours_that_import_it() {
    let mut game = Game::new(&[
        COUNTER,
        POKE,
        ("maths.module.nybl", "fn bump(n) {\n    return n + 1\n}\n"),
        (
            "outer.module.nybl",
            "use maths\n\nfn bump_twice(n) {\n    return bump(bump(n))\n}\n",
        ),
        (
            "direct.behaviour.nybl",
            "use maths\ncomponents(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = bump(me.counter.n)\n    return me\n}\n",
        ),
        ("direct.prefab.ron", "(behaviours: [\"direct\"])"),
        (
            "indirect.behaviour.nybl",
            "use outer\ncomponents(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = bump_twice(me.counter.n)\n    return me\n}\n",
        ),
        ("indirect.prefab.ron", "(behaviours: [\"indirect\"])"),
        ("flaky.behaviour.nybl", FLAKY),
        FLAKY_PREFAB,
    ]);
    let direct = game.world.spawn("direct", None).unwrap();
    let indirect = game.world.spawn("indirect", None).unwrap();
    game.world.spawn("flaky", None).unwrap();
    assert_eq!(game.poke().len(), 1);
    assert_eq!(int(&game.world, direct, "counter", "n"), 6);
    assert_eq!(int(&game.world, indirect, "counter", "n"), 7);

    let report = game.save("maths.module.nybl", "fn bump(n) {\n    return n + 100\n}\n");
    assert_eq!(
        reloaded(&report),
        [
            (FileKind::Module, "maths"),
            (FileKind::Behaviour, "direct"),
            (FileKind::Behaviour, "indirect"),
        ]
    );
    assert_eq!(report.failed, []);
    // `flaky` imports nothing and was left alone: no second report.
    assert_eq!(game.poke(), []);
    // Both importers run the new module, on the values they had.
    assert_eq!(int(&game.world, direct, "counter", "n"), 106);
    assert_eq!(int(&game.world, indirect, "counter", "n"), 207);
}

/// Issue #14: editing the script that answers an ask does not reload the
/// scripts that put it.
#[test]
fn editing_the_answerer_does_not_reload_the_scripts_that_put_the_ask() {
    let answer =
        |value: i64| format!("pub fn answer_size(me, params) {{\n    return {value}\n}}\n");
    let mut game = Game::new(&[
        COUNTER,
        POKE,
        ("probe.event.ron", "(payload: (target: (type: Entity)))"),
        ("size.ask.ron", "(answer: (type: Int, default: -1))"),
        (
            "asker.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_probe(me, event) {\n    me.counter.n = ask(event.target, \"size\")\n    return me\n}\n\npub fn on_poke(me, event) {\n    panic(\"boom\")\n}\n",
        ),
        ("asker.prefab.ron", "(behaviours: [\"asker\"])"),
        ("answerer.behaviour.nybl", &answer(1)),
        ("answerer.prefab.ron", "(behaviours: [\"answerer\"])"),
    ]);
    let asker = game.world.spawn("asker", None).unwrap();
    let answerer = game.world.spawn("answerer", None).unwrap();
    let probe = |game: &mut Game| {
        let target = [("target", Value::Entity(Some(answerer)))];
        game.world
            .send("probe", Target::Entity(asker), &target)
            .unwrap();
        game.world.step();
        int(&game.world, asker, "counter", "n")
    };
    assert_eq!(probe(&mut game), 1);
    assert_eq!(game.poke().len(), 1, "the asker's poke handler fails");

    let report = game.save("answerer.behaviour.nybl", &answer(2));
    assert_eq!(reloaded(&report), [(FileKind::Behaviour, "answerer")]);
    assert_eq!(report.failed, []);
    // The asker gets the new answer without having been loaded again: its
    // own failure is still old news.
    assert_eq!(probe(&mut game), 2);
    assert_eq!(game.poke(), []);
}

/// Issue #14, AUTH-7: a script saved with a syntax error leaves the game
/// running on the last good version and reports file and line. So does a
/// script that parses and still does not load. Nothing of it is applied.
#[test]
fn a_script_that_does_not_load_leaves_the_last_good_version_running() {
    let mut game = Game::new(&[COUNTER, POKE, ("adder.behaviour.nybl", ADDER), ADDER_PREFAB]);
    let adder = game.world.spawn("adder", None).unwrap();
    assert_eq!(game.poke(), []);

    let broken = "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n = = 3\n    return me\n}\n";
    let report = game.save("adder.behaviour.nybl", broken);
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("adder.behaviour.nybl", Some(4))]);
    // The failure is also in the world's own report stream.
    assert_eq!(game.world.drain_diagnostics(), report.failed);
    // The version that loaded is still the one running.
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 7);

    // It parses, but handles an event nobody declared, on line 7. The good
    // handler above it is not applied either.
    let unloadable = "components(\"counter\")\n\npub fn on_poke(me, event) {\n    me.counter.n += 10\n    return me\n}\npub fn on_nothing(me, event) {\n    return me\n}\n";
    let report = game.save("adder.behaviour.nybl", unloadable);
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("adder.behaviour.nybl", Some(7))]);
    assert_eq!(game.world.drain_diagnostics(), report.failed);
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 8);

    // Fixed: it loads, and nothing is left failing.
    let report = game.save("adder.behaviour.nybl", ADDER_BY_TEN);
    assert_eq!(reloaded(&report), [(FileKind::Behaviour, "adder")]);
    assert_eq!(report.failed, []);
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 18);
}

/// AUTH-7: invalid data is refused with file and line, whatever kind of
/// file it is in, and the rest of one save still applies.
#[test]
fn invalid_data_leaves_the_last_good_definition_in_use() {
    let mut game = Game::new(&[
        COUNTER,
        POKE,
        ("adder.behaviour.nybl", ADDER),
        (
            "adder.prefab.ron",
            "(components: (counter: (n: 2)), behaviours: [\"adder\"])",
        ),
    ]);
    let report = game.change(&[
        (
            "adder.prefab.ron",
            Some("(\n  components: (counter: (\n    n: \"two\")),\n  behaviours: [\"adder\"])"),
        ),
        (
            "counter.component.ron",
            Some("(fields: (\n  n: (type: Int, default: 5),\n  m: (type: Nat),\n))"),
        ),
        ("adder.behaviour.nybl", Some(ADDER_BY_TEN)),
    ]);
    assert_eq!(reloaded(&report), [(FileKind::Behaviour, "adder")]);
    assert_eq!(
        failed(&report),
        [
            ("adder.prefab.ron", Some(3)),
            ("counter.component.ron", Some(3)),
        ]
    );
    // The prefab and the component are as they were; the script is new.
    let adder = game.world.spawn("adder", None).unwrap();
    assert_eq!(int(&game.world, adder, "counter", "n"), 2);
    assert_eq!(game.world.field(adder, "counter", "m"), None);
    game.world.drain_diagnostics();
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 12);
}

const STATS: &str = r#"(fields: (
    hp: (type: Int, default: 10),
    speed: (type: Float, default: 1.5),
    level: (type: Int, default: 1),
    name: (type: Str, default: "x"),
))"#;
/// `hp` is retyped to a type its values fit, `level` to one they do not,
/// `speed` is removed, `shield` is added, `name` has a new default, and
/// the order is different.
const STATS_RESHAPED: &str = r#"(fields: (
    name: (type: Str, default: "y"),
    hp: (type: Float, default: 10),
    level: (type: Str, default: "novice"),
    shield: (type: Int, default: 4),
))"#;

/// Policy for a component that changes shape under live state, field by
/// field: a value the game set is kept where a field of that name remains
/// and the value fits its type; a field that is new, or whose value no
/// longer fits, takes the declared default; a removed field is dropped. A
/// field the game never touched follows its prefab.
#[test]
fn a_component_that_changes_shape_keeps_what_still_fits() {
    let mut game = Game::new(&[
        ("stats.component.ron", STATS),
        ("hero.prefab.ron", "(components: (stats: (hp: 7)))"),
    ]);
    let world = &mut game.world;
    let played = world.spawn("hero", None).unwrap();
    let untouched = world.spawn("hero", None).unwrap();
    let in_code = world.create_entity(None).unwrap();
    world.insert_component(in_code, "stats").unwrap();
    world
        .set_field(played, "stats", "hp", Value::Int(3))
        .unwrap();
    world
        .set_field(played, "stats", "level", Value::Int(9))
        .unwrap();
    world
        .set_field(in_code, "stats", "hp", Value::Int(4))
        .unwrap();

    let report = game.save("stats.component.ron", STATS_RESHAPED);
    // The prefab's values are checked against the declaration, so it
    // derives from the component and is read again.
    assert_eq!(
        reloaded(&report),
        [(FileKind::Component, "stats"), (FileKind::Prefab, "hero")]
    );
    assert_eq!(report.failed, []);
    let world = &game.world;
    let field = |id: EntityId, field: &str| world.field(id, "stats", field).cloned();
    let text = |text: &str| Some(Value::Str(text.to_string()));

    // Kept: 3 fits a Float. Not kept: 9 does not fit a Str.
    assert_eq!(field(played, "hp"), Some(Value::Float(3.0)));
    assert_eq!(field(played, "level"), text("novice"));
    assert_eq!(field(played, "speed"), None);
    assert_eq!(field(played, "shield"), Some(Value::Int(4)));
    // Never changed since the prefab built it, so it follows the default.
    assert_eq!(field(played, "name"), text("y"));

    // An entity nobody touched is what a fresh one would be.
    assert_eq!(field(untouched, "hp"), Some(Value::Float(7.0)));
    assert_eq!(field(untouched, "name"), text("y"));

    // No prefab accounts for an entity made in code: it keeps what it has.
    assert_eq!(field(in_code, "hp"), Some(Value::Float(4.0)));
    assert_eq!(field(in_code, "name"), text("x"));
    assert_eq!(field(in_code, "level"), text("novice"));
    assert_eq!(field(in_code, "shield"), Some(Value::Int(4)));
    assert_eq!(field(in_code, "speed"), None);
}

const SCORE: (&str, &str) = ("score.component.ron", "(fields: (points: (type: Int)))");
const MARK: (&str, &str) = ("mark.component.ron", "(fields: (hits: (type: Int)))");
const MARKER: (&str, &str) = (
    "marker.behaviour.nybl",
    "components(\"mark\")\n\npub fn on_poke(me, event) {\n    me.mark.hits += 1\n    return me\n}\n",
);
const PADDLE: &str = r##"(
    components: (
        transform: (position: (10.0, 0.0)),
        rect: (size: (10.0, 60.0), color: "#ffffff"),
        counter: (n: 1),
    ),
    behaviours: ["adder"],
    children: [
        (components: (circle: (radius: 2.0))),
        (components: (text: (text: "left"))),
    ],
)"##;
/// Moved, resized and recoloured; `counter` and `adder` dropped, `camera`
/// and `marker` added; the first child changed and a third added.
const PADDLE_EDITED: &str = r##"(
    components: (
        transform: (position: (20.0, 0.0)),
        rect: (size: (10.0, 80.0), color: "#ff0000"),
        camera: (zoom: 2.0),
    ),
    behaviours: ["marker"],
    children: [
        (components: (circle: (radius: 5.0))),
        (components: (text: (text: "left"))),
        (components: (rect: ())),
    ],
)"##;
const COURT: &str =
    "(children: [(prefab: \"paddle\", components: (transform: (position: (30.0, 0.0))))])";

/// Policy for an edited prefab and the entities already built from it: a
/// field that still holds what the prefab gave it moves to the new value,
/// a field the game has changed stays, and components, behaviours and
/// children the prefab gained or lost are added and removed. So a paddle's
/// size and colour change in the running game and the score is not lost.
#[test]
fn an_edited_prefab_updates_what_the_game_has_not_changed() {
    let mut game = Game::new(&[
        ("game.ron", "(root: \"session\", start_scene: \"court\")"),
        COUNTER,
        POKE,
        SCORE,
        MARK,
        MARKER,
        ("adder.behaviour.nybl", ADDER),
        ("session.prefab.ron", "(components: (score: ()))"),
        ("paddle.prefab.ron", PADDLE),
        ("court.prefab.ron", COURT),
    ]);
    let world = &mut game.world;
    let root = world.root();
    let in_scene = world.children(world.scene().unwrap())[0];
    let spawned = world.spawn("paddle", None).unwrap();
    let dot = world.children(spawned)[0];

    // The game plays: a point is scored, one paddle moves and loses its
    // dot, both count a poke.
    world
        .set_field(root, "score", "points", Value::Int(3))
        .unwrap();
    world
        .set_field(spawned, "transform", "position", Value::Vec2(10.0, 42.0))
        .unwrap();
    assert!(world.remove(dot));
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, spawned, "counter", "n"), 2);
    let entities_before = game.world.entities().count();

    let report = game.save("paddle.prefab.ron", PADDLE_EDITED);
    assert_eq!(reloaded(&report), [(FileKind::Prefab, "paddle")]);
    assert_eq!(report.failed, []);
    let world = &game.world;
    let field =
        |id: EntityId, component: &str, field: &str| world.field(id, component, field).cloned();

    for paddle in [in_scene, spawned] {
        // Size and colour were as authored, so they follow the edit.
        assert_eq!(field(paddle, "rect", "size"), Some(Value::Vec2(10.0, 80.0)));
        assert_eq!(
            field(paddle, "rect", "color"),
            Some(Value::Str("#ff0000".to_string()))
        );
        // Lost and gained components and behaviours.
        assert!(world.component(paddle, "counter").is_none());
        assert_eq!(float(world, paddle, "camera", "zoom"), 2.0);
        assert_eq!(world.behaviours(paddle), ["marker"]);
        assert_eq!(int(world, paddle, "mark", "hits"), 0);
    }
    // The paddle the game moved stays where the game put it. The other
    // is placed by the scene, which did not change.
    assert_eq!(
        field(spawned, "transform", "position"),
        Some(Value::Vec2(10.0, 42.0))
    );
    assert_eq!(
        field(in_scene, "transform", "position"),
        Some(Value::Vec2(30.0, 0.0))
    );
    // The score is not lost.
    assert_eq!(int(world, root, "score", "points"), 3);

    // Children: the untouched dot grew, and each paddle gained a third
    // child. The dot the game removed is not brought back.
    let kids = world.children(in_scene);
    assert_eq!(kids.len(), 3);
    assert_eq!(float(world, kids[0], "circle", "radius"), 5.0);
    assert!(world.component(kids[2], "rect").is_some());
    let kids = world.children(spawned);
    assert_eq!(kids.len(), 2);
    assert!(world.component(kids[0], "text").is_some());
    assert!(world.component(kids[1], "rect").is_some());
    assert_eq!(world.entities().count(), entities_before + 2);

    // The behaviour the prefab gained runs; the one it lost does not.
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, spawned, "mark", "hits"), 1);

    // A child the prefab loses is removed from the entities built from it.
    let report = game.save(
        "paddle.prefab.ron",
        "(children: [(components: (circle: (radius: 5.0)))])",
    );
    assert_eq!(reloaded(&report), [(FileKind::Prefab, "paddle")]);
    game.world.step();
    let kids = game.world.children(in_scene);
    assert_eq!(kids.len(), 1);
    assert!(game.world.component(kids[0], "circle").is_some());
    assert_eq!(game.world.children(spawned), []);

    // An edit to the loaded scene patches the session in play: the scene
    // gains an entity, and the paddle in it is the same entity as before.
    let report = game.save(
        "court.prefab.ron",
        "(children: [(prefab: \"paddle\", components: (transform: (position: (30.0, 0.0)))), (components: (rect: ()))])",
    );
    assert_eq!(reloaded(&report), [(FileKind::Prefab, "court")]);
    let scene = game.world.scene().unwrap();
    assert_eq!(game.world.children(scene).len(), 2);
    assert_eq!(game.world.children(scene)[0], in_scene);
    assert_eq!(int(&game.world, root, "score", "points"), 3);
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// A file that fails stays failing until what it needs arrives, and is
/// then loaded without being saved again: the reload report always lists
/// everything that is not running its present content.
#[test]
fn a_failed_file_is_tried_again_on_later_reloads() {
    let mut game = Game::new(&[
        POKE,
        (
            "stats.component.ron",
            "(fields: (hp: (type: Int, default: 10)))",
        ),
        ("hero.prefab.ron", "(components: (stats: (hp: 7)))"),
    ]);
    let hero = game.world.spawn("hero", None).unwrap();

    // The prefab uses a field that is not declared yet.
    let report = game.save(
        "hero.prefab.ron",
        "(components: (stats: (hp: 7,\n  shield: 2)))",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("hero.prefab.ron", Some(2))]);
    assert_eq!(game.world.drain_diagnostics().len(), 1);

    // An unrelated save: the prefab is still failing and still listed, but
    // that is not news, so it is not reported a second time.
    let report = game.save("poke.event.ron", "(description: \"A poke.\")");
    assert_eq!(reloaded(&report), [(FileKind::Event, "poke")]);
    assert_eq!(failed(&report), [("hero.prefab.ron", Some(2))]);
    assert_eq!(game.world.drain_diagnostics(), []);

    // Declaring the field is what the prefab was waiting for.
    let report = game.save(
        "stats.component.ron",
        "(fields: (hp: (type: Int, default: 10), shield: (type: Int)))",
    );
    assert_eq!(
        reloaded(&report),
        [(FileKind::Component, "stats"), (FileKind::Prefab, "hero")]
    );
    assert_eq!(report.failed, []);
    assert_eq!(int(&game.world, hero, "stats", "shield"), 2);
    assert_eq!(int(&game.world, hero, "stats", "hp"), 7);
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// WORLD-13: `game.ron` reloads the settings, and a bad one keeps the last
/// good settings. The tick rate is the one setting a running world holds
/// back.
#[test]
fn game_ron_reloads_the_settings() {
    let mut game = Game::new(&[("game.ron", "(tick_rate: 50, actions: (jump: [\"Space\"]))")]);
    game.world.set_action("jump", true, 1.0);
    assert_eq!(game.world.dt(), 0.02);

    let report = game.save(
        "game.ron",
        "(tick_rate: 25, actions: (fire: [\"KeyF\"]), canvas: (100, 50), background: \"#00ff00\")",
    );
    assert_eq!(reloaded(&report), [(FileKind::Settings, "game")]);
    assert_eq!(report.failed, []);
    assert_eq!(report.restart, ["tick_rate"]);
    assert_eq!(game.world.dt(), 0.02);
    let settings = &game.world.definitions().settings;
    assert_eq!(settings.canvas, (100, 50));
    assert_eq!(settings.background, "#00ff00");
    assert_eq!(settings.actions.keys().collect::<Vec<_>>(), ["fire"]);
    // `jump` is no longer an action.
    game.world.set_action("jump", false, 0.0);
    let diagnostics = game.world.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].kind, DiagnosticKind::Input);

    for (text, line) in [
        ("(\n  tick_rate: 0,\n)", 2),
        ("(tick_rate: 10,\n\n  start_scene: \"nowhere\")", 3),
    ] {
        let report = game.save("game.ron", text);
        assert_eq!(report.reloaded, [], "{text}");
        assert_eq!(failed(&report), [("game.ron", Some(line))], "{text}");
        assert_eq!(game.world.dt(), 0.02, "{text}");
    }
    let report = game.change(&[("game.ron", None)]);
    assert_eq!(failed(&report), [("game.ron", None)]);
    assert_eq!(game.world.dt(), 0.02);
}

/// The app steps a world at the rate it started with and cannot change
/// that while it runs. So a reloaded `tick_rate` must not change the length
/// of a step: the game would run at the wrong speed. The world keeps its
/// rate and the reload says the new one waits for a restart, each time
/// `game.ron` is read with a rate that is not the one running.
#[test]
fn a_reloaded_tick_rate_waits_for_a_restart() {
    let mut game = Game::new(&[("game.ron", "(tick_rate: 50)"), ("menu.prefab.ron", "()")]);
    game.world.step();

    let report = game.save("game.ron", "(tick_rate: 25)");
    assert_eq!(report.restart, ["tick_rate"]);
    assert_eq!(report.reloaded, [], "nothing that is running changed");
    assert_eq!(report.failed, []);
    assert_eq!(game.world.dt(), 0.02);
    assert_eq!(game.world.definitions().settings.tick_rate, 50);
    let read = game.world.eval("[dt(), time()]").unwrap();
    assert_eq!(read.value, serde_json::json!([0.02, 0.02]));

    // Another setting changes with the rate still waiting.
    let report = game.save("game.ron", "(tick_rate: 25, title: \"Pond\")");
    assert_eq!(reloaded(&report), [(FileKind::Settings, "game")]);
    assert_eq!(report.restart, ["tick_rate"]);
    assert_eq!(game.world.dt(), 0.02);

    // Back at the rate that is running, nothing waits. A new start scene
    // does, and the scene does not change.
    let report = game.save(
        "game.ron",
        "(tick_rate: 50, title: \"Pond\", start_scene: \"menu\")",
    );
    assert_eq!(report.restart, ["start_scene"]);
    assert_eq!(game.world.scene(), None);
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// A prefab whose file is deleted stays loaded while an entity built from
/// it lives, as any definition does while something uses it: the entity
/// goes on running the behaviours the prefab attaches, and an edit that
/// brings the file back reaches it. The prefab goes once the entity has.
#[test]
fn a_deleted_prefab_stays_loaded_while_an_entity_is_built_from_it() {
    let mut game = Game::new(&[COUNTER, POKE, ("adder.behaviour.nybl", ADDER), ADDER_PREFAB]);
    let adder = game.world.spawn("adder", None).unwrap();

    let report = game.change(&[("adder.prefab.ron", None), ("adder.behaviour.nybl", None)]);
    assert_eq!(report.reloaded, [], "nothing was removed");
    // The prefab still attaches the behaviour, and the entity still uses
    // the prefab.
    assert_eq!(
        failed(&report),
        [("adder.prefab.ron", Some(1)), ("adder.prefab.ron", None)]
    );
    assert!(
        report.failed[1]
            .message
            .contains(&format!("entity {adder}"))
    );
    let defs = game.world.definitions();
    assert!(defs.prefabs.contains_key("adder") && defs.behaviours.contains_key("adder"));
    game.world.drain_diagnostics();
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 6);

    // The files come back, edited: the entity is brought to the edit.
    let report = game.change(&[
        ("adder.behaviour.nybl", Some(ADDER_BY_TEN)),
        (
            "adder.prefab.ron",
            Some("(components: (counter: (n: 40)), behaviours: [\"adder\"])"),
        ),
    ]);
    assert_eq!(
        reloaded(&report),
        [(FileKind::Behaviour, "adder"), (FileKind::Prefab, "adder")]
    );
    assert_eq!(report.failed, []);
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 16);

    // Deleted again and the entity removed: the next reload takes both.
    game.change(&[("adder.prefab.ron", None), ("adder.behaviour.nybl", None)]);
    assert!(game.world.remove(adder));
    game.world.step();
    let report = game.change(&[]);
    assert_eq!(
        reloaded(&report),
        [(FileKind::Prefab, "adder"), (FileKind::Behaviour, "adder")]
    );
    assert!(report.reloaded.iter().all(|entry| entry.removed));
    assert_eq!(report.failed, []);
    let defs = game.world.definitions();
    assert!(defs.prefabs.is_empty() && defs.behaviours.is_empty());
}

/// A prefab edit that drops a child and an edit that brings it back, with
/// no step between them (a paused game): the child is built again. The one
/// the first edit removed is on its way out and holds no place.
#[test]
fn a_child_a_prefab_lost_and_has_again_before_a_step_is_built_again() {
    const WITH_LEAF: &str = "(children: [(components: (counter: (n: 3)))])";
    let mut game = Game::new(&[COUNTER, ("tree.prefab.ron", WITH_LEAF)]);
    let tree = game.world.spawn("tree", None).unwrap();
    game.world.step();
    let [first] = game.world.children(tree)[..] else {
        panic!("the tree has one leaf");
    };

    game.save("tree.prefab.ron", "()");
    assert_eq!(game.world.children(tree), [] as [EntityId; 0]);
    game.save("tree.prefab.ron", WITH_LEAF);
    game.world.step();

    let [leaf] = game.world.children(tree)[..] else {
        panic!("the leaf is back: {:?}", game.world.children(tree));
    };
    assert_ne!(leaf, first);
    assert!(!game.world.contains(first));
    assert_eq!(int(&game.world, leaf, "counter", "n"), 3);
    // And a later edit still finds it.
    game.save(
        "tree.prefab.ron",
        "(children: [(components: (counter: (n: 4)))])",
    );
    assert_eq!(int(&game.world, leaf, "counter", "n"), 4);
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// What an entity is, apart from its id: enough to tell whether two builds
/// came out the same.
fn built(world: &World, id: EntityId) -> impl PartialEq + std::fmt::Debug {
    let info = world.entity_info(id).unwrap();
    (info.prefab, info.behaviours, info.components)
}

/// The scene's children after `game`'s files are loaded into a new world.
fn fresh_scene(game: &Game) -> (World, Vec<EntityId>) {
    let mut fresh = World::new(1);
    assert!(fresh.load_project(&game.source()));
    let children = fresh.children(fresh.scene().unwrap()).to_vec();
    (fresh, children)
}

/// One save may declare a component, a prefab that has it and the scene
/// children built from that prefab. The children the running scene gains
/// are then what loading the scene anew gives: here four HUD labels, each
/// with the `label` component and the role the scene gives it.
#[test]
fn a_child_gained_in_the_save_that_declares_its_component_is_built_whole() {
    const LABELS: &str = r#"(children: [
        (components: (transform: (), camera: ())),
        (prefab: "label", components: (transform: (position: (24.0, 16.0)), text: (align: "left"), label: (role: "score"))),
        (prefab: "label", components: (transform: (position: (936.0, 16.0)), text: (align: "right"), label: (role: "lives"))),
        (prefab: "label", components: (text: (size: 56.0), label: (role: "message"))),
        (prefab: "label", components: (label: (role: "hint")), children: [(components: (label: (role: "shadow")))]),
    ])"#;
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"main\")"),
        (
            "main.prefab.ron",
            "(children: [(components: (transform: (), camera: ()))])",
        ),
    ]);
    game.world.step();

    let report = game.change(&[
        (
            "hud/label.component.ron",
            Some("(fields: (role: (type: Str)))"),
        ),
        (
            "hud/label.prefab.ron",
            Some("(components: (transform: (), text: (size: 22.0, screen: true), label: ()))"),
        ),
        ("main.prefab.ron", Some(LABELS)),
    ]);
    assert_eq!(report.failed, []);

    let world = &game.world;
    let children = world.children(world.scene().unwrap()).to_vec();
    let role = |id: EntityId| world.field(id, "label", "role").cloned();
    let roles: Vec<Option<Value>> = children[1..].iter().map(|id| role(*id)).collect();
    let expected = ["score", "lives", "message", "hint"].map(|role| Some(Value::Str(role.into())));
    assert_eq!(roles, expected);
    let shadow = world.children(children[4])[0];
    assert_eq!(role(shadow), Some(Value::Str("shadow".into())));

    let (fresh, fresh_children) = fresh_scene(&game);
    assert_eq!(children.len(), fresh_children.len());
    for (live, new) in children.iter().zip(&fresh_children) {
        assert_eq!(built(world, *live), built(&fresh, *new));
    }
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// The same for a component that changes shape in the save that gives a
/// prefab a child with it: the new child holds the values the prefab gives
/// it, in the fields the prefab names.
#[test]
fn a_child_gained_in_the_save_that_reshapes_its_component_holds_its_values() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"main\")"),
        ("tag.component.ron", "(fields: (name: (type: Str)))"),
        (
            "main.prefab.ron",
            "(children: [(components: (tag: (name: \"first\")))])",
        ),
    ]);
    game.world.step();

    let report = game.change(&[
        (
            "tag.component.ron",
            Some("(fields: (colour: (type: Str, default: \"red\"), name: (type: Str)))"),
        ),
        (
            "main.prefab.ron",
            Some("(children: [(components: (tag: (name: \"first\"))), (components: (tag: (name: \"second\")))])"),
        ),
    ]);
    assert_eq!(report.failed, []);

    let world = &game.world;
    let children = world.children(world.scene().unwrap()).to_vec();
    let tag = |id: EntityId, field: &str| world.field(id, "tag", field).cloned();
    for (child, name) in children.iter().zip(["first", "second"]) {
        assert_eq!(tag(*child, "name"), Some(Value::Str(name.into())));
        assert_eq!(tag(*child, "colour"), Some(Value::Str("red".into())));
    }
    assert_eq!(children.len(), 2);
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// AUTH-7, never half a change: a definition whose file is deleted stays
/// loaded for as long as something loaded uses it, and each use is
/// reported. It goes once nothing uses it.
#[test]
fn a_deleted_file_takes_its_definition_once_nothing_uses_it() {
    let mut game = Game::new(&[
        COUNTER,
        POKE,
        ("maths.module.nybl", "fn bump(n) {\n    return n + 1\n}\n"),
        (
            "adder.behaviour.nybl",
            "components(\"counter\")\nuse maths\n\npub fn on_poke(me, event) {\n    me.counter.n = bump(me.counter.n)\n    return me\n}\n",
        ),
        ADDER_PREFAB,
    ]);
    let adder = game.world.spawn("adder", None).unwrap();

    // The module's file goes while a behaviour imports it.
    let report = game.change(&[("maths.module.nybl", None)]);
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("adder.behaviour.nybl", None)]);
    assert!(report.failed[0].message.contains("maths"));
    assert_eq!(game.world.drain_diagnostics(), report.failed);
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 6);

    // The behaviour's file goes while a prefab attaches it. The entity
    // keeps its data and keeps reacting.
    let report = game.change(&[("adder.behaviour.nybl", None)]);
    assert_eq!(report.reloaded, []);
    assert_eq!(
        failed(&report),
        [
            ("adder.prefab.ron", Some(1)),
            ("adder.behaviour.nybl", None)
        ]
    );
    game.world.drain_diagnostics();
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 7);

    // The prefab stops attaching the behaviour: now the behaviour can go,
    // and with it the last use of the module.
    let report = game.save("adder.prefab.ron", "(components: (counter: ()))");
    assert_eq!(
        reloaded(&report),
        [
            (FileKind::Prefab, "adder"),
            (FileKind::Behaviour, "adder"),
            (FileKind::Module, "maths"),
        ]
    );
    let removed: Vec<bool> = report.reloaded.iter().map(|entry| entry.removed).collect();
    assert_eq!(removed, [false, true, true]);
    assert_eq!(report.failed, []);
    let defs = game.world.definitions();
    assert!(defs.behaviours.is_empty() && defs.modules.is_empty());
    // The entity lost the behaviour and kept the value the game gave it.
    assert_eq!(game.world.behaviours(adder), [] as [String; 0]);
    assert_eq!(game.poke(), []);
    assert_eq!(int(&game.world, adder, "counter", "n"), 7);
}

/// AUTH acceptance: new content is added to a running game without a
/// restart, and can be used at once.
#[test]
fn new_files_join_a_running_game() {
    let mut game = Game::new(&[]);
    game.world.step();
    let report = game.change(&[
        ("lamp/glow.component.ron", Some("(fields: (level: (type: Int)))")),
        ("lamp/pulse.event.ron", Some("(payload: (by: (type: Int, default: 1)))")),
        (
            "lamp/glow.behaviour.nybl",
            Some("components(\"glow\")\n\npub fn on_pulse(me, event) {\n    me.glow.level += event.by\n    return me\n}\n"),
        ),
        ("lamp/lamp.prefab.ron", Some("(behaviours: [\"glow\"])")),
        ("lamp/lamp.png", Some("not content the engine loads")),
    ]);
    assert_eq!(
        reloaded(&report),
        [
            (FileKind::Component, "glow"),
            (FileKind::Event, "pulse"),
            (FileKind::Behaviour, "glow"),
            (FileKind::Prefab, "lamp"),
        ]
    );
    assert_eq!(report.failed, []);
    let lamp = game.world.spawn("lamp", None).unwrap();
    game.world
        .send("pulse", Target::Entity(lamp), &[("by", Value::Int(4))])
        .unwrap();
    game.world.step();
    assert_eq!(int(&game.world, lamp, "glow", "level"), 4);
    assert_eq!(game.world.tick(), 2, "the world was not restarted");
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// An event waiting to be delivered is state too: it meets a changed
/// declaration the way a component does.
#[test]
fn a_queued_event_survives_a_change_to_its_declaration() {
    let mut game = Game::new(&[
        COUNTER,
        (
            "hit.event.ron",
            "(payload: (amount: (type: Int, default: 1)))",
        ),
        (
            "target.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_hit(me, event) {\n    me.counter.n = event.amount\n    return me\n}\n",
        ),
        ("target.prefab.ron", "(behaviours: [\"target\"])"),
    ]);
    let target = game.world.spawn("target", None).unwrap();
    game.world
        .send("hit", Target::Broadcast, &[("amount", Value::Int(4))])
        .unwrap();

    let report = game.change(&[
        (
            "hit.event.ron",
            Some("(payload: (bonus: (type: Int, default: 30), amount: (type: Int, default: 1)))"),
        ),
        (
            "target.behaviour.nybl",
            Some("components(\"counter\")\n\npub fn on_hit(me, event) {\n    me.counter.n = event.amount + event.bonus\n    return me\n}\n"),
        ),
    ]);
    assert_eq!(
        reloaded(&report),
        [(FileKind::Event, "hit"), (FileKind::Behaviour, "target")]
    );
    game.world.step();
    assert_eq!(game.world.drain_diagnostics(), []);
    assert_eq!(int(&game.world, target, "counter", "n"), 34);
}

#[test]
fn exported_variables_follow_the_running_behaviour_across_edits() {
    let path = "adder.behaviour.nybl";
    let script = r#"
export_var("total", "Int", 4)
components("counter")
pub fn on_poke(me, event) {
    set_var("total", get_var("total") + 1)
    me.counter.n = get_var("total")
    return me
}
"#;
    let mut game = Game::new(&[COUNTER, POKE, ADDER_PREFAB, (path, script)]);
    let first = game.world.spawn("adder", None).unwrap();
    let second = game.world.spawn("adder", None).unwrap();
    assert!(game.poke().is_empty());
    assert_eq!(int(&game.world, first, "counter", "n"), 5);
    assert_eq!(int(&game.world, second, "counter", "n"), 6);
    let snapshot = game.world.snapshot();

    let broken = script.replace("return me", r#"panic("discard write")"#);
    assert!(game.save(path, &broken).failed.is_empty());
    assert!(!game.poke().is_empty());
    assert_eq!(game.world.exports()["adder"]["total"], Value::Int(6));

    let duplicate = format!("{script}\nexport_var(\"total\", \"Int\", 0)");
    assert!(!game.save(path, &duplicate).failed.is_empty());
    let diagnostics = game.world.drain_diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("declared twice")),
        "{diagnostics:?}"
    );
    assert_eq!(game.world.exports()["adder"]["total"], Value::Int(6));

    let edited = script.replace(", 4)", ", 90)").replace("+ 1", "+ 2");
    assert!(game.save(path, &edited).failed.is_empty());
    assert!(game.poke().is_empty());
    assert_eq!(int(&game.world, second, "counter", "n"), 10);
    game.world.restore(&snapshot).unwrap();
    assert_eq!(game.world.exports()["adder"]["total"], Value::Int(6));

    assert!(
        game.save(path, r#"export_var("total", "Str", "new")"#)
            .failed
            .is_empty()
    );
    assert!(game.world.restore(&snapshot).is_err());
    assert_eq!(game.world.exports()["adder"]["total"].as_str(), Some("new"));
    assert!(game.save(path, "").failed.is_empty());
    assert!(!game.world.exports().contains_key("adder"));
}

/// A `ContentSource` that panics if touched: proves `retry_pending_deletions`
/// does no I/O when nothing is unblocked.
struct PanicSource;

impl mycelium_core::ContentSource for PanicSource {
    fn list(&self) -> Result<Vec<String>, String> {
        panic!("retry_pending_deletions must not list files when nothing is unblocked");
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        panic!("retry_pending_deletions must not read `{path}` when nothing is unblocked");
    }
}

/// Issue #47: pending deletions stay quiet while any live entity still uses
/// the deleted prefab, and remove both the prefab and its transitively
/// unblocked behaviour once the last live entity disappears.
#[test]
fn retry_pending_deletions_clears_prefab_and_behaviour_once_last_entity_goes() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"room\")"),
        ("room.prefab.ron", "()"),
        COUNTER,
        POKE,
        ("adder.behaviour.nybl", ADDER),
        ADDER_PREFAB,
    ]);
    assert!(!game.world.has_pending_deletions());
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());

    let scene = game.world.scene().unwrap();
    let first = game.world.spawn("adder", Some(scene)).unwrap();
    let _second = game.world.spawn("adder", Some(scene)).unwrap();

    let report = game.change(&[("adder.prefab.ron", None), ("adder.behaviour.nybl", None)]);
    assert_eq!(report.reloaded, []);
    assert_eq!(report.failed.len(), 2);
    assert!(game.world.has_pending_deletions());
    // While live entities exist, retry is a no-op and does not touch the source.
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());

    // Removing one entity while another still lives stays a no-op.
    assert!(game.world.remove(first));
    game.world.step();
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());

    // Reloading the scene removes the last live entity: retry now removes both
    // the prefab and the behaviour in one pass without saving any file.
    game.world.load_scene("room").unwrap();
    let source = game.source();
    let report = game
        .world
        .retry_pending_deletions(&source)
        .expect("pending deletions should be re-evaluated");
    assert_eq!(
        reloaded(&report),
        [(FileKind::Prefab, "adder"), (FileKind::Behaviour, "adder")]
    );
    assert!(report.reloaded.iter().all(|entry| entry.removed));
    assert_eq!(report.failed, []);
    assert!(!game.world.has_pending_deletions());
    let defs = game.world.definitions();
    assert!(!defs.prefabs.contains_key("adder"));
    assert!(!defs.behaviours.contains_key("adder"));
    // Nothing left pending: subsequent retries do no I/O.
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());
}

/// Issue #47: a pending scene change also blocks prefab deletion until cleared,
/// and a prefab blocked by both a live entity and another loaded prefab
/// re-evaluates once to drop the obsolete entity failure without retrying
/// forever on later ticks.
#[test]
fn retry_pending_deletions_handles_pending_scene_and_partial_unblocking() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"room\")"),
        ("room.prefab.ron", "()"),
        ("temp.prefab.ron", "()"),
        ("base.prefab.ron", "()"),
        ("wrapper.prefab.ron", "(prefab: \"base\")"),
    ]);
    let before_pending = game.world.snapshot();

    // Queue a pending scene change to `temp`, then delete `temp.prefab.ron`.
    game.world.eval("load_scene(\"temp\")").unwrap();
    let report = game.change(&[("temp.prefab.ron", None)]);
    assert_eq!(report.failed.len(), 1);
    assert!(game.world.has_pending_deletions());
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());

    // Restoring clears `pending_scene`, so `temp` is now removable.
    game.world.restore(&before_pending).unwrap();
    let source = game.source();
    let report = game
        .world
        .retry_pending_deletions(&source)
        .expect("pending scene cleared");
    assert_eq!(reloaded(&report), [(FileKind::Prefab, "temp")]);
    assert!(report.reloaded[0].removed);
    assert_eq!(report.failed, []);
    assert!(!game.world.has_pending_deletions());

    // `base` is blocked by both `wrapper.prefab.ron` (not deleted) and a live entity.
    let live = game.world.spawn("base", None).unwrap();
    let report = game.change(&[("base.prefab.ron", None)]);
    assert_eq!(report.failed.len(), 2, "{:?}", report.failed);
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());

    // Once the live entity goes, retry updates the failure list to drop the
    // obsolete entity diagnostic, then stops retrying while only `wrapper` remains.
    assert!(game.world.remove(live));
    let source = game.source();
    let report = game
        .world
        .retry_pending_deletions(&source)
        .expect("live blocker dropped");
    assert_eq!(report.reloaded, []);
    assert_eq!(report.failed.len(), 1, "{:?}", report.failed);
    assert_eq!(report.failed[0].file, "wrapper.prefab.ron");
    assert!(game.world.has_pending_deletions());
    assert!(game.world.retry_pending_deletions(&PanicSource).is_none());
}

/// Issue #52 acceptance test: removing a decoration before two keyed actors
/// during play and hot-reloading preserves each actor's entity ID, mutated
/// scripted state, and rendered name while removing the decoration.
#[test]
fn removing_decoration_before_keyed_actors_preserves_ids_state_and_names() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"plaza\")"),
        (
            "actor.component.ron",
            r#"(fields: (
                talks: (type: Int, default: 0),
                greeting: (type: Str, default: "hello"),
            ))"#,
        ),
        ("interact.event.ron", "()"),
        (
            "actor.behaviour.nybl",
            r#"components("actor", "text")

pub fn on_interact(me, event) {
    me.actor.talks += 1
    return me
}
"#,
        ),
        (
            "actor.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    text: (text: "Unnamed"),
                    actor: (),
                ),
                behaviours: ["actor"],
            )"#,
        ),
        (
            "lantern.prefab.ron",
            r#"(components: (transform: (), circle: (radius: 4.0)))"#,
        ),
        (
            "plaza.prefab.ron",
            r#"(
                children: [
                    (prefab: "lantern", name: "front_lantern"),
                    (
                        key: "ada",
                        prefab: "actor",
                        name: "Ada",
                        components: (
                            text: (text: "Ada"),
                            actor: (greeting: "Good morning"),
                        ),
                    ),
                    (
                        key: "ben",
                        prefab: "actor",
                        name: "Ben",
                        components: (
                            text: (text: "Ben"),
                            actor: (greeting: "Watch your step"),
                        ),
                    ),
                ],
            )"#,
        ),
    ]);
    game.world.step();

    let scene = game.world.scene().unwrap();
    let lantern = game.world.child_named(scene, "front_lantern").unwrap();
    let ada = game.world.child_named(scene, "Ada").unwrap();
    let ben = game.world.child_named(scene, "Ben").unwrap();

    // Interact with Ada twice and Ben once during play.
    game.world
        .send("interact", Target::Entity(ada), &[])
        .unwrap();
    game.world
        .send("interact", Target::Entity(ada), &[])
        .unwrap();
    game.world
        .send("interact", Target::Entity(ben), &[])
        .unwrap();
    game.world.step();
    assert_eq!(int(&game.world, ada, "actor", "talks"), 2);
    assert_eq!(int(&game.world, ben, "actor", "talks"), 1);

    // Live edit: delete the decoration before Ada and Ben, and tweak an
    // untouched authored field on Ben to confirm updates still reach him.
    let report = game.save(
        "plaza.prefab.ron",
        r#"(
            children: [
                (
                    key: "ada",
                    prefab: "actor",
                    name: "Ada",
                    components: (
                        text: (text: "Ada"),
                        actor: (greeting: "Good morning"),
                    ),
                ),
                (
                    key: "ben",
                    prefab: "actor",
                    name: "Ben",
                    components: (
                        text: (text: "Ben"),
                        actor: (greeting: "Mind the cobbles"),
                    ),
                ),
            ],
        )"#,
    );
    assert_eq!(reloaded(&report), [(FileKind::Prefab, "plaza")]);
    assert_eq!(report.failed, []);

    // Interact with both actors after reload and step so removals finish.
    game.world
        .send("interact", Target::Entity(ada), &[])
        .unwrap();
    game.world
        .send("interact", Target::Entity(ben), &[])
        .unwrap();
    game.world.step();
    assert_eq!(game.world.drain_diagnostics(), []);

    // The decoration is gone; both actors kept their exact entity IDs,
    // scripted state, and rendered names.
    assert!(!game.world.contains(lantern));
    assert_eq!(game.world.child_named(scene, "Ada"), Some(ada));
    assert_eq!(game.world.child_named(scene, "Ben"), Some(ben));
    assert_eq!(game.world.entity_name(ada), "Ada");
    assert_eq!(game.world.entity_name(ben), "Ben");
    assert_eq!(
        game.world.field(ada, "text", "text"),
        Some(&Value::Str("Ada".into()))
    );
    assert_eq!(
        game.world.field(ben, "text", "text"),
        Some(&Value::Str("Ben".into()))
    );
    assert_eq!(int(&game.world, ada, "actor", "talks"), 3);
    assert_eq!(int(&game.world, ben, "actor", "talks"), 2);
    assert_eq!(
        game.world.field(ada, "actor", "greeting"),
        Some(&Value::Str("Good morning".into()))
    );
    assert_eq!(
        game.world.field(ben, "actor", "greeting"),
        Some(&Value::Str("Mind the cobbles".into()))
    );
}

/// Issue #52: reordering keyed actors (including nested children) preserves
/// every actor's entity ID and runtime state while applying authored edits to
/// the matching actor.
#[test]
fn reordering_keyed_actors_preserves_ids_and_state() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"stage\")"),
        COUNTER,
        POKE,
        ("adder.behaviour.nybl", ADDER),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (
                        key: "ada",
                        name: "Ada",
                        components: (counter: (n: 10), text: (text: "Ada v1")),
                        behaviours: ["adder"],
                        children: [
                            (key: "hat", components: (counter: (n: 1))),
                            (components: (counter: (n: 2))),
                        ],
                    ),
                    (
                        key: "ben",
                        name: "Ben",
                        components: (counter: (n: 20), text: (text: "Ben v1")),
                        behaviours: ["adder"],
                    ),
                ],
            )"#,
        ),
    ]);
    game.world.step();

    let scene = game.world.scene().unwrap();
    let ada = game.world.child_named(scene, "Ada").unwrap();
    let ben = game.world.child_named(scene, "Ben").unwrap();
    let [ada_hat, ada_badge] = game.world.children(ada)[..] else {
        panic!("Ada has two children");
    };

    // Mutate runtime state on Ada, Ben, and Ada's nested children.
    game.world
        .set_field(ada, "counter", "n", Value::Int(111))
        .unwrap();
    game.world
        .set_field(ben, "counter", "n", Value::Int(222))
        .unwrap();
    game.world
        .set_field(ada_hat, "counter", "n", Value::Int(77))
        .unwrap();
    game.world
        .set_field(ada_badge, "counter", "n", Value::Int(88))
        .unwrap();

    // Swap Ada and Ben in the prefab, and edit each actor's untouched text.
    let report = game.save(
        "stage.prefab.ron",
        r#"(
            children: [
                (
                    key: "ben",
                    name: "Ben",
                    components: (counter: (n: 20), text: (text: "Ben v2")),
                    behaviours: ["adder"],
                ),
                (
                    key: "ada",
                    name: "Ada",
                    components: (counter: (n: 10), text: (text: "Ada v2")),
                    behaviours: ["adder"],
                    children: [
                        (components: (counter: (n: 2))),
                        (key: "hat", components: (counter: (n: 1))),
                    ],
                ),
            ],
        )"#,
    );
    assert_eq!(report.failed, []);
    game.world.step();

    assert_eq!(game.world.child_named(scene, "Ada"), Some(ada));
    assert_eq!(game.world.child_named(scene, "Ben"), Some(ben));
    assert_eq!(int(&game.world, ada, "counter", "n"), 111);
    assert_eq!(int(&game.world, ben, "counter", "n"), 222);
    assert_eq!(int(&game.world, ada_hat, "counter", "n"), 77);
    assert_eq!(int(&game.world, ada_badge, "counter", "n"), 88);
    assert_eq!(
        game.world.field(ada, "text", "text"),
        Some(&Value::Str("Ada v2".into()))
    );
    assert_eq!(
        game.world.field(ben, "text", "text"),
        Some(&Value::Str("Ben v2".into()))
    );
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// Issue #52: inserting a new keyed child before existing keyed and unkeyed
/// siblings spawns the new child without disturbing either keyed or unkeyed
/// existing siblings.
#[test]
fn inserting_keyed_child_before_existing_siblings_preserves_keyed_and_unkeyed() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"room\")"),
        COUNTER,
        (
            "spawner.behaviour.nybl",
            "components(\"counter\")\n\npub fn on_spawned(me, event) {\n    me.counter.n += 100\n    return me\n}\n",
        ),
        (
            "room.prefab.ron",
            r#"(
                children: [
                    (name: "deco", components: (counter: (n: 1))),
                    (key: "ada", name: "Ada", components: (counter: (n: 2))),
                ],
            )"#,
        ),
    ]);
    game.world.step();

    let scene = game.world.scene().unwrap();
    let deco = game.world.child_named(scene, "deco").unwrap();
    let ada = game.world.child_named(scene, "Ada").unwrap();
    game.world
        .set_field(deco, "counter", "n", Value::Int(51))
        .unwrap();
    game.world
        .set_field(ada, "counter", "n", Value::Int(52))
        .unwrap();

    // Insert keyed Carol ahead of both the unkeyed decoration and keyed Ada.
    let report = game.save(
        "room.prefab.ron",
        r#"(
            children: [
                (key: "carol", name: "Carol", components: (counter: (n: 3)), behaviours: ["spawner"]),
                (name: "deco", components: (counter: (n: 1))),
                (key: "ada", name: "Ada", components: (counter: (n: 2))),
            ],
        )"#,
    );
    assert_eq!(report.failed, []);
    game.world.step();

    let carol = game.world.child_named(scene, "Carol").unwrap();
    assert_ne!(carol, deco);
    assert_ne!(carol, ada);
    assert_eq!(game.world.child_named(scene, "deco"), Some(deco));
    assert_eq!(game.world.child_named(scene, "Ada"), Some(ada));
    assert_eq!(int(&game.world, carol, "counter", "n"), 103);
    assert_eq!(int(&game.world, deco, "counter", "n"), 51);
    assert_eq!(int(&game.world, ada, "counter", "n"), 52);

    // A keyed child removed at runtime stays removed on later reloads.
    assert!(game.world.remove(ada));
    game.world.step();
    let report = game.save(
        "room.prefab.ron",
        r#"(
            children: [
                (key: "carol", name: "Carol", components: (counter: (n: 3)), behaviours: ["spawner"]),
                (name: "deco", components: (counter: (n: 1))),
                (key: "ada", name: "Ada", components: (counter: (n: 99))),
            ],
        )"#,
    );
    assert_eq!(report.failed, []);
    game.world.step();
    assert_eq!(game.world.child_named(scene, "Ada"), None);
    assert_eq!(game.world.child_named(scene, "Carol"), Some(carol));
    assert_eq!(game.world.child_named(scene, "deco"), Some(deco));
    assert_eq!(game.world.drain_diagnostics(), []);
}

/// Issue #52: empty keys, duplicate sibling keys, root-level keys, and
/// inherited sibling key collisions fail validation with clear messages and
/// line numbers, leaving the last good prefab running.
#[test]
fn invalid_prefab_child_keys_are_rejected_with_line_numbers() {
    let mut game = Game::new(&[
        ("game.ron", "(start_scene: \"derived\")"),
        COUNTER,
        (
            "base.prefab.ron",
            r#"(
                children: [
                    (key: "ada", name: "Ada", components: (counter: (n: 1))),
                ],
            )"#,
        ),
        (
            "derived.prefab.ron",
            r#"(
                prefab: "base",
                children: [
                    (key: "ben", name: "Ben", components: (counter: (n: 2))),
                ],
            )"#,
        ),
    ]);
    let scene = game.world.scene().unwrap();
    let ada = game.world.child_named(scene, "Ada").unwrap();
    let ben = game.world.child_named(scene, "Ben").unwrap();

    // Empty child key is rejected on its line.
    let report = game.save(
        "derived.prefab.ron",
        "(\n  prefab: \"base\",\n  children: [\n    (key: \"\", name: \"Ben\"),\n  ],\n)",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("derived.prefab.ron", Some(4))]);
    assert!(
        report.failed[0].message.contains("empty"),
        "{:?}",
        report.failed[0]
    );

    // Duplicate sibling key in the same children list is rejected on its line.
    let report = game.save(
        "derived.prefab.ron",
        "(\n  prefab: \"base\",\n  children: [\n    (key: \"ben\", name: \"Ben\"),\n    (key: \"ben\", name: \"Ben2\"),\n  ],\n)",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("derived.prefab.ron", Some(5))]);
    assert!(
        report.failed[0].message.contains("duplicate") && report.failed[0].message.contains("ben"),
        "{:?}",
        report.failed[0]
    );

    // Root-level `key` is not accepted on a prefab root.
    let report = game.save(
        "derived.prefab.ron",
        "(\n  key: \"root\",\n  prefab: \"base\",\n)",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("derived.prefab.ron", Some(2))]);

    // Derived prefab defining a child key already defined by its base prefab is rejected.
    let report = game.save(
        "derived.prefab.ron",
        "(\n  prefab: \"base\",\n  children: [\n    (key: \"ada\", name: \"ShadowAda\"),\n  ],\n)",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("derived.prefab.ron", Some(4))]);
    assert!(
        report.failed[0].message.contains("ada") && report.failed[0].message.contains("base"),
        "{:?}",
        report.failed[0]
    );

    // Restore derived.prefab.ron to valid before testing a conflicting edit to base.prefab.ron.
    let report = game.save(
        "derived.prefab.ron",
        r#"(
            prefab: "base",
            children: [
                (key: "ben", name: "Ben", components: (counter: (n: 2))),
            ],
        )"#,
    );
    assert_eq!(report.failed, []);

    // Base prefab edited to introduce a child key that collides with an
    // existing derived prefab is also rejected, leaving base running as before.
    let report = game.save(
        "base.prefab.ron",
        "(\n  children: [\n    (key: \"ada\", name: \"Ada\"),\n    (key: \"ben\", name: \"BaseBen\"),\n  ],\n)",
    );
    assert_eq!(report.reloaded, []);
    assert_eq!(failed(&report), [("base.prefab.ron", Some(4))]);
    assert!(
        report.failed[0].message.contains("ben") && report.failed[0].message.contains("derived"),
        "{:?}",
        report.failed[0]
    );

    // Initial load_project also reports an inherited child key collision.
    let mut fresh = World::new(1);
    let colliding = MemorySource::new()
        .with("game.ron", "()")
        .with("base.prefab.ron", "(children: [(key: \"ada\")])")
        .with(
            "derived.prefab.ron",
            "(\n  prefab: \"base\",\n  children: [\n    (key: \"ada\"),\n  ],\n)",
        );
    assert!(!fresh.load_project(&colliding));
    let diagnostics = fresh.drain_diagnostics();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].file, "derived.prefab.ron");
    assert_eq!(diagnostics[0].line, Some(4));
    assert!(diagnostics[0].message.contains("ada"));

    // None of the invalid edits disturbed the running world.
    assert_eq!(game.world.child_named(scene, "Ada"), Some(ada));
    assert_eq!(game.world.child_named(scene, "Ben"), Some(ben));
    assert_eq!(int(&game.world, ada, "counter", "n"), 1);
    assert_eq!(int(&game.world, ben, "counter", "n"), 2);
}
