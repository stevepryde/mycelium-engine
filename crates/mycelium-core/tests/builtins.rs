//! Built-in movement, collision and timers, run through the fixture game
//! under `tests/fixtures/builtins`: `pong/` is the worked example from
//! `src/builtins/README.md`, and `cases/` holds one scene per behaviour.
//! Every scene runs at the default 60 steps per second.

mod common;

use mycelium_core::{DiskSource, EntityId, EntityInfo, Target, Value, World};

const DT: f64 = 1.0 / 60.0;
const CLOSE: f64 = 1e-9;

fn fixture(seed: u64) -> World {
    let source = DiskSource::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/builtins"
    ));
    let mut world = World::new(seed);
    let clean = world.load_project(&source);
    assert_eq!(
        world.drain_diagnostics(),
        [],
        "the fixture should load cleanly"
    );
    assert!(clean);
    world
}

/// The fixture with `scene` loaded in place of the start scene, and the
/// scene's children in order.
fn scene(name: &str) -> (World, Vec<EntityId>) {
    let mut world = fixture(1);
    world.load_scene(name).unwrap();
    let children = world.children(world.scene().unwrap()).to_vec();
    (world, children)
}

fn step(world: &mut World) {
    world.step();
    assert_eq!(world.drain_diagnostics(), [], "no script should fail");
}

fn vec2(world: &World, id: EntityId, component: &str, field: &str) -> (f64, f64) {
    world
        .field(id, component, field)
        .and_then(Value::as_vec2)
        .unwrap_or_else(|| panic!("{component}.{field} of entity {id} is not a Vec2"))
}

/// Every entity in these scenes sits directly under an untransformed scene,
/// so its own position is its place in the world.
fn position(world: &World, id: EntityId) -> (f64, f64) {
    vec2(world, id, "transform", "position")
}

fn velocity(world: &World, id: EntityId) -> (f64, f64) {
    vec2(world, id, "motion", "velocity")
}

fn hits(world: &World, id: EntityId) -> (i64, Option<EntityId>, (f64, f64)) {
    let count = world
        .field(id, "hits", "count")
        .and_then(Value::as_i64)
        .unwrap();
    let other = world.field(id, "hits", "other").and_then(Value::as_entity);
    (count, other, vec2(world, id, "hits", "normal"))
}

fn assert_close(actual: (f64, f64), expected: (f64, f64), tolerance: f64, what: &str) {
    assert!(
        (actual.0 - expected.0).abs() <= tolerance && (actual.1 - expected.1).abs() <= tolerance,
        "{what}: {actual:?}, expected {expected:?}"
    );
}

/// A ball far faster than the wall is thick (25 units a step against 8) is
/// stopped by it every step it would pass through, and leaves moving away
/// at its full speed. Both shapes.
#[test]
fn a_fast_ball_does_not_pass_through_a_thin_wall() {
    let (mut world, children) = scene("fast_wall");
    let [wall, circle, square] = children[..] else {
        panic!("three entities");
    };
    // The wall's left face, and each ball's half width.
    let face = 112.0 - 4.0;
    for _ in 0..60 {
        step(&mut world);
        for ball in [circle, square] {
            let (x, _) = position(&world, ball);
            assert!(
                x + 4.0 <= face,
                "ball {ball} reached x = {x}, inside the wall"
            );
        }
    }
    for ball in [circle, square] {
        // 60 steps is one second: about 104 units out and 1396 back.
        let (x, _) = position(&world, ball);
        assert!(x < -1000.0, "ball {ball} at x = {x} has not travelled back");
        assert_eq!(velocity(&world, ball), (-1500.0, 0.0));
    }
    assert_eq!(position(&world, wall), (112.0, 0.0), "a wall does not move");
}

/// Each side of a contact hears about it once, naming the other, with
/// normals pointing away from each other: back towards where the ball came
/// from for the ball.
#[test]
fn both_entities_receive_the_collision_with_opposite_normals() {
    let (mut world, children) = scene("fast_wall");
    let [wall, circle, square] = children[..] else {
        panic!("three entities");
    };
    for _ in 0..60 {
        step(&mut world);
    }
    for ball in [circle, square] {
        let (count, other, normal) = hits(&world, ball);
        assert_eq!((count, other), (1, Some(wall)), "ball {ball}");
        assert_close(normal, (-1.0, 0.0), CLOSE, "the ball's normal");
    }
    let (count, other, normal) = hits(&world, wall);
    // Both balls hit the wall; the box ball has the higher id, so it is
    // the last the wall heard.
    assert_eq!((count, other), (2, Some(square)));
    assert_close(normal, (1.0, 0.0), CLOSE, "the wall's normal");
}

