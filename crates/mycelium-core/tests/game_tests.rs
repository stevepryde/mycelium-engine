//! Game tests run headless (issue #13; WORLD-15).

mod common;

use common::{load_clean, source};
use mycelium_core::{DiagnosticKind, TEST_API, TestReport, TestResult, Value, World, run_tests};
use serde_json::json;

/// A game with a paddle that climbs at 120 units a second while `up` is
/// held and counts the presses, at 60 steps a second; and a start scene and
/// a root prefab that put five entities in a world that is played.
const GAME: &[(&str, &str)] = &[
    (
        "game.ron",
        r#"(root: "session", start_scene: "court", tick_rate: 60, actions: (up: ["KeyW"]))"#,
    ),
    (
        "paddle.component.ron",
        "(fields: (speed: (type: Float, default: 120.0), presses: (type: Int)))",
    ),
    ("shove.event.ron", "(payload: (by: (type: Float)))"),
    (
        "paddle.behaviour.nybl",
        r#"components("transform", "paddle")

pub fn on_tick(me, event) {
    if action_held("up") {
        me.transform.position.y += me.paddle.speed * event.dt
    }
    return me
}

pub fn on_action_pressed(me, event) {
    me.paddle.presses += 1
    return me
}

pub fn on_shove(me, event) {
    me.transform.position.x += event.by
    return me
}
"#,
    ),
    ("paddle.prefab.ron", r#"(behaviours: ["paddle"])"#),
    ("session.prefab.ron", "(components: (transform: ()))"),
    (
        "court.prefab.ron",
        r#"(children: [(prefab: "paddle"), (prefab: "paddle"), (components: (transform: ()))])"#,
    ),
];

/// Run the game's tests with `tests` as its test files.
fn run(tests: &[(&str, &str)], filter: Option<&str>) -> TestReport {
    let files: Vec<(&str, &str)> = GAME.iter().chain(tests).copied().collect();
    run_tests(&source(&files), filter)
}

fn named<'a>(report: &'a TestReport, name: &str) -> &'a TestResult {
    report
        .tests
        .iter()
        .find(|test| test.name == name)
        .unwrap_or_else(|| panic!("no test `{name}` in {:?}", report.tests))
}

/// Line 5 holds the expectation the two tests below differ in.
fn paddle_test(presses: &str) -> String {
    format!(
        r#"pub fn test_holding_up_climbs() {{
    let paddle = spawn("paddle")
    set_action("up", true)
    step(30)
    assert_eq(get(paddle, "paddle").presses, {presses})
    assert_near(get(paddle, "transform").position.y, 60.0, 0.000001)
    set_action("up", false)
    send_to(paddle, "shove", {{"by": 2.5}})
    step()
    assert_near(get(paddle, "transform").position.y, 60.0, 0.000001)
    assert_eq(get(paddle, "transform").position.x, 2.5)
    assert_eq(tick(), 31)
}}
"#
    )
}

/// Issue #13: a test builds a world from one prefab, feeds input and an
/// event, steps and compares component values, with no window. Half a
/// second held at 120 a second is 60.
#[test]
fn a_test_builds_a_world_from_one_prefab_and_checks_it() {
    let report = run(&[("paddle.test.nybl", &paddle_test("1"))], None);

    assert_eq!(report.problems, []);
    assert_eq!(report.content, []);
    assert_eq!(report.tests.len(), 1);
    let test = &report.tests[0];
    assert_eq!(test.name, "paddle::test_holding_up_climbs");
    assert_eq!(test.file, "paddle.test.nybl");
    assert_eq!(test.line, 1);
    assert_eq!(test.failure, None);
    assert!(test.passed);
    assert_eq!(test.diagnostics, []);
}

/// The same test expecting the wrong thing fails, and says where, what it
/// expected and what it found.
#[test]
fn a_wrong_expectation_fails_with_file_line_expected_and_actual() {
    let report = run(&[("ai/paddle.test.nybl", &paddle_test("2"))], None);

    assert_eq!(report.problems, []);
    let test = named(&report, "paddle::test_holding_up_climbs");
    assert!(!test.passed);
    let failure = test.failure.as_ref().unwrap();
    assert_eq!(failure.file, "ai/paddle.test.nybl");
    assert_eq!(failure.line, Some(5));
    assert_eq!(failure.expected, Some(json!(2)));
    assert_eq!(failure.actual, Some(json!(1)));
}

