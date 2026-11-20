//! Players and their input (NET-10; D-35, D-38).

mod common;

use common::{load_clean, only, source, world_in};
use mycelium_core::{DiagnosticKind, PlayerId, Role, Value, World, run_tests};

/// A hall whose door writes down what it hears of players and their
/// input, and what it reads of them every step.
const GAME: &[(&str, &str)] = &[
    (
        "game.ron",
        r#"(start_scene: "hall", actions: (jump: ["Space"], steer: ["GamepadLeftStickX"]))"#,
    ),
    (
        "log.component.ron",
        r#"(fields: (
            heard: (type: List(Str)),
            any_jump: (type: Bool),
            one_jumps: (type: Bool),
            two_jumps: (type: Bool),
            any_steer: (type: Float),
            two_steers: (type: Float),
            players: (type: List(Int)),
        ))"#,
    ),
    (
        "door.behaviour.nybl",
        r#"components("log")

pub fn on_player_joined(me, event) {
    let player = event.player
    return note(me, "joined {player}")
}

pub fn on_player_left(me, event) {
    let player = event.player
    return note(me, "left {player}")
}

pub fn on_action_pressed(me, event) {
    let action = event.action
    let player = event.player
    return note(me, "pressed {action} {player}")
}

pub fn on_action_released(me, event) {
    let action = event.action
    let player = event.player
    return note(me, "released {action} {player}")
}

pub fn on_tick(me, event) {
    me.log.any_jump = action_held("jump")
    me.log.one_jumps = action_held("jump", 1)
    me.log.two_jumps = action_held("jump", 2)
    me.log.any_steer = action_value("steer", 0)
    me.log.two_steers = action_value("steer", 2)
    me.log.players = players()
    return me
}

fn note(me, text) {
    let heard = me.log.heard
    heard.push(text)
    me.log.heard = heard
    return me
}
"#,
    ),
    ("hall.prefab.ron", r#"(behaviours: ["door"])"#),
];

fn heard(world: &World) -> Vec<String> {
    let door = only(world, "log");
    let heard = world.field(door, "log", "heard").unwrap();
    let texts = heard.as_list().unwrap().iter();
    texts
        .map(|text| text.as_str().unwrap().to_string())
        .collect()
}

fn read(world: &World, field: &str) -> Value {
    world
        .field(only(world, "log"), "log", field)
        .unwrap()
        .clone()
}

/// D-38: a standalone game has the local player, player 1, and the
/// behaviours of its start scene hear it join.
#[test]
fn the_local_player_joins_a_standalone_game() {
    let mut world = load_clean(GAME);
    assert_eq!(world.local_player(), Some(PlayerId(1)));
    world.step();
    assert_eq!(heard(&world), ["joined 1"]);
    assert_eq!(read(&world, "players"), Value::List(vec![Value::Int(1)]));

    // Its input is the local player's, and says so.
    world.set_action("jump", true, 1.0);
    world.step();
    assert_eq!(heard(&world), ["joined 1", "pressed jump 1"]);
    assert_eq!(read(&world, "one_jumps"), Value::Bool(true));
    assert_eq!(read(&world, "two_jumps"), Value::Bool(false));
    assert_eq!(world.drain_diagnostics(), []);
}

/// D-38: a server has a player for each one that joins, numbered from 1
/// with the lowest number that is free, and each has its own input.
#[test]
fn a_server_has_the_players_that_join_it() {
    let mut world = world_in(Role::Server, &source(GAME));
    assert_eq!(world.local_player(), None);
    world.step();
    assert_eq!(heard(&world), [""; 0]);

    let one = world.join_player().unwrap();
    let two = world.join_player().unwrap();
    assert_eq!((one, two), (PlayerId(1), PlayerId(2)));
    world.set_player_action(two, "jump", true, 1.0).unwrap();
    world.set_player_action(one, "steer", false, 0.25).unwrap();
    world.set_player_action(two, "steer", false, 0.75).unwrap();
    world.step();
    assert_eq!(heard(&world), ["joined 1", "joined 2", "pressed jump 2"]);
    assert_eq!(read(&world, "any_jump"), Value::Bool(true));
    assert_eq!(read(&world, "one_jumps"), Value::Bool(false));
    assert_eq!(read(&world, "two_jumps"), Value::Bool(true));
    // With no player named, the largest value any player gives it.
    assert_eq!(read(&world, "any_steer"), Value::Float(0.75));
    assert_eq!(read(&world, "two_steers"), Value::Float(0.75));
    world.set_player_action(two, "steer", false, 0.125).unwrap();
    world.step();
    assert_eq!(read(&world, "any_steer"), Value::Float(0.25));
    assert_eq!(read(&world, "two_steers"), Value::Float(0.125));

    // A player that leaves lets go of what it held, and is then gone.
    assert!(world.leave_player(two));
    assert!(!world.leave_player(two));
    world.step();
    assert_eq!(
        heard(&world)[3..],
        ["released jump 2".to_string(), "left 2".to_string()]
    );
    assert_eq!(read(&world, "any_jump"), Value::Bool(false));
    assert_eq!(read(&world, "two_steers"), Value::Float(0.0));
    assert_eq!(read(&world, "players"), Value::List(vec![Value::Int(1)]));

    // The lowest free number is taken first.
    assert!(world.leave_player(one));
    assert_eq!(world.join_player().unwrap(), PlayerId(1));
    assert_eq!(world.join_player().unwrap(), PlayerId(2));
    assert_eq!(world.join_player().unwrap(), PlayerId(3));
    assert!(world.leave_player(PlayerId(2)));
    assert_eq!(world.join_player().unwrap(), PlayerId(2));
    assert_eq!(world.players().collect::<Vec<_>>().len(), 3);
    assert_eq!(world.drain_diagnostics(), []);
}

