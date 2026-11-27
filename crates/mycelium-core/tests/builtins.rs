//! Built-in movement, collision and timers, run through the fixture game
//! under `tests/fixtures/builtins`: `pong/` is the worked example from
//! `src/builtins/README.md`, and `cases/` holds one scene per behaviour.
//! Every scene runs at the default 60 steps per second.

mod common;

use mycelium_core::{Contact2d, DiskSource, EntityId, EntityInfo, Target, Value, World, run_tests};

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

#[test]
fn drawing_visibility_material_override_and_particles3d_schemas_snapshot_reload_and_step() {
    use mycelium_core::Role;

    let prefab = r#"(
        name: "vfx_root",
        children: [
            (name: "shape2d", components: (
                rect: (),
                circle: (),
                sprite: (),
                tile_strip: (),
                text: (),
            )),
            (name: "prop3d", components: (
                transform3d: (),
                mesh3d: (),
                material_override: (),
                light3d: (),
                directional_light3d: (),
            )),
            (name: "fx", components: (
                transform3d: (),
                particles3d: (),
            )),
        ],
    )"#;
    let files = common::source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        ("room.prefab.ron", prefab),
    ]);
    let mut world = World::new(7);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    let shape2d = world.singleton("shape2d").expect("shape2d");
    let prop3d = world.singleton("prop3d").expect("prop3d");
    let fx = world.singleton("fx").expect("fx");

    // 1. Default `visible: true` on every drawable component.
    for comp in ["rect", "circle", "sprite", "tile_strip", "text"] {
        assert_eq!(world.field(shape2d, comp, "visible"), Some(&Value::Bool(true)));
    }
    assert_eq!(world.field(shape2d, "tile_strip", "left"), Some(&Value::Str(String::new())));
    assert_eq!(world.field(shape2d, "tile_strip", "center"), Some(&Value::Str(String::new())));
    assert_eq!(world.field(shape2d, "tile_strip", "right"), Some(&Value::Str(String::new())));
    assert_eq!(world.field(shape2d, "tile_strip", "size"), Some(&Value::Vec2(0.0, 0.0)));
    assert_eq!(world.field(shape2d, "tile_strip", "tile_size"), Some(&Value::Vec2(0.0, 0.0)));
    assert!(
        world.definitions().components["tile_strip"].replicated,
        "tile_strip must be replicated"
    );
    for comp in ["mesh3d", "light3d", "directional_light3d"] {
        assert_eq!(world.field(prop3d, comp, "visible"), Some(&Value::Bool(true)));
    }
    assert_eq!(world.field(fx, "particles3d", "visible"), Some(&Value::Bool(true)));

    // 2. Exact default schema values for `material_override`.
    assert_eq!(
        world.field(prop3d, "material_override", "tint"),
        Some(&Value::Str("#ffffff".into()))
    );
    assert_eq!(
        world.field(prop3d, "material_override", "alpha"),
        Some(&Value::Float(1.0))
    );
    assert_eq!(
        world.field(prop3d, "material_override", "emissive"),
        Some(&Value::Str("#000000".into()))
    );
    assert_eq!(
        world.field(prop3d, "material_override", "emissive_strength"),
        Some(&Value::Float(0.0))
    );
    assert_eq!(
        world.field(prop3d, "material_override", "enabled"),
        Some(&Value::Bool(true))
    );

    // 3. Exact default schema values for `particles3d`.
    assert_eq!(world.field(fx, "particles3d", "rate"), Some(&Value::Float(12.0)));
    assert_eq!(world.field(fx, "particles3d", "burst"), Some(&Value::Int(0)));
    assert_eq!(world.field(fx, "particles3d", "lifetime"), Some(&Value::Float(1.0)));
    assert_eq!(world.field(fx, "particles3d", "speed"), Some(&Value::Float(2.0)));
    assert_eq!(world.field(fx, "particles3d", "spread"), Some(&Value::Float(30.0)));
    assert_eq!(
        world.field(fx, "particles3d", "gravity"),
        Some(&Value::Vec3(0.0, -4.0, 0.0))
    );
    assert_eq!(world.field(fx, "particles3d", "size_start"), Some(&Value::Float(0.15)));
    assert_eq!(world.field(fx, "particles3d", "size_end"), Some(&Value::Float(0.02)));
    assert_eq!(
        world.field(fx, "particles3d", "color_start"),
        Some(&Value::Str("#ffaa44".into()))
    );
    assert_eq!(
        world.field(fx, "particles3d", "color_end"),
        Some(&Value::Str("#ff3300".into()))
    );
    assert_eq!(world.field(fx, "particles3d", "emissive"), Some(&Value::Float(1.5)));
    assert_eq!(world.field(fx, "particles3d", "active"), Some(&Value::Bool(true)));
    assert_eq!(world.field(fx, "particles3d", "visible"), Some(&Value::Bool(true)));

    // 4. Mutating fields and running headless `World::step()` is a clean no-op.
    world.set_field(shape2d, "rect", "visible", Value::Bool(false)).unwrap();
    world.set_field(shape2d, "text", "visible", Value::Bool(false)).unwrap();
    world.set_field(shape2d, "sprite", "visible", Value::Bool(false)).unwrap();
    world.set_field(prop3d, "mesh3d", "visible", Value::Bool(false)).unwrap();
    world.set_field(prop3d, "light3d", "visible", Value::Bool(false)).unwrap();
    world
        .set_field(prop3d, "material_override", "tint", Value::Str("#ff2244".into()))
        .unwrap();
    world
        .set_field(prop3d, "material_override", "alpha", Value::Float(0.4))
        .unwrap();
    world
        .set_field(prop3d, "material_override", "emissive", Value::Str("#00ff88".into()))
        .unwrap();
    world
        .set_field(prop3d, "material_override", "emissive_strength", Value::Float(3.5))
        .unwrap();
    world.set_field(fx, "particles3d", "burst", Value::Int(24)).unwrap();
    world.set_field(fx, "particles3d", "rate", Value::Float(40.0)).unwrap();

    for _ in 0..10 {
        step(&mut world);
    }
    assert_eq!(world.field(prop3d, "mesh3d", "visible"), Some(&Value::Bool(false)));
    assert_eq!(world.field(prop3d, "material_override", "alpha"), Some(&Value::Float(0.4)));
    assert_eq!(world.field(fx, "particles3d", "burst"), Some(&Value::Int(24)));

    // 5. Snapshot and restore round-trip every new field.
    let snap = world.snapshot();
    let mut restored = World::new(9);
    assert!(restored.load_project(&files));
    restored.restore(&snap).unwrap();
    assert_eq!(restored.field(shape2d, "rect", "visible"), Some(&Value::Bool(false)));
    assert_eq!(restored.field(prop3d, "mesh3d", "visible"), Some(&Value::Bool(false)));
    assert_eq!(
        restored.field(prop3d, "material_override", "tint"),
        Some(&Value::Str("#ff2244".into()))
    );
    assert_eq!(
        restored.field(prop3d, "material_override", "emissive_strength"),
        Some(&Value::Float(3.5))
    );
    assert_eq!(restored.field(fx, "particles3d", "burst"), Some(&Value::Int(24)));
    assert_eq!(restored.field(fx, "particles3d", "rate"), Some(&Value::Float(40.0)));

    // 6. Hot reload updates untouched authored fields and preserves runtime mutations.
    let edited = files.with(
        "room.prefab.ron",
        r##"(
            name: "vfx_root",
            children: [
                (name: "shape2d", components: (
                    rect: (),
                    circle: (visible: false),
                    sprite: (),
                    text: (),
                )),
                (name: "prop3d", components: (
                    transform3d: (),
                    mesh3d: (),
                    material_override: (tint: "#00ff00", enabled: false),
                    light3d: (),
                    directional_light3d: (visible: false),
                )),
                (name: "fx", components: (
                    transform3d: (),
                    particles3d: (rate: 99.0, speed: 5.5),
                )),
            ],
        )"##,
    );
    let report = world.reload(&edited, &["room.prefab.ron".to_string()]);
    assert_eq!(report.failed, []);
    // Untouched fields adopt hot-reloaded values.
    assert_eq!(world.field(shape2d, "circle", "visible"), Some(&Value::Bool(false)));
    assert_eq!(
        world.field(prop3d, "directional_light3d", "visible"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        world.field(prop3d, "material_override", "enabled"),
        Some(&Value::Bool(false))
    );
    assert_eq!(world.field(fx, "particles3d", "speed"), Some(&Value::Float(5.5)));
    // Runtime-mutated fields stay preserved.
    assert_eq!(
        world.field(prop3d, "material_override", "tint"),
        Some(&Value::Str("#ff2244".into()))
    );
    assert_eq!(world.field(fx, "particles3d", "rate"), Some(&Value::Float(40.0)));

    // 7. Built-in replication includes `material_override`, `particles3d`, and `visible`.
    let mut server = common::world_in(Role::Server, &edited);
    let mut client = common::world_in(Role::Client, &edited);
    client
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();
    assert_eq!(common::replicated(&client), common::replicated(&server));
}