/// A failing test, an erroring test and a test file that does not parse
/// each leave the others to run.
#[test]
fn a_failing_or_erroring_test_does_not_stop_the_others() {
    let report = run(
        &[
            (
                "a.test.nybl",
                r#"pub fn test_fails() {
    assert(1 > 2, "one is not more than two")
}

pub fn test_errors() {
    let paddle = spawn("paddle")
    spawn("no_such_prefab")
}

pub fn test_cannot_be_caught() {
    let caught = try_call(fn() { assert_eq(1, 2) })
}

pub fn test_passes() {
    assert_near(1.0, 1.05, 0.1)
}
"#,
            ),
            ("b.test.nybl", "pub fn test_broken( {\n"),
            (
                "c.test.nybl",
                "pub fn test_after_the_broken_file() {\n    assert(true)\n}\n",
            ),
        ],
        None,
    );

    let outcome: Vec<(&str, bool)> = report
        .tests
        .iter()
        .map(|test| (test.name.as_str(), test.passed))
        .collect();
    assert_eq!(
        outcome,
        [
            ("a::test_fails", false),
            ("a::test_errors", false),
            ("a::test_cannot_be_caught", false),
            ("a::test_passes", true),
            ("c::test_after_the_broken_file", true),
        ]
    );
    let fails = named(&report, "a::test_fails").failure.as_ref().unwrap();
    assert_eq!(fails.line, Some(2));
    assert!(fails.message.contains("one is not more than two"));
    assert_eq!(
        (&fails.expected, &fails.actual),
        (&Some(json!(true)), &Some(json!(false)))
    );
    // An error is a failure with its line and no comparison.
    let errors = named(&report, "a::test_errors").failure.as_ref().unwrap();
    assert_eq!(errors.line, Some(7));
    assert!(
        errors.message.contains("no_such_prefab"),
        "{}",
        errors.message
    );
    assert_eq!((&errors.expected, &errors.actual), (&None, &None));
    assert_eq!(
        named(&report, "a::test_cannot_be_caught")
            .failure
            .as_ref()
            .unwrap()
            .line,
        Some(11)
    );
    // The file that does not parse is reported with its line.
    assert_eq!(report.problems.len(), 1);
    assert_eq!(report.problems[0].file, "b.test.nybl");
    assert!(report.problems[0].line.is_some());
}

/// WORLD-15: a test's world holds only what the test puts in it. The game's
/// root prefab and start scene are not built, and nothing is left over from
/// the test before.
#[test]
fn a_test_world_holds_only_what_the_test_put_in_it() {
    let report = run(
        &[(
            "world.test.nybl",
            r#"pub fn test_starts_empty_then_holds_one_prefab() {
    assert_eq(find("transform"), [])
    assert_eq(scene(), none)
    assert_eq(children(root()), [])
    assert_eq(tick(), 0)
    let paddle = spawn("paddle")
    assert_eq(find("transform"), [paddle])
    assert_eq(children(root()), [paddle])
}

pub fn test_the_one_before_left_nothing() {
    assert_eq(find("paddle"), [])
}

pub fn test_loads_a_scene() {
    load_scene("court")
    assert_eq(find("paddle").len(), 2)
    assert_eq(find("transform").len(), 3)
    assert_eq(children(scene()).len(), 3)
    remove(find("paddle")[0])
    assert_eq(find("paddle").len(), 1)
}
"#,
        )],
        None,
    );

    assert_eq!(report.problems, []);
    for test in &report.tests {
        assert_eq!(test.failure, None, "{}", test.name);
    }
    assert_eq!(report.tests.len(), 3);
}