/// Ten seconds of a ball crossing a closed 200 by 200 arena at 750 units/s:
/// it never leaves the arena, every step it moves at full speed, and it
/// meets the side walls and the top and bottom walls as often as the
/// distances say. One arena holds a circle and the other a box, both 8
/// units across.
#[test]
fn a_ball_bounces_between_walls_without_gaining_or_losing_speed() {
    let (mut world, children) = scene("rally");
    let [.., circle, square] = children[..] else {
        panic!("two arenas and two balls");
    };
    let balls = [(circle, 0.0), (square, 300.0)];
    let mut flips = [(0, 0); 2];
    let mut last = balls.map(|(ball, _)| (velocity(&world, ball), position(&world, ball)));
    for _ in 0..600 {
        step(&mut world);
        for (i, (ball, centre)) in balls.into_iter().enumerate() {
            let (x, y) = position(&world, ball);
            assert!(
                (x - centre).abs() <= 96.0 && y.abs() <= 96.0,
                "ball {ball} left the arena at ({x}, {y})"
            );
            let now = velocity(&world, ball);
            let speed = now.0.hypot(now.1);
            assert!((speed - 750.0).abs() < CLOSE, "speed became {speed}");
            let (before, previous) = last[i];
            if now.0.signum() != before.0.signum() {
                flips[i].0 += 1;
            }
            if now.1.signum() != before.1.signum() {
                flips[i].1 += 1;
            }
            if now == before {
                // No bounce this step: a full step's travel.
                let moved = (x - previous.0).hypot(y - previous.1);
                assert!((moved - 750.0 * DT).abs() < 1e-6, "moved {moved}");
            }
            last[i] = (now, (x, y));
        }
    }
    // The centre can travel 192 units between walls on each axis and starts
    // in the middle: 6000 units across in 10 s meets a side wall at 96 and
    // every 192 after, 31 times; 4500 units up and down, 23.
    assert_eq!(flips, [(31, 23); 2], "bounces of the circle and the box");
}

/// A paddle the script sets moving towards a wall is stopped by it, stays
/// there, and still moves away when sent the other way.
#[test]
fn a_paddle_driven_into_a_wall_stops_at_it() {
    let (mut world, children) = scene("paddle_wall");
    let [wall, paddle] = children[..] else {
        panic!("a wall and a paddle");
    };
    let towards = [("direction", Value::Float(1.0))];
    world
        .send("move", Target::Entity(paddle), &towards)
        .unwrap();
    // The paddle is 80 tall: its near edge starts at y = 40, 106 from the
    // wall.
    for _ in 0..120 {
        step(&mut world);
        let (x, y) = position(&world, paddle);
        assert_eq!(x, 0.0, "the paddle moved sideways");
        assert!(y + 40.0 <= 146.0, "the paddle edge reached {}", y + 40.0);
    }
    let (_, y) = position(&world, paddle);
    assert!(
        y + 40.0 > 145.9,
        "the paddle stopped short, at {}",
        y + 40.0
    );
    assert_eq!(position(&world, wall), (0.0, 150.0), "a wall does not move");

    let away = [("direction", Value::Float(-1.0))];
    world.send("move", Target::Entity(paddle), &away).unwrap();
    for _ in 0..10 {
        step(&mut world);
    }
    let (_, lower) = position(&world, paddle);
    // Ten steps at 400 units/s.
    assert!(
        (y - lower - 400.0 * 10.0 * DT).abs() < 1e-6,
        "moved {}",
        y - lower
    );
}

/// A trigger reports the ball to both of them and lets it through at full
/// speed, though the ball crosses it in a single step.
#[test]
fn a_trigger_reports_contact_and_does_not_deflect() {
    let (mut world, children) = scene("goal_zone");
    let [zone, ball] = children[..] else {
        panic!("a zone and a ball");
    };
    for _ in 0..30 {
        step(&mut world);
    }
    assert_eq!(velocity(&world, ball), (1500.0, 0.0));
    assert_close(position(&world, ball), (750.0, 0.0), 1e-6, "the ball");
    let (count, other, ball_normal) = hits(&world, ball);
    assert_eq!((count, other), (1, Some(zone)));
    let (count, other, zone_normal) = hits(&world, zone);
    assert_eq!((count, other), (1, Some(ball)));
    assert_close(
        ball_normal,
        (-zone_normal.0, -zone_normal.1),
        CLOSE,
        "opposite normals",
    );
}

/// A circle passing 7 below the centre of a still circle with radii
/// summing to 14 touches it where the normal is 30 degrees below the
/// horizontal, and so does a circle of radius 4 passing 2 below a box's
/// corner. Bouncing reflects (600, 0) off that normal into
/// (-300, -300 * sqrt 3).
#[test]
fn a_ball_glancing_off_a_curve_reflects_about_the_contact_normal() {
    let (mut world, children) = scene("glance");
    let [_, off_circle, _, off_corner] = children[..] else {
        panic!("two obstacles and two balls");
    };
    for _ in 0..20 {
        step(&mut world);
    }
    let expected = (-300.0, -300.0 * 3f64.sqrt());
    for ball in [off_circle, off_corner] {
        assert_close(
            velocity(&world, ball),
            expected,
            1e-6,
            "the reflected velocity",
        );
    }
}

fn fired(world: &World, id: EntityId) -> Vec<i64> {
    world
        .field(id, "fired", "steps")
        .and_then(Value::as_list)
        .unwrap()
        .iter()
        .map(|step| step.as_i64().unwrap())
        .collect()
}