/// NET-4: input a server cannot use is refused and changes nothing: a
/// player that is not there, an action that is not declared, and a value
/// outside 0 to 1, which is all an input device gives.
#[test]
fn input_that_cannot_be_used_is_refused() {
    let mut world = world_in(Role::Server, &source(GAME));
    let one = world.join_player().unwrap();
    world.step();
    let before = world.snapshot();
    assert!(
        world
            .set_player_action(PlayerId(2), "jump", true, 1.0)
            .is_err()
    );
    assert!(world.set_player_action(one, "fly", true, 1.0).is_err());
    for value in [50.0, 1.000_001, -0.5, 1e300, f64::INFINITY, f64::NAN] {
        for held in [false, true] {
            let refused = world.set_player_action(one, "steer", held, value);
            assert!(refused.is_err(), "{value}");
        }
    }
    assert_eq!(world.snapshot(), before);
    assert_eq!(world.drain_diagnostics(), []);

    // A server has no local player to set an action for.
    world.set_action("jump", true, 1.0);
    let reports = world.drain_diagnostics();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].kind, DiagnosticKind::Input);
    assert_eq!(world.snapshot(), before);
}

/// D-35 across a connection: a press and a release that reach the server
/// between two of its steps are a press held for one step.
#[test]
fn a_tap_that_arrives_between_two_steps_is_held_for_one() {
    let mut world = world_in(Role::Server, &source(GAME));
    let one = world.join_player().unwrap();
    let two = world.join_player().unwrap();
    world.step();
    world.set_player_action(two, "jump", true, 1.0).unwrap();
    world.set_player_action(two, "jump", false, 0.0).unwrap();
    world.step();
    assert_eq!(read(&world, "two_jumps"), Value::Bool(true));
    assert_eq!(read(&world, "one_jumps"), Value::Bool(false));
    world.step();
    assert_eq!(read(&world, "two_jumps"), Value::Bool(false));
    assert_eq!(
        heard(&world)[2..],
        ["pressed jump 2".to_string(), "released jump 2".to_string()]
    );
    let _ = one;
}

/// WORLD-14 with players: a standalone world's snapshot carries the
/// players and the state of their actions, a tap that is waiting for its
/// step included, so a restored world steps exactly as the original does.
#[test]
fn a_restored_world_has_the_players_and_their_input() {
    let content = source(GAME);
    let mut original = world_in(Role::Standalone, &content);
    let one = original.local_player().unwrap();
    let two = original.join_player().unwrap();
    let three = original.join_player().unwrap();
    original.step();
    original.set_player_action(one, "jump", true, 1.0).unwrap();
    original.set_player_action(two, "steer", true, 1.0).unwrap();
    original.step();
    assert!(original.leave_player(two));
    // Waiting for the next step: a press, a tap and a player that left.
    original
        .set_player_action(three, "steer", true, 0.5)
        .unwrap();
    original
        .set_player_action(three, "jump", true, 1.0)
        .unwrap();
    original
        .set_player_action(three, "jump", false, 0.0)
        .unwrap();
    let saved = original.snapshot();

    let mut restored = world_in(Role::Standalone, &content);
    restored.restore(&saved).unwrap();
    for step in 0..6 {
        for world in [&mut original, &mut restored] {
            match step {
                1 => world.set_player_action(one, "jump", false, 0.0).unwrap(),
                // The number the player that left had is free in both.
                2 => assert_eq!(world.join_player().unwrap(), two),
                3 => world.set_player_action(two, "steer", false, 1.0).unwrap(),
                _ => {}
            }
            world.step();
        }
        assert_eq!(restored.snapshot(), original.snapshot(), "step {step}");
    }
    assert_eq!(
        heard(&restored)[3..],
        [
            "pressed jump 1",
            "pressed steer 2",
            "released steer 2",
            "left 2",
            "pressed steer 3",
            "pressed jump 3",
            "released jump 3",
            "released jump 1",
            "joined 2",
        ]
        .map(str::to_string)
    );
}