/// A test file is no part of the game: a world that is played loads
/// without it and without a word about it, and a reload passes it by.
#[test]
fn test_files_never_load_into_a_game_world() {
    let test = (
        "paddle/paddle.test.nybl",
        "pub fn test_nothing() {\n    this is not even nybl\n}\n",
    );
    let files: Vec<(&str, &str)> = GAME.iter().copied().chain([test]).collect();

    let mut world = load_clean(&files);

    assert_eq!(world.entities().count(), 5);
    let behaviours: Vec<&String> = world.definitions().behaviours.keys().collect();
    assert_eq!(behaviours, ["paddle"]);
    let report = world.reload(&source(&files), &[test.0.to_string()]);
    assert_eq!((report.reloaded, report.failed), (vec![], vec![]));
    assert_eq!(world.drain_diagnostics(), []);
}

/// Tests are deterministic: every test's world starts from the same seed,
/// and a test may set another.
#[test]
fn every_test_starts_from_the_same_seed_and_may_set_its_own() {
    let report = run(
        &[(
            "dice.test.nybl",
            r#"pub fn test_first() {
    print(random_int(0, 1000000))
}

pub fn test_second() {
    print(random_int(0, 1000000))
}

pub fn test_seeded() {
    seed(99)
    print(random_int(0, 1000000))
}

pub fn test_seeded_again() {
    seed(99)
    print(random_int(0, 1000000))
}
"#,
        )],
        None,
    );

    let printed = |name: &str| {
        let test = named(&report, name);
        assert_eq!(test.failure, None);
        assert_eq!(test.diagnostics.len(), 1);
        assert_eq!(test.diagnostics[0].kind, DiagnosticKind::Log);
        test.diagnostics[0].message.clone()
    };
    assert_eq!(printed("dice::test_first"), printed("dice::test_second"));
    assert_eq!(
        printed("dice::test_seeded"),
        printed("dice::test_seeded_again")
    );
    assert_ne!(printed("dice::test_first"), printed("dice::test_seeded"));
}

/// The runner runs every test, or those whose name contains the filter.
#[test]
fn tests_are_picked_by_name() {
    let tests = [
        (
            "paddle.test.nybl",
            "pub fn test_up() {\n}\npub fn test_down() {\n}\n",
        ),
        ("ball.test.nybl", "pub fn test_up() {\n}\n"),
    ];
    let names = |filter| -> Vec<String> {
        let report = run(&tests, filter);
        assert_eq!(report.problems, []);
        report.tests.into_iter().map(|test| test.name).collect()
    };

    assert_eq!(
        names(None),
        ["ball::test_up", "paddle::test_up", "paddle::test_down"]
    );
    assert_eq!(names(Some("test_up")), ["ball::test_up", "paddle::test_up"]);
    assert_eq!(
        names(Some("paddle::")),
        ["paddle::test_up", "paddle::test_down"]
    );
    assert_eq!(names(Some("paddle::test_down")), ["paddle::test_down"]);
    assert_eq!(names(Some("nothing")), Vec::<String>::new());
}

