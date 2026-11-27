//! Live scripted play controller (`PlayScript`, issue #41).

mod common;

use std::time::Instant;

use common::{load_clean, only};
use mycelium_core::{PlayScript, PlayTick, Value, World};
use serde_json::json;

const STEER_GAME: &[(&str, &str)] = &[
    (
        "game.ron",
        r#"(
            start_scene: "arena",
            tick_rate: 60,
            max_script_steps: 2000,
            actions: (
                left: ["ArrowLeft"],
                right: ["ArrowRight"],
                fire: ["Space"],
            ),
        )"#,
    ),
    (
        "actor.component.ron",
        "(fields: (shots: (type: Int), releases: (type: Int)))",
    ),
    (
        "target.component.ron",
        "(fields: (x: (type: Float, default: 120.0)))",
    ),
    ("goal.event.ron", "(payload: ())"),
    (
        "dist.ask.ron",
        "(params: (to: (type: Float)), answer: (type: Float, default: 0.0))",
    ),
    (
        "pilot.behaviour.nybl",
        r#"components("transform", "actor")

pub fn on_tick(me, event) {
    let p = me.transform.position
    let speed = 240.0 * dt()
    if action_held("right") {
        p.x += speed * action_value("right")
    }
    if action_held("left") {
        p.x -= speed * action_value("left")
    }
    me.transform.position = p
    return me
}

pub fn on_action_pressed(me, event) {
    if event.action == "fire" {
        me.actor.shots += 1
    }
    return me
}

pub fn on_action_released(me, event) {
    if event.action == "right" {
        me.actor.releases += 1
    }
    return me
}

pub fn answer_dist(me, params) {
    return params.to - me.transform.position.x
}
"#,
    ),
    (
        "arena.prefab.ron",
        r#"(
            children: [
                (
                    name: "player",
                    components: (transform: (position: (0.0, 0.0)), actor: ()),
                    behaviours: ["pilot"],
                ),
                (
                    name: "goal",
                    components: (target: (x: 120.0)),
                ),
            ],
        )"#,
    ),
    (
        "helper.module.nybl",
        r#"fn deadzone(delta, tol) {
    if delta > tol {
        return 1
    }
    if delta < -tol {
        return -1
    }
    return 0
}

fn broken(n) {
    let items = [n]
    return items[5]
}
"#,
    ),
];

fn run_script(
    world: &mut World,
    code: &str,
    max_ticks: u64,
) -> (u64, Option<serde_json::Value>, Vec<String>) {
    let mut script = PlayScript::compile(world, code).expect("script compiles");
    let mut ticks_run = 0;
    let mut stopped = None;
    for step in 0..max_ticks {
        match script.run_tick(world, step).expect("tick succeeds") {
            PlayTick::Continue => {
                world.step();
                ticks_run += 1;
            }
            PlayTick::Stop(value) => {
                stopped = Some(value);
                break;
            }
        }
    }
    script.release_actions(world);
    (ticks_run, stopped, script.take_output())
}