/// D-38: on a server the players are its connections. A snapshot taken
/// with other players than are joined now is refused, with both named and
/// the world as it was. One that is restored leaves every player joined
/// and holding what it holds now, and the restored world hears of what
/// that changes: a client sends its input only when it changes.
#[test]
fn a_server_keeps_its_players_and_their_input_through_a_restore() {
    let mut world = world_in(Role::Server, &source(GAME));
    world.step();
    let empty = world.snapshot();
    let one = world.join_player().unwrap();
    let two = world.join_player().unwrap();
    world.set_player_action(one, "jump", true, 1.0).unwrap();
    world.step();
    let saved = world.snapshot();
    assert_eq!(heard(&world), ["joined 1", "joined 2", "pressed jump 1"]);

    // Since then the first player let go and the second steers.
    world.set_player_action(one, "jump", false, 0.0).unwrap();
    world.set_player_action(two, "steer", true, 0.5).unwrap();
    world.step();

    let refuse = |world: &mut World, snapshot: &str, taken_with: &str, now: &str| {
        let before = world.snapshot();
        let why = world.restore(snapshot).unwrap_err();
        assert!(why.contains(taken_with) && why.contains(now), "{why}");
        assert_eq!(world.snapshot(), before, "{why}");
    };
    refuse(
        &mut world,
        &empty,
        "with no player joined",
        "players 1, 2 are",
    );
    let three = world.join_player().unwrap();
    refuse(
        &mut world,
        &saved,
        "with players 1, 2 joined",
        "players 1, 2, 3 are",
    );
    assert!(world.leave_player(three));
    assert!(world.leave_player(two));
    refuse(
        &mut world,
        &saved,
        "with players 1, 2 joined",
        "player 1 is",
    );
    assert_eq!(world.join_player().unwrap(), two);
    world.set_player_action(two, "steer", true, 0.5).unwrap();
    world.step();

    world.restore(&saved).unwrap();
    assert_eq!(world.players().collect::<Vec<_>>(), [one, two]);
    world.step();
    // The world is the one saved, and has heard what its players do now.
    assert_eq!(
        heard(&world),
        [
            "joined 1",
            "joined 2",
            "pressed jump 1",
            "released jump 1",
            "pressed steer 2"
        ]
    );
    assert_eq!(read(&world, "one_jumps"), Value::Bool(false));
    assert_eq!(read(&world, "two_steers"), Value::Float(0.5));
    // A number a connected player holds is not given out again.
    assert_eq!(world.join_player().unwrap(), three);
    assert_eq!(world.drain_diagnostics(), []);
}

/// WORLD-15: a game test plays several players headless. Its world starts
/// with the local player, and `set_action` without a player is that one.
#[test]
fn a_game_test_plays_several_players() {
    let test = r#"fn log() {
    return get(find("log")[0], "log")
}

pub fn test_two_players() {
    load_scene("hall")
    let second = join_player()
    assert_eq(second, 2)
    assert_eq(players(), [1, 2])
    set_action("jump", true, 1, second)
    step()
    assert_eq(log().two_jumps, true)
    assert_eq(log().one_jumps, false)
    set_action("jump", true)
    step()
    assert_eq(log().one_jumps, true)
    leave_player(second)
    step()
    assert_eq(players(), [1])
    assert_eq(log().heard, [
        "joined 1",
        "joined 2",
        "pressed jump 2",
        "pressed jump 1",
        "released jump 2",
        "left 2",
    ])
    assert(try_call(fn() { return leave_player(second) }).is_err())
    assert(try_call(fn() { return set_action("jump", true, 1, second) }).is_err())
    assert(try_call(fn() { return set_action("jump", true, 50) }).is_err())
}
"#;
    let files: Vec<(&str, &str)> = GAME
        .iter()
        .copied()
        .chain([("door.test.nybl", test)])
        .collect();
    let report = run_tests(&source(&files), None);
    assert_eq!(report.problems, []);
    assert_eq!(report.tests.len(), 1);
    assert_eq!(report.tests[0].failure, None);
    assert_eq!(report.tests[0].diagnostics, []);
}