/// What the test's world reported while it ran comes back with the test,
/// and what the game's content reported while loading comes back once.
#[test]
fn a_test_returns_what_its_world_reported() {
    let report = run(
        &[
            (
                "faulty.behaviour.nybl",
                "pub fn on_tick(me, event) {\n    return me\n}\n\npub fn on_shove(me, event) {\n    panic(\"ouch\")\n}\n",
            ),
            ("faulty.prefab.ron", r#"(behaviours: ["faulty"])"#),
            ("stray.prefab.ron", "(components: (no_such_component: ()))"),
            (
                "faulty.test.nybl",
                "pub fn test_shoving_it() {\n    send_to(spawn(\"faulty\"), \"shove\")\n    step()\n}\n\npub fn test_leaving_it_alone() {\n    spawn(\"faulty\")\n    step()\n}\n",
            ),
        ],
        None,
    );

    let shoved = named(&report, "faulty::test_shoving_it");
    assert!(shoved.passed);
    let reported: Vec<_> = shoved
        .diagnostics
        .iter()
        .map(|report| (report.kind, report.file.as_str(), report.line))
        .collect();
    assert_eq!(
        reported,
        [(DiagnosticKind::Script, "faulty.behaviour.nybl", Some(6))]
    );
    assert_eq!(
        named(&report, "faulty::test_leaving_it_alone").diagnostics,
        []
    );
    let content: Vec<_> = report
        .content
        .iter()
        .map(|report| (report.kind, report.file.as_str()))
        .collect();
    assert_eq!(content, [(DiagnosticKind::Content, "stray.prefab.ron")]);
}

/// A test file holds tests and their helpers, and a request that names
/// something that is not there fails the test at its line instead of doing
/// nothing.
#[test]
fn mistakes_in_a_test_file_are_reported() {
    let report = run(
        &[
            ("loose.test.nybl", "let count = 0\npub fn test_it() {\n}\n"),
            (
                "public.test.nybl",
                "pub fn helper() {\n}\npub fn test_it() {\n}\n",
            ),
            (
                "strict.test.nybl",
                "pub fn test_set_on_nothing() {\n    set(41, \"paddle\", \"speed\", 1.0)\n}\n\npub fn test_unknown_action() {\n    set_action(\"jump\", true)\n}\n\npub fn test_engine_event() {\n    send(\"tick\")\n}\n",
            ),
        ],
        None,
    );

    let problems: Vec<_> = report
        .problems
        .iter()
        .map(|problem| (problem.file.as_str(), problem.line))
        .collect();
    assert_eq!(
        problems,
        [("loose.test.nybl", Some(1)), ("public.test.nybl", Some(1))]
    );
    let lines: Vec<_> = report
        .tests
        .iter()
        .map(|test| {
            (
                test.name.as_str(),
                test.failure.as_ref().and_then(|failure| failure.line),
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            ("strict::test_set_on_nothing", Some(2)),
            ("strict::test_unknown_action", Some(6)),
            ("strict::test_engine_event", Some(10)),
        ]
    );
}

/// A test may catch an error, to check that a call is refused. A failed
/// assertion is what it cannot catch.
#[test]
fn a_test_can_check_that_a_call_is_refused() {
    let report = run(
        &[(
            "refusals.test.nybl",
            r#"pub fn test_removing_what_is_not_there_is_refused() {
    let refused = try_call(fn() { return remove(999) })
    assert(refused.is_err(), "remove(999) went through")
    let allowed = try_call(fn() { return remove(spawn("paddle")) })
    assert(allowed.is_ok(), "removing a paddle was refused")
}

pub fn test_a_caught_assertion_still_fails() {
    let caught = try_call(fn() { assert(false, "it does not hold") })
}
"#,
        )],
        None,
    );
    assert_eq!(report.problems, []);
    let refused = named(
        &report,
        "refusals::test_removing_what_is_not_there_is_refused",
    );
    assert_eq!(refused.failure, None);
    let caught = named(&report, "refusals::test_a_caught_assertion_still_fails");
    assert_eq!(caught.failure.as_ref().unwrap().line, Some(9));
}

/// What a failing test said, by test name within `records.test.nybl`.
fn message<'a>(report: &'a TestReport, test: &str) -> &'a str {
    let name = format!("records::{test}");
    let failure = named(report, &name).failure.as_ref();
    &failure.unwrap_or_else(|| panic!("{name} passed")).message
}