/// Issue #49: Headless platformer acceptance test.
/// A courier lands on a floor, walks horizontally along it, walks off the ledge
/// (losing support on the very step its feet clear the floor), slides against a
/// vertical wall while falling, rests in a floor+wall corner alongside a trigger
/// and a diagonal corner tile, and queries `contacts(id)` from a Nybl behaviour,
/// an ask handler, `eval`, and a game test.
#[test]
fn platformer_contact_normals_distinguish_floor_ledge_wall_corner_and_triggers() {
    let files = common::source(&[
        (
            "courier.component.ron",
            r#"(fields: (
                grounded: (type: Bool),
                wall_dir: (type: Float),
                contact_count: (type: Int),
                trigger_hits: (type: Int),
            ))"#,
        ),
        (
            "support_state.ask.ron",
            r#"(answer: (type: Str, default: "none"))"#,
        ),
        (
            "courier.behaviour.nybl",
            r#"components("transform", "motion", "courier")

pub fn on_tick(me, event) {
    let cs = contacts(me.id)
    let grounded = false
    let wall_dir = 0.0
    let triggers = 0
    for c in cs {
        if c.trigger {
            triggers += 1
        } else {
            if c.normal.y < -0.5 {
                grounded = true
            }
            if c.normal.x < -0.5 || c.normal.x > 0.5 {
                wall_dir = c.normal.x
            }
        }
    }
    me.courier.grounded = grounded
    me.courier.wall_dir = wall_dir
    me.courier.contact_count = cs.len()
    me.courier.trigger_hits = triggers
    return me
}

pub fn answer_support_state(me, params) {
    let has_floor = false
    let has_wall = false
    for c in contacts(me.id) {
        if !c.trigger {
            if c.normal.y < -0.5 {
                has_floor = true
            }
            if c.normal.x < -0.5 || c.normal.x > 0.5 {
                has_wall = true
            }
        }
    }
    if has_floor && has_wall {
        return "corner"
    }
    if has_floor {
        return "grounded"
    }
    if has_wall {
        return "wall"
    }
    return "air"
}
"#,
        ),
        (
            "courier.prefab.ron",
            r#"(
                components: (
                    transform: (position: (0.0, 60.0)),
                    motion: (velocity: (0.0, 300.0)),
                    collider: (size: (16.0, 24.0)),
                    courier: (),
                ),
                behaviours: ["courier"],
            )"#,
        ),
        (
            "solid.prefab.ron",
            r#"(components: (transform: (), collider: (size: (200.0, 16.0))))"#,
        ),
        (
            "zone.prefab.ron",
            r#"(components: (transform: (), collider: (size: (24.0, 24.0), trigger: true)))"#,
        ),
        (
            "platformer.test.nybl",
            r#"pub fn test_contacts_in_game_test() {
    let floor = spawn("solid", {"transform": {"position": vec2(0.0, 100.0)}})
    let courier = spawn("courier", {"transform": {"position": vec2(0.0, 60.0)}})
    step(5)
    assert_eq(contacts(courier), [{"other": floor, "normal": vec2(0.0, -1.0), "trigger": false}])
    assert_eq(ask(courier, "support_state"), "grounded")
}
"#,
        ),
    ]);

    // Verify `contacts(id)` works inside game tests (`.test.nybl`).
    let report = run_tests(&files, None);
    assert_eq!(report.problems, []);
    assert_eq!(report.content, []);
    assert_eq!(report.tests.len(), 1);
    assert!(report.tests[0].passed, "{:?}", report.tests[0].failure);

    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    // Floor spans x in [-100, 100], top at y = 92.
    let floor = world.spawn("solid", None).unwrap();
    world
        .set_field(floor, "transform", "position", Value::Vec2(0.0, 100.0))
        .unwrap();

    // Vertical wall past the ledge: left face at x = 124, spans y in [40, 240].
    let wall = world.spawn("solid", None).unwrap();
    world
        .set_field(wall, "transform", "position", Value::Vec2(132.0, 140.0))
        .unwrap();
    world
        .set_field(wall, "collider", "size", Value::Vec2(16.0, 200.0))
        .unwrap();

    let courier = world.spawn("courier", None).unwrap();

    // 1. Falling in mid-air (3 steps = 15 units down, still 5 units above floor).
    for _ in 0..3 {
        step(&mut world);
        assert_eq!(world.contacts(courier), &[]);
    }
    assert_eq!(
        world
            .eval(&format!("ask({}, \"support_state\")", courier.0))
            .unwrap()
            .value,
        serde_json::json!("air")
    );

    // 2. Step 4 lands on the horizontal floor.
    step(&mut world);
    assert_eq!(
        world.contacts(courier),
        &[Contact2d {
            other: floor,
            normal: (0.0, -1.0),
            trigger: false,
        }]
    );
    assert_eq!(
        world.contacts(floor),
        &[Contact2d {
            other: courier,
            normal: (0.0, 1.0),
            trigger: false,
        }]
    );

    // Step 5 runs `on_tick` and sees the grounded floor contact.
    step(&mut world);
    assert_eq!(
        world.field(courier, "courier", "grounded"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        world.field(courier, "courier", "wall_dir"),
        Some(&Value::Float(0.0))
    );
    assert_eq!(
        world.field(courier, "courier", "contact_count"),
        Some(&Value::Int(1))
    );
    assert_eq!(
        world
            .eval(&format!("ask({}, \"support_state\")", courier.0))
            .unwrap()
            .value,
        serde_json::json!("grounded")
    );
    assert_eq!(
        world
            .eval(&format!("contacts({})", courier.0))
            .unwrap()
            .value,
        serde_json::json!([{
            "other": floor.0,
            "normal": {"x": 0.0, "y": -1.0},
            "trigger": false,
        }])
    );

    // 3. Walk horizontally right along the floor while gravity keeps pressing down.
    world
        .set_field(courier, "motion", "velocity", Value::Vec2(600.0, 300.0))
        .unwrap();
    let mut stepped_off = false;
    for _ in 0..20 {
        let was_on_floor = position(&world, courier).0 - 8.0 < 100.0;
        step(&mut world);
        let (x, _) = position(&world, courier);
        if x - 8.0 < 100.0 {
            assert_eq!(
                world.contacts(courier),
                &[Contact2d {
                    other: floor,
                    normal: (0.0, -1.0),
                    trigger: false,
                }],
                "still on floor at x={x}"
            );
        } else {
            assert!(was_on_floor, "should cross the ledge in one step");
            // On the very step the courier's feet clear the ledge, floor support
            // stops immediately (even though the sweep touched the floor at t=0).
            assert!(
                !world.contacts(courier).iter().any(|c| c.other == floor),
                "floor should no longer be reported after walking off ledge at x={x}: {:?}",
                world.contacts(courier)
            );
            stepped_off = true;
            break;
        }
    }
    assert!(stepped_off, "courier should have walked off the floor ledge");

    // On the step after clearing the ledge, the script observes airborne state
    // (not grounded) before reaching the wall.
    step(&mut world);
    assert_eq!(
        world.field(courier, "courier", "grounded"),
        Some(&Value::Bool(false))
    );

    // 4. Continue pushing right & falling into the vertical wall at x = 124.
    let mut hit_wall = false;
    for _ in 0..10 {
        step(&mut world);
        if world
            .contacts(courier)
            .iter()
            .any(|c| c.other == wall && c.normal == (-1.0, 0.0) && !c.trigger)
        {
            hit_wall = true;
            break;
        }
    }
    assert!(hit_wall, "courier should slide against the vertical wall");
    let y_on_wall = position(&world, courier).1;
    step(&mut world);
    assert!(
        position(&world, courier).1 > y_on_wall,
        "courier should slide downward along the wall"
    );
    assert_eq!(
        world.contacts(courier),
        &[Contact2d {
            other: wall,
            normal: (-1.0, 0.0),
            trigger: false,
        }]
    );
    assert_eq!(
        world.field(courier, "courier", "grounded"),
        Some(&Value::Bool(false))
    );
    assert_eq!(
        world.field(courier, "courier", "wall_dir"),
        Some(&Value::Float(-1.0))
    );
    assert_eq!(
        world
            .eval(&format!("ask({}, \"support_state\")", courier.0))
            .unwrap()
            .value,
        serde_json::json!("wall")
    );

    // 5. Transition from top of a block onto its side: normal updates to side normal.
    world
        .set_field(courier, "transform", "position", Value::Vec2(99.0, 79.99))
        .unwrap();
    world
        .set_field(courier, "motion", "velocity", Value::Vec2(600.0, 300.0))
        .unwrap();
    step(&mut world); // Clears right edge of `floor` (x = 109.0 > 108.0).
    assert!(!world.contacts(courier).iter().any(|c| c.other == floor));
    world
        .set_field(courier, "motion", "velocity", Value::Vec2(-300.0, 600.0))
        .unwrap();
    step(&mut world); // Falls alongside and presses left into `floor`'s right face.
    assert_eq!(
        world.contacts(courier),
        &[Contact2d {
            other: floor,
            normal: (1.0, 0.0),
            trigger: false,
        }]
    );

    // 6. Corner contact (floor + wall simultaneously), diagonal tile ignored,
    //    and trigger overlap reported with `trigger == true`.
    let corner_wall = world.spawn("solid", None).unwrap();
    world
        .set_field(corner_wall, "transform", "position", Value::Vec2(108.0, 42.0))
        .unwrap();
    world
        .set_field(corner_wall, "collider", "size", Value::Vec2(16.0, 100.0))
        .unwrap();

    // Diagonal tile sitting right at the inner corner (left=100, top=92).
    let diag_tile = world.spawn("solid", None).unwrap();
    world
        .set_field(diag_tile, "transform", "position", Value::Vec2(108.0, 100.0))
        .unwrap();
    world
        .set_field(diag_tile, "collider", "size", Value::Vec2(16.0, 16.0))
        .unwrap();

    let zone = world.spawn("zone", None).unwrap();
    world
        .set_field(zone, "transform", "position", Value::Vec2(92.0, 80.0))
        .unwrap();

    world
        .set_field(courier, "transform", "position", Value::Vec2(85.0, 75.0))
        .unwrap();
    world
        .set_field(courier, "motion", "velocity", Value::Vec2(300.0, 300.0))
        .unwrap();
    step(&mut world);
    step(&mut world);

    let corner_contacts = world.contacts(courier);
    assert_eq!(corner_contacts.len(), 3, "{corner_contacts:?}");
    assert_eq!(
        corner_contacts[0],
        Contact2d {
            other: floor,
            normal: (0.0, -1.0),
            trigger: false,
        }
    );
    assert_eq!(
        corner_contacts[1],
        Contact2d {
            other: corner_wall,
            normal: (-1.0, 0.0),
            trigger: false,
        }
    );
    assert_eq!(corner_contacts[2].other, zone);
    assert!(corner_contacts[2].trigger);
    // Diagonal tile must NOT produce a phantom corner contact.
    assert!(
        !corner_contacts.iter().any(|c| c.other == diag_tile),
        "diagonal corner tile should not appear: {corner_contacts:?}"
    );
    // Ascending `other` order.
    assert!(corner_contacts.windows(2).all(|w| w[0].other < w[1].other));

    step(&mut world);
    assert_eq!(
        world.field(courier, "courier", "grounded"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        world.field(courier, "courier", "wall_dir"),
        Some(&Value::Float(-1.0))
    );
    assert_eq!(
        world.field(courier, "courier", "trigger_hits"),
        Some(&Value::Int(1))
    );
    assert_eq!(
        world
            .eval(&format!("ask({}, \"support_state\")", courier.0))
            .unwrap()
            .value,
        serde_json::json!("corner")
    );

    // 7. Disabled, removing, and missing entities return empty contacts.
    world.set_enabled(corner_wall, false).unwrap();
    assert!(
        !world
            .contacts(courier)
            .iter()
            .any(|c| c.other == corner_wall)
    );
    assert_eq!(world.contacts(corner_wall), &[]);

    world.set_enabled(courier, false).unwrap();
    assert_eq!(world.contacts(courier), &[]);
    assert_eq!(
        world
            .eval(&format!("contacts({})", courier.0))
            .unwrap()
            .value,
        serde_json::json!([])
    );

    world.set_enabled(courier, true).unwrap();
    step(&mut world);
    assert!(world.contacts(courier).iter().any(|c| c.other == floor));
    assert!(world.remove(floor));
    assert!(!world.contacts(courier).iter().any(|c| c.other == floor));
    assert_eq!(world.contacts(floor), &[]);
    assert_eq!(world.contacts(EntityId(99999)), &[]);
    assert_eq!(
        world.eval("contacts(99999)").unwrap().value,
        serde_json::json!([])
    );
}

const HITS_COMPONENT: (&str, &str) = (
    "hits.component.ron",
    r#"(fields: (
        count: (type: Int),
        other: (type: Entity),
        normal: (type: Vec2),
    ))"#,
);