#[test]
fn steers_entity_to_target_and_stops_with_result() {
    let mut world = load_clean(STEER_GAME);
    let code = r#"
use helper

let player = singleton("player")
let goal = find("target")[0]
let tx = get(goal, "target").x
let dx = ask(player, "dist", {"to": tx})
let dir = deadzone(dx, 2.0)

if dir == 0 {
    print("arrived at step", step)
    stop({"step": step, "tick": tick(), "x": world_position(player).x})
}

set_action("right", dir > 0)
set_action("left", dir < 0)
"#;

    let (ticks_run, stopped, output) = run_script(&mut world, code, 200);
    // Speed is 240 u/s at 60 Hz = 4.0 u/tick -> reaches x=120 in 30 ticks.
    assert_eq!(ticks_run, 30);
    assert_eq!(stopped, Some(json!({ "step": 30, "tick": 30, "x": 120.0 })));
    assert_eq!(output, ["arrived at step 30"]);
    assert_eq!(world.tick(), 30);

    // Held `right` action was released cleanly on stop.
    let held = world.eval(r#"action_held("right")"#).unwrap();
    assert_eq!(held.value, json!(false));

    // Stepping once more delivers `action_released` for `right` and does not move further.
    world.step();
    let player = only(&world, "actor");
    assert_eq!(
        world.field(player, "actor", "releases"),
        Some(&Value::Int(1))
    );
    assert_eq!(
        world.field(player, "transform", "position"),
        Some(&Value::Vec2(120.0, 0.0))
    );
    assert_eq!(world.drain_diagnostics(), []);
}

#[test]
fn step_progression_prints_stop_without_value_and_full_completion() {
    let mut world = load_clean(STEER_GAME);

    // Runs all ticks without calling `stop()`.
    let (ticks_run, stopped, output) = run_script(
        &mut world,
        r#"
if step < 3 {
    print("s", step, "t", tick())
}
set_action("right", true, 0.5)
"#,
        5,
    );
    assert_eq!(ticks_run, 5);
    assert_eq!(stopped, None);
    assert_eq!(output, ["s 0 t 0", "s 1 t 1", "s 2 t 2"]);
    assert_eq!(world.tick(), 5);
    let player = only(&world, "actor");
    // 5 ticks * 4.0 * 0.5 = 10.0
    assert_eq!(
        world.field(player, "transform", "position"),
        Some(&Value::Vec2(10.0, 0.0))
    );
    // Action was released when all ticks completed.
    assert_eq!(
        world.eval(r#"action_held("right")"#).unwrap().value,
        json!(false)
    );
    assert_eq!(
        world.eval(r#"action_value("right")"#).unwrap().value,
        json!(0.0)
    );

    // `stop()` with no argument yields `null` and halts immediately without executing lines after it.
    let (ticks_run, stopped, output) = run_script(
        &mut world,
        r#"
print("before")
if step == 1 {
    stop()
    print("unreachable")
}
"#,
        10,
    );
    assert_eq!(ticks_run, 1);
    assert_eq!(stopped, Some(json!(null)));
    assert_eq!(output, ["before", "before"]);
}

#[test]
fn errors_preserve_lines_release_actions_and_refuse_mutations() {
    let mut world = load_clean(STEER_GAME);

    // 1. Syntax error fails at compile time before stepping, with exact line.
    let err = PlayScript::compile(&world, "let a = 1\nlet b = (a +\n")
        .err()
        .expect("syntax error");
    assert!(err.line.is_some_and(|l| l >= 2), "{err:?}");
    assert_eq!(world.tick(), 0);

    // 2. Runtime error mid-run reports exact line + prints, and release_actions clears
    //    both previously held actions and actions pressed on the failing tick.
    let mut script = PlayScript::compile(
        &world,
        r#"print("tick", step)
set_action("right", true)
if step == 2 {
    set_action("fire", true)
    let x = [1][9]
}
"#,
    )
    .unwrap();
    assert_eq!(script.run_tick(&mut world, 0).unwrap(), PlayTick::Continue);
    world.step();
    assert_eq!(script.run_tick(&mut world, 1).unwrap(), PlayTick::Continue);
    world.step();
    let err = script.run_tick(&mut world, 2).unwrap_err();
    assert_eq!(err.line, Some(5), "{err:?}");
    assert_eq!(err.output, ["tick 0", "tick 1", "tick 2"]);
    script.release_actions(&mut world);
    assert_eq!(
        world.eval(r#"action_held("right")"#).unwrap().value,
        json!(false)
    );
    assert_eq!(
        world.eval(r#"action_held("fire")"#).unwrap().value,
        json!(false)
    );

    // 3. Error inside an imported module reports the module name and its line.
    let mut mod_script = PlayScript::compile(&world, "use helper\nbroken(1)").unwrap();
    let err = mod_script.run_tick(&mut world, 0).unwrap_err();
    assert!(err.message.contains("helper"), "{err:?}");
    assert_eq!(err.line, Some(13), "{err:?}");

    // 4. Unknown action name and invalid analog value are refused cleanly.
    let mut bad_action = PlayScript::compile(&world, r#"set_action("jump", true)"#).unwrap();
    let err = bad_action.run_tick(&mut world, 0).unwrap_err();
    assert_eq!(err.line, Some(1));
    assert!(err.message.contains("unknown action `jump`"), "{err:?}");

    let mut bad_value = PlayScript::compile(&world, r#"set_action("right", true, 1.5)"#).unwrap();
    let err = bad_value.run_tick(&mut world, 0).unwrap_err();
    assert!(err.message.contains("from 0 to 1"), "{err:?}");

    // 5. Mutation host calls are refused (and fatal so try_call cannot hide them).
    for call in [
        r#"set(singleton("player"), "actor", "shots", 9)"#,
        r#"spawn("arena")"#,
        r#"spawn_child(root(), "arena")"#,
        r#"remove(singleton("player"))"#,
        r#"load_scene("arena")"#,
        r#"send("goal")"#,
        r#"send_to(root(), "goal")"#,
        r#"set_visible(singleton("player"), false)"#,
        r#"set_enabled(singleton("player"), false)"#,
        r#"random()"#,
        r#"play_sound("a.wav", 1.0)"#,
    ] {
        let mut s = PlayScript::compile(&world, call).unwrap();
        let err = s.run_tick(&mut world, 0).unwrap_err();
        assert!(
            err.message.contains("refused in `play_script`"),
            "`{call}` -> {err:?}"
        );
    }

    // 6. Step-budget runaway script stops cleanly at the loop header line.
    let mut runaway = PlayScript::compile(&world, "while true {\n    let x = 1\n}").unwrap();
    let err = runaway.run_tick(&mut world, 0).unwrap_err();
    assert_eq!(err.line, Some(1), "{err:?}");
    assert!(
        err.message.contains("too many steps") || err.message.contains("max_script_steps"),
        "expected step limit error: {err:?}"
    );
}

#[test]
fn runs_3000_ticks_of_scripted_play_quickly() {
    // Realistic breakout/paddle-tracking workload: 3,000 ticks of reading world
    // state and steering an entity back and forth across the arena.
    let mut world = load_clean(STEER_GAME);
    let code = r#"
let player = singleton("player")
let x = get(player, "transform").position.x
let target = ((step / 100) % 2) * 200.0 - 100.0
set_action("right", x < target - 2.0)
set_action("left", x > target + 2.0)
if step % 600 == 0 {
    set_action("fire", true)
} else {
    set_action("fire", false)
}
"#;
    let started = Instant::now();
    let (ticks_run, stopped, output) = run_script(&mut world, code, 3000);
    let elapsed = started.elapsed();

    assert_eq!(ticks_run, 3000);
    assert_eq!(stopped, None);
    assert!(output.is_empty());
    assert_eq!(world.tick(), 3000);
    let player = only(&world, "actor");
    assert_eq!(world.field(player, "actor", "shots"), Some(&Value::Int(5)));
    assert_eq!(world.drain_diagnostics(), []);
    // Should finish vastly faster than the 7-minute MCP-per-tick bottleneck.
    assert!(
        elapsed.as_secs_f64() < 15.0,
        "3000 scripted ticks took {elapsed:?}"
    );
}

#[test]
fn buffered_set_action_leaves_no_phantom_events_on_stop_or_error_and_zeroes_residual_analog() {
    // 1. `set_action` followed by `stop()` on the same tick does not queue `action_pressed`
    //    or `action_released` when the world steps afterward.
    let mut world = load_clean(STEER_GAME);
    let mut script = PlayScript::compile(
        &world,
        r#"
set_action("fire", true)
print(action_held("fire"), action_value("fire"))
set_action("right", true)
stop("aborted")
"#,
    )
    .unwrap();
    assert_eq!(
        script.run_tick(&mut world, 0).unwrap(),
        PlayTick::Stop(json!("aborted"))
    );
    assert_eq!(script.output(), ["true 1"]);
    script.release_actions(&mut world);
    world.step();
    world.step();
    let player = only(&world, "actor");
    assert_eq!(world.field(player, "actor", "shots"), Some(&Value::Int(0)));
    assert_eq!(
        world.field(player, "actor", "releases"),
        Some(&Value::Int(0))
    );
    assert_eq!(
        world.field(player, "transform", "position"),
        Some(&Value::Vec2(0.0, 0.0))
    );

    // 2. `set_action` followed by a runtime error on the same tick also leaves zero phantom events.
    let mut world = load_clean(STEER_GAME);
    let mut script = PlayScript::compile(
        &world,
        r#"
set_action("fire", true)
set_action("right", true)
let boom = [1][5]
"#,
    )
    .unwrap();
    assert!(script.run_tick(&mut world, 0).is_err());
    script.release_actions(&mut world);
    world.step();
    world.step();
    let player = only(&world, "actor");
    assert_eq!(world.field(player, "actor", "shots"), Some(&Value::Int(0)));
    assert_eq!(
        world.field(player, "actor", "releases"),
        Some(&Value::Int(0))
    );
    assert_eq!(
        world.eval(r#"action_held("fire")"#).unwrap().value,
        json!(false)
    );

    // 3. Residual analog value on an unheld action (`held = false, value = 0.4`) is zeroed on release.
    let mut world = load_clean(STEER_GAME);
    let (ticks_run, stopped, _) = run_script(&mut world, r#"set_action("right", false, 0.4)"#, 2);
    assert_eq!(ticks_run, 2);
    assert_eq!(stopped, None);
    assert_eq!(
        world.eval(r#"action_held("right")"#).unwrap().value,
        json!(false)
    );
    assert_eq!(
        world.eval(r#"action_value("right")"#).unwrap().value,
        json!(0.0)
    );
}