/// A component read with `get` equals a map of the same fields and values,
/// and so does a Vec2, alone or as a field. A field that differs, that the
/// map lacks or that the component lacks fails the test and is named.
/// `assert_near` takes them the same way, each number within the tolerance.
#[test]
fn a_component_compares_with_a_map_field_by_field() {
    let report = run(
        &[(
            "records.test.nybl",
            r#"pub fn test_equal() {
    let paddle = spawn("paddle")
    assert_eq(get(paddle, "paddle"), {"speed": 120.0, "presses": 0})
    assert_eq({"presses": 0, "speed": 120}, get(paddle, "paddle"))
    assert_eq(get(paddle, "transform").position, {"x": 0, "y": 0})
    assert_eq(get(paddle, "transform"), {
        "position": {"x": 0.0, "y": 0.0},
        "rotation": 0.0,
        "scale": vec2(1.0, 1.0),
    })
    assert_eq([get(paddle, "transform").scale], [{"x": 1.0, "y": 1.0}])
}

pub fn test_a_field_differs() {
    assert_eq(get(spawn("paddle"), "paddle"), {"speed": 120.0, "presses": 3})
}

pub fn test_the_map_lacks_a_field() {
    assert_eq(get(spawn("paddle"), "paddle"), {"speed": 120.0})
}

pub fn test_the_component_lacks_a_field() {
    assert_eq(get(spawn("paddle"), "paddle"), {"speed": 120.0, "presses": 0, "lives": 3})
}

pub fn test_a_field_of_a_field_differs() {
    assert_eq(get(spawn("paddle"), "transform"), {
        "position": {"x": 0.0, "y": 7.0},
        "rotation": 0.0,
        "scale": vec2(1.0, 1.0),
    })
}

pub fn test_near() {
    let paddle = spawn("paddle")
    set(paddle, "transform", "position", vec2(10.0004, 20.0))
    assert_near(get(paddle, "transform").position, vec2(10.0, 20.0), 0.001)
    assert_near(get(paddle, "transform").position, {"x": 10.0, "y": 20.0}, 0.001)
    assert_near(get(paddle, "paddle"), {"speed": 120.0005, "presses": 0}, 0.001)
}

pub fn test_not_near() {
    let paddle = spawn("paddle")
    set(paddle, "transform", "position", vec2(10.0, 20.5))
    assert_near(get(paddle, "transform").position, vec2(10.0, 20.0), 0.001)
}
"#,
        )],
        None,
    );
    assert_eq!(report.problems, []);
    for passes in ["records::test_equal", "records::test_near"] {
        assert_eq!(named(&report, passes).failure, None, "{passes}");
    }

    let differs = message(&report, "test_a_field_differs");
    assert!(differs.contains("`presses`"), "{differs}");
    assert!(!differs.contains("`speed`"), "{differs}");
    // The report still holds the two values whole.
    let failure = named(&report, "records::test_a_field_differs")
        .failure
        .as_ref();
    let failure = failure.unwrap();
    assert_eq!(
        failure.expected,
        Some(json!({"speed": 120.0, "presses": 3}))
    );
    assert_eq!(failure.actual, Some(json!({"speed": 120.0, "presses": 0})));

    let lacks = message(&report, "test_the_map_lacks_a_field");
    assert!(lacks.contains("`presses`"), "{lacks}");
    let lacks = message(&report, "test_the_component_lacks_a_field");
    assert!(lacks.contains("`lives`"), "{lacks}");
    let nested = message(&report, "test_a_field_of_a_field_differs");
    assert!(nested.contains("`position.y`"), "{nested}");
    let far = message(&report, "test_not_near");
    assert!(far.contains("`y`") && !far.contains("`x`"), "{far}");
}

/// A title-to-gameplay game with a configured `root` controller prefab and
/// `start_scene`, used to verify `boot_game()` matches standalone `load_project`.
const BOOT_GAME: &[(&str, &str)] = &[
    (
        "game.ron",
        r#"(
            root: "route",
            start_scene: "title",
            tick_rate: 60,
            actions: (confirm: ["Enter"]),
        )"#,
    ),
    (
        "route.component.ron",
        r#"(fields: (
            stage: (type: Str, default: "init"),
            events: (type: List(Str)),
            roll: (type: Int),
            scene_id: (type: Entity),
        ))"#,
    ),
    (
        "marker.component.ron",
        r#"(fields: (label: (type: Str)))"#,
    ),
    (
        "route.behaviour.nybl",
        r#"components("route")

fn note(me, text) {
    let events = me.route.events
    events.push(text)
    me.route.events = events
    return me
}

pub fn on_spawned(me, event) {
    let id = me.id
    me.route.roll = random_int(0, 1000000)
    return note(me, "root_spawned:{id}")
}

pub fn on_scene_loaded(me, event) {
    let name = event.scene
    me.route.stage = name
    me.route.scene_id = scene()
    return note(me, "scene_loaded:{name}")
}

pub fn on_player_joined(me, event) {
    let player = event.player
    return note(me, "player_joined:{player}")
}

pub fn on_action_pressed(me, event) {
    let action = event.action
    if action == "confirm" && me.route.stage == "title" {
        load_scene("coast")
        return note(me, "action:{action}")
    }
    return me
}
"#,
    ),
    (
        "scene_banner.behaviour.nybl",
        r#"components("marker")

pub fn on_spawned(me, event) {
    let id = me.id
    let label = me.marker.label
    let r = get(root(), "route")
    let events = r.events
    events.push("scene_spawned:{label}:{id}")
    set(root(), "route", "events", events)
    return me
}
"#,
    ),
    (
        "route.prefab.ron",
        r#"(
            behaviours: ["route"],
            children: [(components: (marker: (label: "hud")))],
        )"#,
    ),
    (
        "title.prefab.ron",
        r#"(
            components: (marker: (label: "title")),
            behaviours: ["scene_banner"],
            children: [(components: (marker: (label: "logo")))],
        )"#,
    ),
    (
        "coast.prefab.ron",
        r#"(
            components: (marker: (label: "coast")),
            behaviours: ["scene_banner"],
        )"#,
    ),
];