/// At 60 steps a second a 0.5 s one-shot timer fires at step 30 and never
/// again; a 0.25 s repeating timer fires every 15 steps.
#[test]
fn timers_fire_at_their_interval() {
    let (mut world, children) = scene("timers");
    let [once, repeating] = children[..] else {
        panic!("two timers");
    };
    for _ in 0..120 {
        step(&mut world);
    }
    assert_eq!(fired(&world, once), [30]);
    assert_eq!(fired(&world, repeating), [15, 30, 45, 60, 75, 90, 105, 120]);
}

/// The worked example, with nobody at the paddles: the served ball bounces
/// off the walls and the paddles and never leaves the court, and each time
/// it reaches a goal the goal counts it and the ball is served again from
/// the centre.
#[test]
fn pong_plays_without_a_tick_handler() {
    let mut world = fixture(7);
    let ball = world.entities_with(&["ball"]).next().unwrap();
    let goals: Vec<EntityId> = world.entities_with(&["goal"]).collect();
    let points = |world: &World| -> i64 {
        goals
            .iter()
            .map(|goal| {
                world
                    .field(*goal, "goal", "points")
                    .and_then(Value::as_i64)
                    .unwrap()
            })
            .sum()
    };
    let mut paddle_bounces = 0;
    let mut scored = 0;
    let mut last = velocity(&world, ball);
    for _ in 0..60 * 60 {
        step(&mut world);
        let (x, y) = position(&world, ball);
        assert!(
            x.abs() < 420.0 && y.abs() <= 300.0 - 6.0,
            "the ball escaped to ({x}, {y})"
        );
        let now = velocity(&world, ball);
        // The paddles' faces are at x = ±354.
        if now.0.signum() != last.0.signum() && (330.0..354.0).contains(&x.abs()) {
            paddle_bounces += 1;
        }
        last = now;
        if points(&world) > scored {
            scored = points(&world);
            assert_eq!((x, y), (0.0, 0.0), "a goal serves the ball from the centre");
        }
    }
    assert!(paddle_bounces >= 1, "the ball never bounced off a paddle");
    assert!(scored >= 2, "a minute of play scored {scored}");
}

fn snapshot(world: &World) -> Vec<EntityInfo> {
    world
        .entities()
        .map(|id| world.entity_info(id).unwrap())
        .collect()
}

/// Two runs of the same seed and inputs end with every component equal.
#[test]
fn the_same_seed_gives_the_same_world() {
    let run = || {
        let mut world = fixture(42);
        let paddles: Vec<EntityId> = world.entities_with(&["paddle"]).collect();
        for tick in 0..1200 {
            if tick % 90 == 0 {
                let direction = if tick % 180 == 0 { 1.0 } else { -1.0 };
                let payload = [("direction", Value::Float(direction))];
                world
                    .send("move", Target::Entity(paddles[0]), &payload)
                    .unwrap();
            }
            step(&mut world);
        }
        snapshot(&world)
    };
    assert_eq!(run(), run());
}

/// A collider with no size touches nothing, whatever moves at it or it
/// moves at, and nothing in a step fails on it. Each mover travels its
/// whole step of 120 units a second, straight through the target in its
/// way. In the first case two circles scaled to nothing meet centre to
/// centre, where a contact would have no direction.
#[test]
fn a_collider_with_no_size_touches_nothing() {
    let cases = [
        ("radius: 4.0", 0, "radius: 4.0", 0, 1.0),
        ("radius: 4.0", 0, "size: (16.0, 16.0)", 1, 9.5),
        ("radius: 4.0", 1, "size: (16.0, 16.0)", 0, 5.0),
        ("size: (16.0, 16.0)", 0, "radius: 4.0", 1, 5.0),
    ];
    for (mover_shape, mover_scale, target_shape, target_scale, target_x) in cases {
        let body = |x: f64, scale: i32, shape: &str, speed: f64| {
            format!(
                "(components: (transform: (position: ({x:?}, 0.0), scale: ({scale}, {scale})), collider: ({shape}), motion: (velocity: ({speed:?}, 0.0))))"
            )
        };
        let mover = body(0.0, mover_scale, mover_shape, 120.0);
        let target = body(target_x, target_scale, target_shape, 0.0);
        let mut world = common::load_clean(&[
            ("mover.prefab.ron", mover.as_str()),
            ("target.prefab.ron", target.as_str()),
        ]);
        let mover = world.spawn("mover", None).unwrap();
        let target = world.spawn("target", None).unwrap();
        step(&mut world);

        let case = format!("{mover_shape} x{mover_scale} at {target_shape} x{target_scale}");
        let (x, y) = position(&world, mover);
        assert!((x - 2.0).abs() < CLOSE && y == 0.0, "{case}: at ({x}, {y})");
        for id in [mover, target] {
            let touching = world.field(id, "collider", "touching");
            assert_eq!(touching, Some(&Value::List(Vec::new())), "{case}");
        }
    }
}