const HITS_BEHAVIOUR: (&str, &str) = (
    "hits.behaviour.nybl",
    r#"components("hits")
pub fn on_collision(me, event) {
    me.hits.count += 1
    me.hits.other = event.other
    me.hits.normal = event.normal
    return me
}
"#,
);

/// Issue #39: A moving solid (`bounce: false`) pushes another moving solid
/// (e.g. a paddle pushing a ball or a player pushing crates), and stops cleanly
/// without clipping when the pushed chain hits a static wall.
#[test]
fn a_moving_solid_pushes_another_moving_solid_and_stops_at_walls() {
    let mut world = common::load_clean(&[
        HITS_COMPONENT,
        HITS_BEHAVIOUR,
        (
            "paddle.prefab.ron",
            r#"(
                components: (
                    transform: (position: (0.0, 0.0)),
                    motion: (velocity: (300.0, 0.0)),
                    collider: (size: (16.0, 40.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "ball.prefab.ron",
            r#"(
                components: (
                    transform: (position: (20.0, 0.0)),
                    motion: (velocity: (0.0, 0.0)),
                    collider: (radius: 8.0, bounce: true),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "crate.prefab.ron",
            r#"(
                components: (
                    transform: (position: (50.0, 0.0)),
                    motion: (velocity: (0.0, 0.0)),
                    collider: (size: (16.0, 16.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "wall.prefab.ron",
            r#"(
                components: (
                    transform: (position: (100.0, 0.0)),
                    collider: (size: (16.0, 100.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
    ]);

    let paddle = world.spawn("paddle", None).unwrap();
    let ball = world.spawn("ball", None).unwrap();
    let crate_b = world.spawn("crate", None).unwrap();
    let wall = world.spawn("wall", None).unwrap();

    // Paddle starts at x=0 (right edge 8), ball at x=20 (left edge 12, right 28),
    // crate at x=50 (left edge 42, right 58), wall at x=100 (left face 92).
    // After 3 steps (15 units travel), paddle pushes the ball unhindered and the
    // ball has not yet reached the crate (right edge ~39 < 42).
    for _ in 0..3 {
        step(&mut world);
    }
    let (px, _) = position(&world, paddle);
    let (bx, _) = position(&world, ball);
    assert!(
        (px - 15.0).abs() < 0.05,
        "paddle should not be held back by the ball: px={px}"
    );
    assert!(
        bx >= px + 8.0 + 8.0 - 1e-6,
        "ball must be pushed ahead of paddle without overlap: px={px}, bx={bx}"
    );
    assert_eq!(hits(&world, paddle).0, 1);
    assert_eq!(hits(&world, paddle).1, Some(ball));
    assert_eq!(hits(&world, ball).0, 1);
    assert_eq!(hits(&world, ball).1, Some(paddle));

    // After 2 more steps (25 units total), the pushed ball reaches and pushes the crate too.
    for _ in 0..2 {
        step(&mut world);
    }
    let (px, _) = position(&world, paddle);
    let (cx, _) = position(&world, crate_b);
    assert!((px - 25.0).abs() < 0.05, "chain push does not slow paddle: px={px}");
    assert!(cx > 50.0, "crate was pushed forward: cx={cx}");
    assert_eq!(hits(&world, ball).0, 2);
    assert_eq!(hits(&world, ball).1, Some(crate_b));
    assert_eq!(hits(&world, crate_b).0, 1);
    assert_eq!(hits(&world, crate_b).1, Some(ball));

    // Continue pushing until the ball pushes the crate against the wall at x=92.
    for _ in 0..40 {
        step(&mut world);
        let (px, _) = position(&world, paddle);
        let (bx, _) = position(&world, ball);
        let (cx, _) = position(&world, crate_b);
        assert!(cx + 8.0 <= 92.0 + 1e-6, "crate clipped wall: cx={cx}");
        assert!(bx + 8.0 <= cx - 8.0 + 1e-6, "ball clipped crate: bx={bx}, cx={cx}");
        assert!(px + 8.0 <= bx - 8.0 + 1e-6, "paddle clipped ball: px={px}, bx={bx}");
    }

    // Wall never moves; chain settles neatly pinned against the wall.
    assert_eq!(position(&world, wall), (100.0, 0.0));
    let (cx, _) = position(&world, crate_b);
    let (bx, _) = position(&world, ball);
    let (px, _) = position(&world, paddle);
    assert!((cx - 84.0).abs() < 0.1, "crate pinned at wall: cx={cx}");
    assert!((bx - 68.0).abs() < 0.1, "ball pinned against crate: bx={bx}");
    assert!((px - 52.0).abs() < 0.1, "paddle pinned against ball: px={px}");
}

/// Issue #39: Starting overlaps between solid colliders separate cleanly on
/// the first step and emit `collision`, while triggers and static-static solid
/// pairs are never separated.
#[test]
fn starting_overlaps_separate_cleanly_and_emit_collision() {
    let mut world = common::load_clean(&[
        HITS_COMPONENT,
        HITS_BEHAVIOUR,
        (
            "static_box.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    collider: (size: (20.0, 20.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "mover_box.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    motion: (velocity: (0.0, 0.0)),
                    collider: (size: (20.0, 20.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "trigger_box.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    collider: (size: (20.0, 20.0), trigger: true),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
    ]);

    // 1. Moving solid overlapping a static solid (x=0 vs x=12 -> 8 units overlap).
    let wall = world.spawn("static_box", None).unwrap();
    world
        .set_field(wall, "transform", "position", Value::Vec2(0.0, 0.0))
        .unwrap();
    let mover = world.spawn("mover_box", None).unwrap();
    world
        .set_field(mover, "transform", "position", Value::Vec2(12.0, 0.0))
        .unwrap();

    // 2. Two moving solids overlapping each other (far away at y=200).
    let pair_a = world.spawn("mover_box", None).unwrap();
    world
        .set_field(pair_a, "transform", "position", Value::Vec2(0.0, 200.0))
        .unwrap();
    let pair_b = world.spawn("mover_box", None).unwrap();
    world
        .set_field(pair_b, "transform", "position", Value::Vec2(10.0, 200.0))
        .unwrap();

    // 3. Trigger overlapping a moving solid (far away at y=400): must NOT separate.
    let trig = world.spawn("trigger_box", None).unwrap();
    world
        .set_field(trig, "transform", "position", Value::Vec2(0.0, 400.0))
        .unwrap();
    let trig_mover = world.spawn("mover_box", None).unwrap();
    world
        .set_field(trig_mover, "transform", "position", Value::Vec2(5.0, 400.0))
        .unwrap();

    // 4. Two static solids overlapping (far away at y=600): must NOT separate.
    let s1 = world.spawn("static_box", None).unwrap();
    world
        .set_field(s1, "transform", "position", Value::Vec2(0.0, 600.0))
        .unwrap();
    let s2 = world.spawn("static_box", None).unwrap();
    world
        .set_field(s2, "transform", "position", Value::Vec2(8.0, 600.0))
        .unwrap();

    step(&mut world);

    // Moving vs static: wall stays put, mover pushed out to x = 20.01.
    assert_eq!(position(&world, wall), (0.0, 0.0));
    let (mx, my) = position(&world, mover);
    assert!(
        (20.0..=20.05).contains(&mx) && my == 0.0,
        "mover=({mx}, {my})"
    );
    assert_eq!(hits(&world, mover).0, 1);
    assert_eq!(hits(&world, mover).1, Some(wall));
    assert_close(hits(&world, mover).2, (1.0, 0.0), CLOSE, "mover normal");
    assert_eq!(hits(&world, wall).0, 1);
    assert_close(hits(&world, wall).2, (-1.0, 0.0), CLOSE, "wall normal");

    // Moving vs moving: split 50/50 symmetrically from centers (0, 200) and (10, 200).
    let (ax, ay) = position(&world, pair_a);
    let (bx, by) = position(&world, pair_b);
    assert!(ay == 200.0 && by == 200.0);
    assert!(
        (20.0..=20.05).contains(&(bx - ax)),
        "sep={}",
        bx - ax
    );
    assert!(((ax + bx) * 0.5 - 5.0).abs() < 1e-6, "midpoint preserved");
    assert_eq!(hits(&world, pair_a).0, 1);
    assert_eq!(hits(&world, pair_b).0, 1);

    // Trigger vs mover: positions unchanged, contact still reported.
    assert_eq!(position(&world, trig), (0.0, 400.0));
    assert_eq!(position(&world, trig_mover), (5.0, 400.0));
    assert_eq!(hits(&world, trig).0, 1);
    assert_eq!(hits(&world, trig_mover).0, 1);

    // Static vs static: positions unchanged.
    assert_eq!(position(&world, s1), (0.0, 600.0));
    assert_eq!(position(&world, s2), (8.0, 600.0));
}

/// Issue #39: Two colliders that both lack `motion` still report each other
/// in `collider.touching`, `collision` events, and `World::contacts(id)`.
#[test]
fn static_colliders_without_motion_report_touching_collision_and_contacts() {
    let mut world = common::load_clean(&[
        HITS_COMPONENT,
        HITS_BEHAVIOUR,
        (
            "static_solid.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    collider: (size: (20.0, 20.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "static_zone.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    collider: (size: (20.0, 20.0), trigger: true),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
    ]);

    let a = world.spawn("static_solid", None).unwrap();
    world
        .set_field(a, "transform", "position", Value::Vec2(0.0, 0.0))
        .unwrap();
    let b = world.spawn("static_zone", None).unwrap();
    world
        .set_field(b, "transform", "position", Value::Vec2(10.0, 0.0))
        .unwrap();

    step(&mut world);

    assert_eq!(
        world.field(a, "collider", "touching"),
        Some(&Value::List(vec![Value::Entity(Some(b))]))
    );
    assert_eq!(
        world.field(b, "collider", "touching"),
        Some(&Value::List(vec![Value::Entity(Some(a))]))
    );
    assert_eq!(hits(&world, a).0, 1);
    assert_eq!(hits(&world, a).1, Some(b));
    assert_close(hits(&world, a).2, (-1.0, 0.0), CLOSE, "a normal");
    assert_eq!(hits(&world, b).0, 1);
    assert_eq!(hits(&world, b).1, Some(a));
    assert_close(hits(&world, b).2, (1.0, 0.0), CLOSE, "b normal");
    assert_eq!(
        world.contacts(a),
        &[Contact2d {
            other: b,
            normal: (-1.0, 0.0),
            trigger: true,
        }]
    );
    assert_eq!(
        world.contacts(b),
        &[Contact2d {
            other: a,
            normal: (1.0, 0.0),
            trigger: false,
        }]
    );

    // Staying in contact does not re-emit `collision`.
    step(&mut world);
    assert_eq!(hits(&world, a).0, 1);
    assert_eq!(hits(&world, b).0, 1);

    // Moving apart clears `touching` and `contacts`; moving back re-emits `collision`.
    world
        .set_field(b, "transform", "position", Value::Vec2(100.0, 0.0))
        .unwrap();
    step(&mut world);
    assert_eq!(
        world.field(a, "collider", "touching"),
        Some(&Value::List(Vec::new()))
    );
    assert_eq!(world.contacts(a), &[]);

    world
        .set_field(b, "transform", "position", Value::Vec2(10.0, 0.0))
        .unwrap();
    step(&mut world);
    assert_eq!(hits(&world, a).0, 2);
    assert_eq!(hits(&world, b).0, 2);
}

/// Issue #39: Box colliders respect 2D `transform.rotation`, deflecting
/// circles and boxes off tilted faces with rotated normals while ignoring the
/// empty corners of the axis-aligned bounding box.
#[test]
fn rotated_box_colliders_deflect_off_tilted_faces_and_miss_empty_aabb_corners() {
    let frac_pi_4 = std::f64::consts::FRAC_PI_4;
    let inv_sqrt_2 = std::f64::consts::FRAC_1_SQRT_2;

    let mut world = common::load_clean(&[
        HITS_COMPONENT,
        HITS_BEHAVIOUR,
        (
            "ramp.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    collider: (size: (80.0, 16.0)),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "ball.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    motion: (velocity: (0.0, 600.0)),
                    collider: (radius: 6.0, bounce: true),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
        (
            "box_ball.prefab.ron",
            r#"(
                components: (
                    transform: (),
                    motion: (velocity: (0.0, 600.0)),
                    collider: (size: (12.0, 12.0), bounce: true),
                    hits: (),
                ),
                behaviours: ["hits"],
            )"#,
        ),
    ]);

    // Ramp 1 at (0, 0) tilted +45°: top-right face normal is (+1/√2, -1/√2).
    // A downward velocity (0, 600) reflects off (+1/√2, -1/√2) into (+600, 0)!
    let ramp1 = world.spawn("ramp", None).unwrap();
    world
        .set_field(ramp1, "transform", "position", Value::Vec2(0.0, 0.0))
        .unwrap();
    world
        .set_field(ramp1, "transform", "rotation", Value::Float(frac_pi_4))
        .unwrap();

    let circle = world.spawn("ball", None).unwrap();
    world
        .set_field(circle, "transform", "position", Value::Vec2(0.0, -40.0))
        .unwrap();

    // Ramp 2 at (300, 0) tilted +45°: test with a moving box collider.
    let ramp2 = world.spawn("ramp", None).unwrap();
    world
        .set_field(ramp2, "transform", "position", Value::Vec2(300.0, 0.0))
        .unwrap();
    world
        .set_field(ramp2, "transform", "rotation", Value::Float(frac_pi_4))
        .unwrap();

    let box_mover = world.spawn("box_ball", None).unwrap();
    world
        .set_field(box_mover, "transform", "position", Value::Vec2(300.0, -40.0))
        .unwrap();

    // Ramp 3 at (600, 0) tilted +45° (80x16 -> AABB extends ~±34 in X and Y).
    // The empty top-left corner around (600 - 28, -28) is inside the AABB
    // ([-34, +34]^2) but well outside the rotated box!
    let ramp3 = world.spawn("ramp", None).unwrap();
    world
        .set_field(ramp3, "transform", "position", Value::Vec2(600.0, 0.0))
        .unwrap();
    world
        .set_field(ramp3, "transform", "rotation", Value::Float(frac_pi_4))
        .unwrap();

    let corner_circle = world.spawn("ball", None).unwrap();
    world
        .set_field(
            corner_circle,
            "transform",
            "position",
            Value::Vec2(624.0, -45.0),
        )
        .unwrap();
    world
        .set_field(
            corner_circle,
            "motion",
            "velocity",
            Value::Vec2(0.0, 120.0),
        )
        .unwrap();

    let corner_box = world.spawn("box_ball", None).unwrap();
    world
        .set_field(
            corner_box,
            "transform",
            "position",
            Value::Vec2(576.0, 45.0),
        )
        .unwrap();
    world
        .set_field(
            corner_box,
            "motion",
            "velocity",
            Value::Vec2(0.0, -120.0),
        )
        .unwrap();

    for _ in 0..10 {
        step(&mut world);
    }

    // Both circle and box deflected cleanly off the 45° ramp into (+600, 0).
    assert_close(velocity(&world, circle), (600.0, 0.0), 1e-6, "circle bounce");
    assert_eq!(hits(&world, circle).0, 1);
    assert_close(
        hits(&world, circle).2,
        (inv_sqrt_2, -inv_sqrt_2),
        1e-6,
        "circle rotated normal",
    );

    assert_close(
        velocity(&world, box_mover),
        (600.0, 0.0),
        1e-6,
        "box bounce",
    );
    assert_eq!(hits(&world, box_mover).0, 1);
    assert_close(
        hits(&world, box_mover).2,
        (inv_sqrt_2, -inv_sqrt_2),
        1e-6,
        "box rotated normal",
    );

    // Movers passing through the empty AABB corners did NOT collide with ramp3.
    // Over 10 steps at 120 units/s (20 units): corner_circle reaches y=-25 (inside AABB [-34, 34])
    // and corner_box reaches y=+25 (inside AABB [-34, 34]) while staying clear of the tilted box.
    assert_eq!(hits(&world, corner_circle).0, 0);
    assert_close(position(&world, corner_circle), (624.0, -25.0), 1e-6, "corner circle");
    assert_eq!(hits(&world, corner_box).0, 0);
    assert_close(position(&world, corner_box), (576.0, 25.0), 1e-6, "corner box");
}

/// Issue #38: Broadphase + cached step runs hundreds of bouncing colliders
/// deterministically and comfortably within a 60 Hz frame budget in release.
#[test]
fn broadphase_steps_hundreds_of_colliders_deterministically_within_budget() {
    use std::time::Instant;

    let build_arena = || {
        let mut world = common::load_clean(&[
            (
                "wall.prefab.ron",
                r#"(components: (transform: (), collider: (size: (1000.0, 20.0))))"#,
            ),
            (
                "ball.prefab.ron",
                r#"(components: (transform: (), motion: (), collider: (radius: 6.0, bounce: true)))"#,
            ),
            (
                "block.prefab.ron",
                r#"(components: (transform: (), motion: (), collider: (size: (12.0, 12.0), bounce: true)))"#,
            ),
            (
                "zone.prefab.ron",
                r#"(components: (transform: (), collider: (size: (40.0, 40.0), trigger: true)))"#,
            ),
        ]);

        // 4 static arena boundary walls enclosing [-500, 500] x [-500, 500].
        let wall_specs = [
            ((0.0, -510.0), (1040.0, 20.0)),
            ((0.0, 510.0), (1040.0, 20.0)),
            ((-510.0, 0.0), (20.0, 1040.0)),
            ((510.0, 0.0), (20.0, 1040.0)),
        ];
        for (pos, size) in wall_specs {
            let wall = world.spawn("wall", None).unwrap();
            world
                .set_field(wall, "transform", "position", Value::Vec2(pos.0, pos.1))
                .unwrap();
            world
                .set_field(wall, "collider", "size", Value::Vec2(size.0, size.1))
                .unwrap();
        }

        // 4 static trigger zones.
        for (zx, zy) in [(-200.0, -200.0), (200.0, -200.0), (-200.0, 200.0), (200.0, 200.0)] {
            let zone = world.spawn("zone", None).unwrap();
            world
                .set_field(zone, "transform", "position", Value::Vec2(zx, zy))
                .unwrap();
        }

        // 360 moving bouncing colliders (18x20 grid, mix of circles, AABBs, and rotated boxes).
        let mut movers = Vec::with_capacity(360);
        for row in 0..18 {
            for col in 0..20 {
                let idx = row * 20 + col;
                let prefab = if idx % 2 == 0 { "ball" } else { "block" };
                let id = world.spawn(prefab, None).unwrap();
                let x = -450.0 + col as f64 * 47.0;
                let y = -425.0 + row as f64 * 50.0;
                let angle = (idx as f64) * 1.13;
                let vx = angle.cos() * 240.0;
                let vy = angle.sin() * 240.0;
                world
                    .set_field(id, "transform", "position", Value::Vec2(x, y))
                    .unwrap();
                if idx % 6 == 1 {
                    world
                        .set_field(id, "transform", "rotation", Value::Float(0.4))
                        .unwrap();
                }
                world
                    .set_field(id, "motion", "velocity", Value::Vec2(vx, vy))
                    .unwrap();
                movers.push(id);
            }
        }
        (world, movers)
    };

    let (mut world_a, movers_a) = build_arena();
    let (mut world_b, _) = build_arena();

    let steps = 60;
    let start = Instant::now();
    for _ in 0..steps {
        step(&mut world_a);
    }
    let elapsed = start.elapsed();
    let avg_ms = elapsed.as_secs_f64() * 1000.0 / steps as f64;
    eprintln!(
        "368 colliders (360 moving/bouncing): {steps} steps in {:.2} ms (avg {:.3} ms/step)",
        elapsed.as_secs_f64() * 1000.0,
        avg_ms
    );

    for _ in 0..steps {
        step(&mut world_b);
    }

    // 100% deterministic across repeated runs (entities + contacts).
    assert_eq!(snapshot(&world_a), snapshot(&world_b));
    for id in world_a.entities() {
        assert_eq!(world_a.contacts(id), world_b.contacts(id));
    }

    // All 360 movers stayed inside the arena.
    for id in movers_a {
        let (x, y) = position(&world_a, id);
        assert!(
            x.abs() <= 500.0 && y.abs() <= 500.0,
            "mover {id} escaped arena to ({x}, {y})"
        );
    }

    #[cfg(not(debug_assertions))]
    assert!(
        avg_ms < 16.6,
        "release step time {avg_ms:.3} ms exceeded 60 Hz frame budget (16.6 ms)"
    );
}

/// Parent and child solid colliders do not separate away from each other or
/// self-block/detach when the parent moves.
#[test]
fn parent_and_child_solid_colliders_move_together_without_self_blocking_or_runaway() {
    let mut world = common::load_clean(&[
        (
            "rig.prefab.ron",
            r#"(
                components: (
                    transform: (position: (0.0, 0.0)),
                    motion: (velocity: (0.0, 0.0)),
                    collider: (size: (24.0, 24.0)),
                ),
                children: [
                    (
                        name: "shield_overlap",
                        components: (
                            transform: (position: (6.0, 0.0)),
                            collider: (size: (16.0, 16.0)),
                        ),
                    ),
                    (
                        name: "nose_ahead",
                        components: (
                            transform: (position: (24.0, 0.0)),
                            motion: (velocity: (0.0, 0.0)),
                            collider: (size: (12.0, 12.0)),
                        ),
                    ),
                ],
            )"#,
        ),
        (
            "wall.prefab.ron",
            r#"(components: (transform: (position: (200.0, 0.0)), collider: (size: (16.0, 100.0))))"#,
        ),
    ]);

    let parent = world.spawn("rig", None).unwrap();
    let shield = world.child_named(parent, "shield_overlap").unwrap();
    let nose = world.child_named(parent, "nose_ahead").unwrap();
    let _wall = world.spawn("wall", None).unwrap();

    // 1. At velocity (0, 0), overlapping parent + child solid colliders must not
    //    separate or rocket away across steps.
    for _ in 0..10 {
        step(&mut world);
    }
    assert_eq!(position(&world, parent), (0.0, 0.0));
    assert_eq!(position(&world, shield), (6.0, 0.0));
    assert_eq!(position(&world, nose), (24.0, 0.0));

    // 2. When the parent moves right at 300 units/s (5 units/step) for 10 steps,
    //    neither the overlapping child nor the ahead child with `motion` blocks
    //    or detaches from the parent; local offsets stay intact.
    world
        .set_field(parent, "motion", "velocity", Value::Vec2(300.0, 0.0))
        .unwrap();
    for _ in 0..10 {
        step(&mut world);
    }
    assert_close(position(&world, parent), (50.0, 0.0), 1e-6, "parent moved freely");
    assert_close(position(&world, shield), (6.0, 0.0), 1e-6, "shield local offset unchanged");
    assert_close(position(&world, nose), (24.0, 0.0), 1e-6, "nose local offset unchanged");
    let nose_world = world.world_transform(nose).position;
    assert!(
        (f64::from(nose_world.x) - 74.0).abs() < 1e-4 && nose_world.y.abs() < 1e-4,
        "nose world position should track parent: {nose_world:?}"
    );
}