/// Issue #50: `boot_game()` boots the configured `root` prefab onto `root()`,
/// loads `start_scene`, and queues startup events identically to a standalone
/// `World::load_project` launch, while leaving tests that omit `boot_game()`
/// in the existing bare-world default.
#[test]
fn boot_game_matches_standalone_load_project_and_keeps_bare_default() {
    assert!(TEST_API.iter().any(|f| f.name == "boot_game"));

    // Run the standalone reference with seed 1 (default test seed) and seed 42.
    let run_standalone = |seed: u64| {
        let mut world = World::new(seed);
        let clean = world.load_project(&source(BOOT_GAME));
        assert!(clean, "{:?}", world.drain_diagnostics());
        assert_eq!(world.drain_diagnostics(), []);
        let root_id = world.root();
        let initial_scene = world.scene().unwrap();
        world.step();
        world.set_action("confirm", true, 1.0);
        world.step();
        // `load_scene("coast")` requested in tick 2 takes effect at start of tick 3.
        world.step();
        assert_eq!(world.drain_diagnostics(), []);
        let events: Vec<String> = world
            .field(root_id, "route", "events")
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let roll = match world.field(root_id, "route", "roll").unwrap() {
            Value::Int(n) => *n,
            other => panic!("expected int roll, got {other:?}"),
        };
        let stage = world
            .field(root_id, "route", "stage")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        let final_scene = world.scene().unwrap();
        (root_id.0, initial_scene.0, final_scene.0, stage, roll, events)
    };

    let (root_id, init_scene, final_scene, stage, roll_1, events_1) = run_standalone(1);
    let (_, _, _, _, roll_42, events_42) = run_standalone(42);
    assert_eq!(root_id, 1);
    assert_eq!(stage, "coast");
    assert_ne!(roll_1, roll_42);
    assert_eq!(
        events_1,
        vec![
            "root_spawned:1".to_string(),
            format!("scene_spawned:title:{init_scene}"),
            "scene_loaded:title".to_string(),
            "player_joined:1".to_string(),
            "action:confirm".to_string(),
            format!("scene_spawned:coast:{final_scene}"),
            "scene_loaded:coast".to_string(),
        ]
    );
    assert_eq!(events_42, events_1);

    let events_nybl: String = events_1
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(", ");

    let test_file = format!(
        r#"pub fn test_bare_default_unchanged() {{
    assert_eq(root(), 1)
    assert_eq(get(root(), "route"), none)
    assert_eq(scene(), none)
    assert_eq(children(root()), [])
    step()
    assert_eq(get(root(), "route"), none)
}}

pub fn test_boot_game_matches_standalone() {{
    boot_game()
    assert_eq(root(), {root_id})
    assert_eq(scene(), {init_scene})
    assert_eq(get(root(), "route").stage, "init")
    assert_eq(get(root(), "route").events, [])

    step()
    assert_eq(get(root(), "route").stage, "title")
    assert_eq(get(root(), "route").scene_id, {init_scene})
    assert_eq(get(root(), "route").roll, {roll_1})

    set_action("confirm", true)
    step()
    step()
    assert_eq(scene(), {final_scene})
    assert_eq(get(root(), "route").stage, "coast")
    assert_eq(get(root(), "route").scene_id, {final_scene})
    assert_eq(get(root(), "route").events, [{events_nybl}])
}}

pub fn test_seed_before_boot_game() {{
    seed(42)
    boot_game()
    step()
    assert_eq(get(root(), "route").roll, {roll_42})
    set_action("confirm", true)
    step(2)
    assert_eq(get(root(), "route").stage, "coast")
    assert_eq(get(root(), "route").events, [{events_nybl}])
}}
"#
    );

    let files: Vec<(&str, &str)> = BOOT_GAME
        .iter()
        .copied()
        .chain([("boot.test.nybl", test_file.as_str())])
        .collect();
    let report = run_tests(&source(&files), None);
    assert_eq!(report.problems, []);
    assert_eq!(report.content, []);
    assert_eq!(report.tests.len(), 3);
    for test in &report.tests {
        assert_eq!(test.failure, None, "{}", test.name);
        assert_eq!(test.diagnostics, [], "{}", test.name);
    }
}

/// Issue #50: `boot_game()` succeeds gracefully when `root` and/or `start_scene`
/// are omitted from `game.ron`, and still rejects a second `boot_game()` call.
#[test]
fn boot_game_handles_omitted_root_and_start_scene() {
    let cases = [
        ("neither", "()", false, false),
        ("root_only", r#"(root: "session")"#, true, false),
        ("scene_only", r#"(start_scene: "court")"#, false, true),
    ];

    for (label, game_ron, has_root, has_scene) in cases {
        let test_src = format!(
            r#"pub fn test_boot() {{
    boot_game()
    assert_eq(get(root(), "transform") != none, {has_root})
    assert_eq(scene() != none, {has_scene})
    step()
    let again = try_call(fn() {{ boot_game() }})
    assert(again.is_err(), "second boot_game() must fail")
}}

pub fn test_double_boot_without_step() {{
    boot_game()
    let again = try_call(fn() {{ boot_game() }})
    assert(again.is_err(), "second boot_game() must fail even before stepping")
}}
"#
        );
        let files = [
            ("game.ron", game_ron),
            ("session.prefab.ron", "(components: (transform: ()))"),
            ("court.prefab.ron", "(components: (transform: ()))"),
            ("omitted.test.nybl", test_src.as_str()),
        ];
        let report = run_tests(&source(&files), None);
        assert_eq!(report.problems, [], "{label}");
        assert_eq!(report.content, [], "{label}");
        for test in &report.tests {
            assert_eq!(test.failure, None, "{label}: {}", test.name);
        }
    }
}

/// Issue #50: `boot_game()` fails with a clear runtime error if called twice,
/// with arguments, or after the world is no longer bare (spawning, loading a
/// scene, stepping, setting actions, or queuing events).
#[test]
fn boot_game_refuses_non_bare_world_and_misuse() {
    let report = run(
        &[(
            "misuse.test.nybl",
            r#"pub fn test_twice() {
    boot_game()
    boot_game()
}

pub fn test_after_spawn() {
    spawn("paddle")
    boot_game()
}

pub fn test_after_load_scene() {
    load_scene("court")
    boot_game()
}

pub fn test_after_step() {
    step()
    boot_game()
}

pub fn test_after_set_action() {
    set_action("up", true)
    boot_game()
}

pub fn test_after_send() {
    send("shove", {"by": 1.0})
    boot_game()
}

pub fn test_with_args() {
    boot_game(1)
}
"#,
        )],
        None,
    );

    assert_eq!(report.problems, []);
    let expected = [
        ("misuse::test_twice", 3, "boot_game()"),
        ("misuse::test_after_spawn", 8, "fresh test world"),
        ("misuse::test_after_load_scene", 13, "fresh test world"),
        ("misuse::test_after_step", 18, "fresh test world"),
        ("misuse::test_after_set_action", 23, "fresh test world"),
        ("misuse::test_after_send", 28, "fresh test world"),
        ("misuse::test_with_args", 32, "usage: boot_game()"),
    ];
    for (name, line, needle) in expected {
        let test = named(&report, name);
        assert!(!test.passed, "{name} should fail");
        let failure = test.failure.as_ref().unwrap();
        assert_eq!(failure.line, Some(line), "{name}: {failure:?}");
        assert!(
            failure.message.contains(needle),
            "{name}: expected `{needle}` in `{}`",
            failure.message
        );
    }
}
