//! 3D spatial queries and collision helpers (issue #14):
//! `collider3d`, `walk_surface`, `raycast3d`, `ground_height`, `move_capsule`, `overlap_sphere`.

mod common;

use common::{load_clean, source, world_in};
use mycelium_core::{COLLIDER3D, EntityId, Role, Update, Value, WALK_SURFACE};

fn approx(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn raycast3d_hits_shapes_rotated_scaled_surfaces_and_filters_layers_triggers_enabled() {
    let mut world = load_clean(&[
        (
            "scene.prefab.ron",
            r#"(
                children: [
                    (
                        name: "box_wall",
                        components: (
                            transform3d: (position: (5.0, 1.0, 0.0)),
                            collider3d: (shape: "box", size: (2.0, 2.0, 2.0), layer: 1),
                        ),
                    ),
                    (
                        name: "sphere_target",
                        components: (
                            transform3d: (position: (0.0, 1.0, -6.0)),
                            collider3d: (shape: "sphere", radius: 1.0, layer: 2),
                        ),
                    ),
                    (
                        name: "capsule_pillar",
                        components: (
                            transform3d: (position: (-5.0, 1.0, 0.0)),
                            collider3d: (shape: "capsule", radius: 0.5, height: 2.0, layer: 4),
                        ),
                    ),
                    (
                        name: "trigger_zone",
                        components: (
                            transform3d: (position: (2.0, 1.0, 0.0)),
                            collider3d: (shape: "box", size: (1.0, 2.0, 2.0), layer: 1, trigger: true),
                        ),
                    ),
                    (
                        name: "rotated_scaled_wall",
                        components: (
                            transform3d: (
                                position: (0.0, 1.0, 8.0),
                                rotation: (0.0, 0.7853981633974483, 0.0),
                                scale: (2.0, 1.0, 1.0),
                            ),
                            collider3d: (shape: "box", size: (2.0, 2.0, 1.0), layer: 1),
                        ),
                    ),
                    (
                        name: "floor_surface",
                        components: (
                            transform3d: (position: (0.0, -0.1, 0.0)),
                            walk_surface: (shape: "box", size: (6.0, 0.2, 6.0), material: "stone", layer: 8),
                        ),
                    ),
                    (
                        name: "circle_pad",
                        components: (
                            transform3d: (position: (20.0, -0.1, 0.0)),
                            walk_surface: (shape: "circle", radius: 2.0, size: (4.0, 0.2, 4.0), material: "wood", layer: 8),
                        ),
                    ),
                    (
                        name: "group",
                        children: [
                            (
                                name: "child_blocker",
                                components: (
                                    transform3d: (position: (0.0, 1.0, -2.5)),
                                    collider3d: (shape: "box", size: (1.0, 2.0, 1.0), layer: 2),
                                ),
                            ),
                        ],
                    ),
                ],
            )"#,
        ),
        ("probe.ask.ron", "(answer: (type: Bool, default: false))"),
        (
            "asker.behaviour.nybl",
            r#"pub fn answer_probe(me, params) {
    let hit = raycast3d(vec3(0.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0), 10.0, 1)
    return hit.hit && hit.distance > 3.9 && hit.distance < 4.1
}
"#,
        ),
        ("probe_entity.prefab.ron", r#"(behaviours: ["asker"])"#),
    ]);

    world.load_scene("scene").unwrap();
    let scene = world.scene().unwrap();
    let box_wall = world.find_descendant(scene, "box_wall").unwrap();
    let sphere_target = world.find_descendant(scene, "sphere_target").unwrap();
    let capsule_pillar = world.find_descendant(scene, "capsule_pillar").unwrap();
    let rotated_wall = world.find_descendant(scene, "rotated_scaled_wall").unwrap();
    let floor_surface = world.find_descendant(scene, "floor_surface").unwrap();
    let circle_pad = world.find_descendant(scene, "circle_pad").unwrap();
    let group = world.find_descendant(scene, "group").unwrap();
    let child_blocker = world.find_descendant(scene, "child_blocker").unwrap();

    // Box hit: trigger at x=2 is skipped, hits box_wall near face at x=4.0.
    let hit = world.raycast3d((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), 10.0, 1);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(box_wall));
    assert!(approx(hit.distance, 4.0, 1e-4), "got {}", hit.distance);
    assert!(approx(hit.point.0, 4.0, 1e-4));
    assert!(approx(hit.normal.0, -1.0, 1e-4));

    // Layer mask filtering: layer 2 hits child_blocker at z = -2.0 before sphere at z = -5.0.
    let hit = world.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, -1.0), 10.0, 2);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(child_blocker));
    assert!(approx(hit.distance, 2.0, 1e-4));

    // Disabling parent group excludes child_blocker, so ray now hits sphere_target at z = -5.0.
    world.set_enabled(group, false).unwrap();
    let hit = world.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, -1.0), 10.0, 2);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(sphere_target));
    assert!(approx(hit.distance, 5.0, 1e-4));
    assert!(approx(hit.normal.2, 1.0, 1e-4));

    // Layer mask mismatch misses sphere_target; mask <= 0 hits all layers.
    assert!(!world.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, -1.0), 10.0, 1).hit);
    assert_eq!(
        world
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, -1.0), 10.0, 0)
            .entity,
        Some(sphere_target)
    );

    // Capsule hit along -X (center at -5, radius 0.5 -> hit at -4.5).
    let hit = world.raycast3d((0.0, 1.0, 0.0), (-2.0, 0.0, 0.0), 10.0, 4);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(capsule_pillar));
    assert!(approx(hit.distance, 4.5, 1e-4));
    assert!(approx(hit.normal.0, 1.0, 1e-4));

    // Rotated & scaled box at (0, 1, 8), rotated 45 deg around Y, local half extents (2.0, 1.0, 0.5).
    // Ray along +Z from (0, 1, 0) enters the rotated -Z face:
    // Local -Z face is at local z = -0.5; rotated 45 deg, world normal is (-sqrt(2)/2, 0, -sqrt(2)/2)
    // and distance from center along world Z to that plane is 0.5 / cos(45 deg) = sqrt(0.5) ≈ 0.70710678.
    let expected_dist = 8.0 - std::f64::consts::FRAC_1_SQRT_2;
    let hit = world.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 20.0, 1);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(rotated_wall));
    assert!(
        approx(hit.distance, expected_dist, 1e-3),
        "expected {expected_dist}, got {}",
        hit.distance
    );
    assert!(
        approx(hit.normal.0, -std::f64::consts::FRAC_1_SQRT_2, 1e-3)
            && approx(hit.normal.2, -std::f64::consts::FRAC_1_SQRT_2, 1e-3),
        "unexpected rotated box normal: {:?}",
        hit.normal
    );

    // Raycast against box and circle walk_surfaces.
    let hit = world.raycast3d((0.0, 3.0, 0.0), (0.0, -1.0, 0.0), 10.0, 8);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(floor_surface));
    assert!(approx(hit.distance, 3.0, 1e-4));
    assert!(approx(hit.normal.1, 1.0, 1e-4));

    let hit = world.raycast3d((21.5, 2.0, 0.0), (0.0, -1.0, 0.0), 10.0, 8);
    assert!(hit.hit);
    assert_eq!(hit.entity, Some(circle_pad));
    assert!(approx(hit.distance, 2.0, 1e-4));
    // Outside circle radius 2.0 (at x=21.9, z=1.9 -> dist = sqrt(1.9^2+1.9^2) > 2.0) misses!
    assert!(!world.raycast3d((21.9, 2.0, 1.9), (0.0, -1.0, 0.0), 10.0, 8).hit);

    // Toggling `collider3d.active = false` disables collision immediately.
    world
        .set_field(box_wall, COLLIDER3D, "active", Value::Bool(false))
        .unwrap();
    assert!(!world.raycast3d((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), 10.0, 1).hit);
    world
        .set_field(box_wall, COLLIDER3D, "active", Value::Bool(true))
        .unwrap();

    // Miss edge cases: out of range, zero dir, max_dist <= 0.
    let miss_range = world.raycast3d((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), 3.0, 1);
    assert!(!miss_range.hit && miss_range.entity.is_none() && miss_range.distance == 0.0);
    let miss_dir = world.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 0.0), 10.0, 0);
    assert!(!miss_dir.hit);
    let miss_dist = world.raycast3d((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), 0.0, 0);
    assert!(!miss_dist.hit);

    // Verify Nybl `eval` and `ask` read-only execution + NaN rejection.
    let asker = world.spawn("probe_entity", None).unwrap();
    let via_ask = world
        .eval(&format!("ask({asker}, \"probe\")"))
        .unwrap()
        .value;
    assert_eq!(via_ask, serde_json::json!(true));

    let via_eval = world
        .eval("raycast3d(vec3(0.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0), 10.0, 1)")
        .unwrap()
        .value;
    assert_eq!(via_eval["hit"], serde_json::json!(true));
    assert_eq!(via_eval["entity"], serde_json::json!(box_wall.0));
    assert!(approx(via_eval["distance"].as_f64().unwrap(), 4.0, 1e-4));

    assert!(
        world
            .eval("raycast3d(vec3(0.0, 1.0, 0.0), vec3(1.0, 0.0, 0.0), 0.0 / 0.0, 1)")
            .is_err()
    );
}

#[test]
fn ground_height_supports_multi_elevation_boxes_circles_ramps_step_up_and_materials() {
    let mut world = load_clean(&[(
        "arena.prefab.ron",
        r#"(
            children: [
                (
                    name: "low_floor",
                    components: (
                        transform3d: (position: (0.0, -0.1, 0.0)),
                        walk_surface: (shape: "box", size: (8.0, 0.2, 8.0), material: "stone"),
                    ),
                ),
                (
                    name: "upper_bridge",
                    components: (
                        transform3d: (position: (0.0, 1.9, 0.0)),
                        walk_surface: (shape: "box", size: (4.0, 0.2, 4.0), material: "wood", ceiling_y: 4.5),
                    ),
                ),
                (
                    name: "circle_chamber",
                    components: (
                        transform3d: (position: (12.0, 0.4, 0.0)),
                        walk_surface: (shape: "circle", radius: 3.0, size: (6.0, 0.2, 6.0), material: "ice", ceiling_y: 3.2),
                    ),
                ),
                (
                    name: "north_ramp",
                    components: (
                        transform3d: (position: (0.0, 1.0, 6.0)),
                        walk_surface: (
                            shape: "ramp",
                            size: (4.0, 2.0, 4.0),
                            slope_normal: (0.0, 2.0, -1.0),
                            material: "stone_ramp",
                        ),
                    ),
                ),
            ],
        )"#,
    )]);

    world.load_scene("arena").unwrap();
    let scene = world.scene().unwrap();
    let low_floor = world.find_descendant(scene, "low_floor").unwrap();
    let upper_bridge = world.find_descendant(scene, "upper_bridge").unwrap();
    let circle_chamber = world.find_descendant(scene, "circle_chamber").unwrap();
    let north_ramp = world.find_descendant(scene, "north_ramp").unwrap();

    // At y=0.2 with max_step_up=0.5, upper_bridge (y=2.0) is filtered out -> lands on low_floor (y=0.0).
    let low = world.ground_height(0.0, 0.2, 0.0, 0.3, 0.5);
    assert!(low.supported);
    assert_eq!(low.entity, Some(low_floor));
    assert!(approx(low.y, 0.0, 1e-4));
    assert_eq!(low.material, "stone");
    assert_eq!(low.ceiling_y, 0.0);

    // At y=1.6 with max_step_up=0.5, upper_bridge (y=2.0 <= 2.1) is chosen over low_floor!
    let high = world.ground_height(0.0, 1.6, 0.0, 0.3, 0.5);
    assert!(high.supported);
    assert_eq!(high.entity, Some(upper_bridge));
    assert!(approx(high.y, 2.0, 1e-4));
    assert_eq!(high.material, "wood");
    assert!(approx(high.ceiling_y, 4.5, 1e-4));

    // Circle chamber at (12, 0.4, 0) with half_y=0.1 -> top y=0.5, radius 3.0.
    // Query at x=15.2 (distance 3.2) with radius 0.3 (3.0 + 0.3 = 3.3) is supported; with radius 0.1 is not.
    let circ_in = world.ground_height(15.2, 1.0, 0.0, 0.3, 0.5);
    assert!(circ_in.supported);
    assert_eq!(circ_in.entity, Some(circle_chamber));
    assert!(approx(circ_in.y, 0.5, 1e-4));
    assert_eq!(circ_in.material, "ice");
    assert!(approx(circ_in.ceiling_y, 3.2, 1e-4));

    let circ_out = world.ground_height(15.2, 1.0, 0.0, 0.1, 0.5);
    assert!(!circ_out.supported);
    assert!(circ_out.entity.is_none());
    assert_eq!(circ_out.material, "");
    assert!(approx(circ_out.normal.1, 1.0, 1e-6));

    // Ramp centered at (0, 1.0, 6.0), size (4, 2, 4), slope_normal (0, 2, -1) => rises +0.5m per +1m Z.
    // z=4.0 is on the exact seam with low_floor (both at y=0.0, lower id wins);
    // z=4.1..8.0 climbs smoothly from 0.05 to 2.0.
    let expected_ny = 2.0 / 5.0_f64.sqrt();
    let expected_nz = -1.0 / 5.0_f64.sqrt();
    let seam = world.ground_height(0.0, 0.5, 4.0, 0.0, 0.5);
    assert!(seam.supported && approx(seam.y, 0.0, 1e-4));
    for (z, expected_y) in [(4.2, 0.1), (5.0, 0.5), (6.0, 1.0), (7.0, 1.5), (8.0, 2.0)] {
        let g = world.ground_height(0.0, expected_y + 0.5, z, 0.0, 0.5);
        assert!(g.supported, "ramp should support at z={z}");
        assert_eq!(g.entity, Some(north_ramp));
        assert!(
            approx(g.y, expected_y, 1e-4),
            "at z={z}: expected y={expected_y}, got {}",
            g.y
        );
        assert!(approx(g.normal.0, 0.0, 1e-4));
        assert!(approx(g.normal.1, expected_ny, 1e-4));
        assert!(approx(g.normal.2, expected_nz, 1e-4));
        assert_eq!(g.material, "stone_ramp");
    }

    // Clamping past top edge of ramp (z=8.2 within radius=0.3) stays clamped at y=2.0.
    let clamped = world.ground_height(0.0, 2.5, 8.2, 0.3, 0.5);
    assert!(clamped.supported);
    assert!(approx(clamped.y, 2.0, 1e-4));

    // Raycast onto the sloped ramp hits the sloped top with the exact unit slope normal.
    let ramp_ray = world.raycast3d((0.0, 5.0, 7.0), (0.0, -1.0, 0.0), 10.0, 0);
    assert!(ramp_ray.hit);
    assert_eq!(ramp_ray.entity, Some(north_ramp));
    assert!(approx(ramp_ray.point.1, 1.5, 1e-3));
    assert!(approx(ramp_ray.normal.1, expected_ny, 1e-3));
    assert!(approx(ramp_ray.normal.2, expected_nz, 1e-3));

    // Verify Nybl `ground_height` struct fields match.
    let nybl_g = world
        .eval("ground_height(0.0, 1.6, 0.0, 0.3, 0.5)")
        .unwrap()
        .value;
    assert_eq!(nybl_g["supported"], serde_json::json!(true));
    assert_eq!(nybl_g["material"], serde_json::json!("wood"));
    assert_eq!(nybl_g["entity"], serde_json::json!(upper_bridge.0));
    assert!(approx(nybl_g["y"].as_f64().unwrap(), 2.0, 1e-4));
    assert!(approx(nybl_g["ceiling_y"].as_f64().unwrap(), 4.5, 1e-4));
}

#[test]
fn move_capsule_slides_along_walls_respects_dynamic_ward_and_crouch_ceiling() {
    let mut world = load_clean(&[
        (
            "hall.prefab.ron",
            r#"(
                children: [
                    (
                        name: "east_wall",
                        components: (
                            transform3d: (position: (2.5, 1.5, 0.0)),
                            collider3d: (shape: "box", size: (1.0, 3.0, 10.0), layer: 1),
                        ),
                    ),
                    (
                        name: "ice_ward",
                        components: (
                            transform3d: (position: (0.0, 1.5, -3.5)),
                            collider3d: (shape: "box", size: (4.0, 3.0, 1.0), layer: 1, active: true),
                        ),
                        behaviours: ["ward_ctrl"],
                    ),
                    (
                        name: "trigger_gate",
                        components: (
                            transform3d: (position: (-2.0, 1.5, 0.0)),
                            collider3d: (shape: "box", size: (0.5, 3.0, 4.0), layer: 1, trigger: true),
                        ),
                    ),
                    (
                        name: "low_beam",
                        components: (
                            transform3d: (position: (-6.0, 2.3, 0.0)),
                            collider3d: (shape: "box", size: (2.0, 0.6, 2.0), layer: 1),
                        ),
                    ),
                    (
                        name: "open_floor",
                        components: (
                            transform3d: (position: (0.0, -0.1, 0.0)),
                            walk_surface: (shape: "box", size: (6.0, 0.2, 4.0), material: "stone"),
                        ),
                    ),
                    (
                        name: "crouch_tunnel",
                        components: (
                            transform3d: (position: (0.0, -0.1, 4.0)),
                            walk_surface: (shape: "box", size: (4.0, 0.2, 4.0), ceiling_y: 1.2, material: "stone"),
                        ),
                    ),
                    (
                        name: "upper_catwalk",
                        components: (
                            transform3d: (position: (0.0, 2.9, 4.0)),
                            walk_surface: (shape: "box", size: (4.0, 0.2, 4.0), material: "wood"),
                        ),
                    ),
                ],
            )"#,
        ),
        ("toggle_ward.event.ron", "(payload: (active: (type: Bool)))"),
        (
            "ward_ctrl.behaviour.nybl",
            r#"components("collider3d")
pub fn on_toggle_ward(me, event) {
    me.collider3d.active = event.active
    return me
}
"#,
        ),
    ]);

    world.load_scene("hall").unwrap();
    let scene = world.scene().unwrap();
    let east_wall = world.find_descendant(scene, "east_wall").unwrap();
    let ice_ward = world.find_descendant(scene, "ice_ward").unwrap();
    let low_beam = world.find_descendant(scene, "low_beam").unwrap();
    let crouch_tunnel = world.find_descendant(scene, "crouch_tunnel").unwrap();

    // 1. Diagonal move into east_wall (face at x = 2.0) slides smoothly along Z!
    let slid = world.move_capsule((0.5, 0.0, -1.0), (3.0, 0.0, 2.0), 0.4, 1.7, 1);
    assert!(slid.hit_wall);
    assert!(!slid.hit_ceiling);
    assert_eq!(slid.blocker, Some(east_wall));
    assert!(
        slid.position.0 <= 2.0 - 0.4 + 0.02,
        "capsule should stop before east wall: {:?}",
        slid.position
    );
    assert!(
        slid.position.2 > 0.5,
        "capsule should slide smoothly along Z: {:?}",
        slid.position
    );

    // 2. Trigger does NOT block capsule movement.
    let pass_trigger = world.move_capsule((-1.0, 0.0, 0.0), (-2.0, 0.0, 0.0), 0.4, 1.7, 1);
    assert!(!pass_trigger.hit_wall && !pass_trigger.hit_ceiling);
    assert!(pass_trigger.blocker.is_none());
    assert!(approx(pass_trigger.position.0, -3.0, 1e-3));

    // 3. Dynamic collider (ice ward at z = -3.0..-4.0): blocked while active, passes when melted via Nybl handler.
    let blocked = world.move_capsule((0.0, 0.0, -1.5), (0.0, 0.0, -3.0), 0.4, 1.7, 1);
    assert!(blocked.hit_wall);
    assert_eq!(blocked.blocker, Some(ice_ward));
    assert!(blocked.position.2 > -3.0);

    world
        .send(
            "toggle_ward",
            mycelium_core::Target::Entity(ice_ward),
            &[("active", Value::Bool(false))],
        )
        .unwrap();
    world.step();
    let cleared = world.move_capsule((0.0, 0.0, -1.5), (0.0, 0.0, -3.0), 0.4, 1.7, 1);
    assert!(!cleared.hit_wall);
    assert!(cleared.blocker.is_none());
    assert!(approx(cleared.position.2, -4.5, 1e-3));

    // 4. Solid collider ceiling contact (low_beam bottom at y = 2.0).
    let head_bump = world.move_capsule((-6.0, 0.0, 0.0), (0.0, 1.0, 0.0), 0.35, 1.7, 1);
    assert!(head_bump.hit_ceiling);
    assert_eq!(head_bump.blocker, Some(low_beam));
    assert!(head_bump.position.1 <= 0.35, "got {:?}", head_bump.position);

    // 5. Crouch ceiling clearance (`ceiling_y = 1.2` over z in [2.0, 6.0]):
    // Standing height=1.7 is blocked from entering the tunnel.
    let standing = world.move_capsule((0.0, 0.0, 0.5), (0.0, 0.0, 3.0), 0.35, 1.7, 1);
    assert!(standing.hit_ceiling);
    assert_eq!(standing.blocker, Some(crouch_tunnel));
    assert!(
        standing.position.2 < 2.0,
        "standing capsule must not enter crouch tunnel: {:?}",
        standing.position
    );

    // Crouched height=1.0 passes cleanly underneath `ceiling_y = 1.2`!
    let crouched = world.move_capsule((0.0, 0.0, 0.5), (0.0, 0.0, 3.0), 0.35, 1.0, 1);
    assert!(!crouched.hit_ceiling && !crouched.hit_wall);
    assert!(crouched.blocker.is_none());
    assert!(approx(crouched.position.2, 3.5, 1e-3));

    // Jumping upward inside the crouch tunnel (height=1.0, ceiling_y=1.2) clamps foot to y=0.2.
    let crouch_jump = world.move_capsule((0.0, 0.0, 3.5), (0.0, 0.6, 0.0), 0.35, 1.0, 1);
    assert!(crouch_jump.hit_ceiling);
    assert_eq!(crouch_jump.blocker, Some(crouch_tunnel));
    assert!(approx(crouch_jump.position.1, 0.2, 1e-3));

    // Walking on upper_catwalk at y=3.0 above crouch_tunnel is NOT blocked by lower tunnel's ceiling_y=1.2.
    let upper_walk = world.move_capsule((0.0, 3.0, 1.0), (0.0, 0.0, 3.0), 0.35, 1.7, 1);
    assert!(!upper_walk.hit_ceiling);
    assert!(approx(upper_walk.position.2, 4.0, 1e-3));

    // Verify Nybl `move_capsule` struct return shape.
    let nybl_res = world
        .eval("move_capsule(vec3(0.0, 0.0, 0.5), vec3(0.0, 0.0, 3.0), 0.35, 1.7, 1)")
        .unwrap()
        .value;
    assert_eq!(nybl_res["hit_ceiling"], serde_json::json!(true));
    assert_eq!(nybl_res["blocker"], serde_json::json!(crouch_tunnel.0));
}

#[test]
fn overlap_sphere_returns_sorted_deduplicated_triggers_solids_and_surfaces() {
    let mut world = load_clean(&[(
        "blast.prefab.ron",
        r#"(
            children: [
                (
                    name: "solid_near",
                    components: (
                        transform3d: (position: (1.0, 0.0, 0.0)),
                        collider3d: (shape: "box", size: (1.0, 1.0, 1.0), layer: 1),
                    ),
                ),
                (
                    name: "trigger_near",
                    components: (
                        transform3d: (position: (-1.0, 0.0, 0.0)),
                        collider3d: (shape: "sphere", radius: 0.5, layer: 1, trigger: true),
                    ),
                ),
                (
                    name: "dual_entity",
                    components: (
                        transform3d: (position: (0.0, -0.5, 0.0)),
                        collider3d: (shape: "box", size: (2.0, 0.2, 2.0), layer: 1),
                        walk_surface: (shape: "box", size: (2.0, 0.2, 2.0), layer: 1),
                    ),
                ),
                (
                    name: "other_layer",
                    components: (
                        transform3d: (position: (0.0, 0.0, 1.0)),
                        collider3d: (shape: "sphere", radius: 0.5, layer: 4, trigger: true),
                    ),
                ),
                (
                    name: "far_box",
                    components: (
                        transform3d: (position: (10.0, 0.0, 0.0)),
                        collider3d: (shape: "box", size: (1.0, 1.0, 1.0), layer: 1),
                    ),
                ),
                (
                    name: "circle_surf",
                    components: (
                        transform3d: (position: (0.0, 0.0, 10.0)),
                        walk_surface: (shape: "circle", radius: 2.0, size: (4.0, 0.2, 4.0), layer: 2),
                    ),
                ),
            ],
        )"#,
    )]);

    world.load_scene("blast").unwrap();
    let scene = world.scene().unwrap();
    let solid_near = world.find_descendant(scene, "solid_near").unwrap();
    let trigger_near = world.find_descendant(scene, "trigger_near").unwrap();
    let dual_entity = world.find_descendant(scene, "dual_entity").unwrap();
    let other_layer = world.find_descendant(scene, "other_layer").unwrap();
    let circle_surf = world.find_descendant(scene, "circle_surf").unwrap();

    // Layer 1 query includes solid, trigger, and deduplicated dual entity in ascending ID order.
    let mut expected_l1 = vec![solid_near, trigger_near, dual_entity];
    expected_l1.sort();
    let found_l1 = world.overlap_sphere((0.0, 0.0, 0.0), 1.6, 1);
    assert_eq!(found_l1, expected_l1);

    // Mask <= 0 includes layer 4 as well.
    let mut expected_all = vec![solid_near, trigger_near, dual_entity, other_layer];
    expected_all.sort();
    let found_all = world.overlap_sphere((0.0, 0.0, 0.0), 1.6, 0);
    assert_eq!(found_all, expected_all);

    // Exact circle walk_surface check: corner of AABB at (1.9, 0.0, 11.9) has dist ~2.687 from (0, 10);
    // radius 0.5 -> 2.687 - 2.0 = 0.687 > 0.5 -> must NOT overlap!
    assert!(world.overlap_sphere((1.9, 0.0, 11.9), 0.5, 2).is_empty());
    // Closer at (1.5, 0.0, 11.5) -> dist ~2.121 -> 2.121 - 2.0 = 0.121 < 0.5 -> overlaps!
    assert_eq!(
        world.overlap_sphere((1.5, 0.0, 11.5), 0.5, 2),
        vec![circle_surf]
    );

    // Verify Nybl `overlap_sphere` returns matching integer entity id list.
    let nybl_ids = world
        .eval("overlap_sphere(vec3(0.0, 0.0, 0.0), 1.6, 1)")
        .unwrap()
        .value;
    let expected_json: Vec<serde_json::Value> =
        expected_l1.iter().map(|id| serde_json::json!(id.0)).collect();
    assert_eq!(nybl_ids, serde_json::Value::Array(expected_json));
}

#[test]
fn snapshot_restore_hot_reload_and_replication_invalidate_spatial_cache() {
    let mut files = source(&[(
        "gate.prefab.ron",
        r#"(
            name: "gate",
            components: (
                transform3d: (position: (0.0, 1.0, 5.0)),
                collider3d: (shape: "box", size: (2.0, 2.0, 2.0), active: true),
                walk_surface: (shape: "box", size: (4.0, 0.2, 4.0), offset: (0.0, -1.1, 0.0), material: "stone"),
            ),
        )"#,
    )]);

    let mut server = world_in(Role::Server, &files);
    let mut client = world_in(Role::Client, &files);
    let gate = server.spawn("gate", None).unwrap();

    // Populate server cache before snapshot.
    assert_eq!(
        server
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0)
            .entity,
        Some(gate)
    );
    let snap = server.snapshot();

    // Replicate initial state to client and verify client spatial cache matches.
    let Update::Snapshot(net_snap) = server.replicate() else {
        panic!("first replication must be a snapshot");
    };
    client.apply_snapshot(&net_snap).unwrap();
    assert_eq!(
        client
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0)
            .entity,
        Some(gate)
    );

    // Move gate away and deactivate its collider on server.
    server
        .set_field(gate, "transform3d", "position", Value::Vec3(0.0, 1.0, 20.0))
        .unwrap();
    server
        .set_field(gate, COLLIDER3D, "active", Value::Bool(false))
        .unwrap();
    server
        .set_field(gate, WALK_SURFACE, "active", Value::Bool(false))
        .unwrap();
    assert!(
        !server
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0)
            .hit
    );

    // Replicate delta to client and verify client spatial cache invalidated.
    let Update::Delta(net_delta) = server.replicate() else {
        panic!("second replication must be a delta");
    };
    client.apply_delta(&net_delta).unwrap();
    assert!(
        !client
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0)
            .hit
    );

    // Restore snapshot on server: gate is back at z=5 and active!
    server.restore(&snap).unwrap();
    let restored = server.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0);
    assert!(restored.hit);
    assert_eq!(restored.entity, Some(gate));
    assert!(approx(restored.distance, 4.0, 1e-4));

    // Hot-reload prefab changing gate position to z=8.0: cache invalidates automatically.
    files = files.with(
        "gate.prefab.ron",
        r#"(
            name: "gate",
            components: (
                transform3d: (position: (0.0, 1.0, 8.0)),
                collider3d: (shape: "box", size: (2.0, 2.0, 2.0), active: true),
                walk_surface: (shape: "box", size: (4.0, 0.2, 4.0), offset: (0.0, -1.1, 0.0), material: "stone"),
            ),
        )"#,
    );
    let report = server.reload(&files, &["gate.prefab.ron".to_string()]);
    assert!(report.failed.is_empty(), "reload failed: {:?}", report.failed);
    let reloaded = server.raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, 1.0), 10.0, 0);
    assert!(reloaded.hit);
    assert_eq!(reloaded.entity, Some(gate));
    assert!(approx(reloaded.distance, 7.0, 1e-4));
}

#[test]
fn broadphase_handles_200_colliders_and_surfaces_deterministically() {
    let mut world = load_clean(&[
        (
            "pillar.prefab.ron",
            r#"(
                components: (
                    transform3d: (),
                    collider3d: (shape: "box", size: (1.0, 3.0, 1.0), layer: 1),
                ),
            )"#,
        ),
        (
            "tile.prefab.ron",
            r#"(
                components: (
                    transform3d: (),
                    walk_surface: (shape: "box", size: (2.0, 0.2, 2.0), material: "stone", layer: 1),
                ),
            )"#,
        ),
    ]);

    let mut pillars: Vec<EntityId> = Vec::with_capacity(100);
    let mut tiles: Vec<EntityId> = Vec::with_capacity(100);
    for i in 0..100 {
        let row = (i / 10) as f64;
        let col = (i % 10) as f64;
        let x = col * 6.0;
        let z = row * 6.0;
        let floor_y = row * 0.2;

        let p = world.spawn("pillar", None).unwrap();
        world
            .set_field(
                p,
                "transform3d",
                "position",
                Value::Vec3(x, floor_y + 1.5, z),
            )
            .unwrap();
        pillars.push(p);

        let t = world.spawn("tile", None).unwrap();
        world
            .set_field(
                t,
                "transform3d",
                "position",
                Value::Vec3(x, floor_y - 0.1, z),
            )
            .unwrap();
        tiles.push(t);
    }

    // Query across all 100 tiles and pillars.
    for i in 0..100 {
        let row = (i / 10) as f64;
        let col = (i % 10) as f64;
        let x = col * 6.0;
        let z = row * 6.0;
        let floor_y = row * 0.2;

        let g = world.ground_height(x, floor_y + 0.5, z, 0.2, 0.5);
        assert!(g.supported);
        assert_eq!(g.entity, Some(tiles[i]));
        assert!(approx(g.y, floor_y, 1e-4));

        let hit = world.raycast3d((x - 2.0, floor_y + 1.5, z), (1.0, 0.0, 0.0), 3.0, 1);
        assert!(hit.hit);
        assert_eq!(hit.entity, Some(pillars[i]));
        assert!(approx(hit.distance, 1.5, 1e-4));

        let overlaps = world.overlap_sphere((x, floor_y + 1.5, z), 0.75, 1);
        assert!(overlaps.contains(&pillars[i]));

        let moved = world.move_capsule((x - 2.0, floor_y, z), (2.0, 0.0, 0.0), 0.3, 1.7, 1);
        assert!(moved.hit_wall);
        assert_eq!(moved.blocker, Some(pillars[i]));
    }
}

#[test]
fn ground_height_matches_raycast3d_on_pitched_box_and_ramp() {
    let pitch = 20.0_f64.to_radians();
    let mut world = load_clean(&[(
        "slope.prefab.ron",
        &format!(
            r#"(
                children: [
                    (name: "pitched_box", components: (
                        transform3d: (position: (0.0, 0.0, 0.0), rotation: ({pitch}, 0.0, 0.0)),
                        walk_surface: (shape: "box", size: (6.0, 0.2, 12.0)),
                    )),
                ],
            )"#
        ),
    )]);
    world.load_scene("slope").unwrap();

    for z in [-4.5_f64, -2.0, 0.0, 2.0, 4.5] {
        let ray = world.raycast3d((0.0, 10.0, z), (0.0, -1.0, 0.0), 20.0, 1);
        assert!(ray.hit, "ray should hit pitched box at z={z}");
        let ground = world.ground_height(0.0, 10.0, z, 0.1, 1.0);
        assert!(ground.supported, "ground_height should support z={z}");
        assert!(
            approx(ground.y, ray.point.1, 1e-4),
            "at z={z}: ground_height y={} != raycast3d y={}",
            ground.y,
            ray.point.1
        );
    }
}

#[test]
fn convex_collider3d_supports_faceted_shapes_slopes_transforms_and_validation() {
    // Faceted rock wedge:
    // - Bottom base: x in [-2.0, 2.0], y = 0.0, z in [-1.5, 1.5]
    // - Flat top cap: x in [-2.0, 0.5], y = 2.0, z in [-1.5, 1.5]
    // - Steep +X face slopes from (0.5, 2.0) down to (2.0, 0.0): rise=2.0, run=1.5 (~53.1 deg,
    //   normal = (0.8, 0.6, 0.0), so normal.y = 0.6 < 0.7 -> NOT a walkable floor!)
    let mut world = load_clean(&[(
        "rocks.prefab.ron",
        r#"(
            children: [
                (
                    name: "faceted_rock",
                    components: (
                        transform3d: (position: (0.0, 0.0, 0.0)),
                        collider3d: (
                            shape: "convex",
                            layer: 1,
                            points: [
                                (-2.0, 0.0, -1.5),
                                ( 2.0, 0.0, -1.5),
                                ( 2.0, 0.0,  1.5),
                                (-2.0, 0.0,  1.5),
                                (-2.0, 2.0, -1.5),
                                ( 0.5, 2.0, -1.5),
                                ( 0.5, 2.0,  1.5),
                                (-2.0, 2.0,  1.5),
                            ],
                        ),
                    ),
                ),
                (
                    name: "rotated_scaled_prism",
                    components: (
                        transform3d: (
                            position: (12.0, 0.0, 0.0),
                            rotation: (0.0, 1.5707963267948966, 0.0),
                            scale: (2.0, 1.5, 1.0),
                        ),
                        collider3d: (
                            shape: "convex",
                            offset: (0.0, 0.0, 0.0),
                            layer: 2,
                            points: [
                                (-1.0, 0.0, -1.0),
                                ( 1.0, 0.0, -1.0),
                                ( 0.0, 0.0,  1.0),
                                (-1.0, 2.0, -1.0),
                                ( 1.0, 2.0, -1.0),
                                ( 0.0, 2.0,  1.0),
                            ],
                        ),
                    ),
                ),
                (
                    name: "empty_convex_ignored",
                    components: (
                        transform3d: (position: (-10.0, 0.0, 0.0)),
                        collider3d: (shape: "convex", points: []),
                    ),
                ),
                (
                    name: "oversized_convex_ignored",
                    components: (
                        transform3d: (position: (-15.0, 0.0, 0.0)),
                        collider3d: (
                            shape: "convex",
                            points: [
                                (0.0, 0.0, 0.0), (1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0),
                                (1.0, 1.0, 0.0), (1.0, 0.0, 1.0), (0.0, 1.0, 1.0), (1.0, 1.0, 1.0),
                                (2.0, 0.0, 0.0), (0.0, 2.0, 0.0), (0.0, 0.0, 2.0), (2.0, 2.0, 0.0),
                                (2.0, 0.0, 2.0), (0.0, 2.0, 2.0), (2.0, 2.0, 2.0), (3.0, 0.0, 0.0),
                                (0.0, 3.0, 0.0),
                            ],
                        ),
                    ),
                ),
            ],
        )"#,
    )]);

    world.load_scene("rocks").unwrap();
    let scene = world.scene().unwrap();
    let rock = world.find_descendant(scene, "faceted_rock").unwrap();
    let prism = world.find_descendant(scene, "rotated_scaled_prism").unwrap();

    // 1. Falling onto the flat top cap (x = -0.8) lands solidly with `hit_floor == true`.
    let flat_land = world.move_capsule((-0.8, 2.5, 0.0), (0.0, -1.0, 0.0), 0.35, 1.7, 1);
    assert!(flat_land.hit_floor, "flat convex top must report hit_floor");
    assert_eq!(flat_land.blocker, Some(rock));
    assert!(
        approx(flat_land.position.1, 2.0, 0.02),
        "expected foot at y≈2.0, got {:?}",
        flat_land.position
    );

    // 2. Falling onto the steep +X sloped face (x = 1.45, where slope height is ~0.73 m)
    //    slides diagonally down and outward (+X) with `hit_floor == false`!
    let slope_slide = world.move_capsule((1.45, 1.35, 0.0), (0.0, -0.8, 0.0), 0.3, 1.7, 1);
    assert!(
        !slope_slide.hit_floor,
        "steep convex face (~53 deg) must NOT report hit_floor: {:?}",
        slope_slide
    );
    assert!(
        slope_slide.position.0 > 1.55,
        "capsule should slide outward (+X) down the steep rock face: {:?}",
        slope_slide.position
    );
    assert!(
        slope_slide.position.1 < 1.0,
        "capsule should continue descending along the steep slope: {:?}",
        slope_slide.position
    );

    // 3. Raycast against the sloped +X face hits the angled plane with normal ≈ (0.8, 0.6, 0.0).
    // At y = 1.0, the slope line x(y) = 2.0 - 0.75 * y gives x = 1.25 (sgl_physics GJK ray slop ~0.025).
    let slope_ray = world.raycast3d((5.0, 1.0, 0.0), (-1.0, 0.0, 0.0), 10.0, 1);
    assert!(slope_ray.hit);
    assert_eq!(slope_ray.entity, Some(rock));
    assert!(
        approx(slope_ray.point.0, 1.25, 0.04),
        "expected ray hit at x≈1.25, got {:?}",
        slope_ray.point
    );
    assert!(
        approx(slope_ray.normal.0, 0.8, 0.05) && approx(slope_ray.normal.1, 0.6, 0.05),
        "expected sloped normal ≈ (0.8, 0.6, 0.0), got {:?}",
        slope_ray.normal
    );

    // 4. Empty upper-right corner of the rock's AABB (x=1.8, y=1.8) does NOT overlap the hull!
    assert!(
        world.overlap_sphere((1.8, 1.8, 0.0), 0.15, 1).is_empty(),
        "empty corner outside faceted convex rock must not overlap"
    );
    // Inside/touching the rock at (0.0, 1.0, 0.0) DOES overlap.
    assert_eq!(world.overlap_sphere((0.0, 1.0, 0.0), 0.2, 1), vec![rock]);

    // 5. Rotated (+90 deg Y) & scaled (2, 1.5, 1) triangular prism at (12, 0, 0):
    // Local +Z apex (0, y, 1) rotates +90 deg Y -> (+1, y*1.5, 0) => world x = 13.0, y in [0, 3.0].
    let prism_ray = world.raycast3d((16.0, 2.5, 0.0), (-1.0, 0.0, 0.0), 10.0, 2);
    assert!(prism_ray.hit);
    assert_eq!(prism_ray.entity, Some(prism));
    assert!(
        approx(prism_ray.point.0, 13.0, 0.05),
        "expected rotated+scaled prism apex at x≈13.0, got {:?}",
        prism_ray.point
    );
    // Above scaled height 3.0 (y = 3.5) misses.
    assert!(!world.raycast3d((16.0, 3.5, 0.0), (-1.0, 0.0, 0.0), 10.0, 2).hit);

    // 6. Invalid empty and >16-vertex convex colliders are safely skipped without panicking.
    assert!(!world.raycast3d((-10.0, 5.0, 0.0), (0.0, -1.0, 0.0), 10.0, 0).hit);
    assert!(!world.raycast3d((-15.0, 5.0, 0.0), (0.0, -1.0, 0.0), 10.0, 0).hit);

    // 7. Verify Nybl `move_capsule` exposes `hit_floor` cleanly.
    let nybl_land = world
        .eval("move_capsule(vec3(-0.8, 2.5, 0.0), vec3(0.0, -1.0, 0.0), 0.35, 1.7, 1)")
        .unwrap()
        .value;
    assert_eq!(nybl_land["hit_floor"], serde_json::json!(true));
    assert_eq!(nybl_land["blocker"], serde_json::json!(rock.0));

    let nybl_slide = world
        .eval("move_capsule(vec3(1.45, 1.35, 0.0), vec3(0.0, -0.8, 0.0), 0.3, 1.7, 1)")
        .unwrap()
        .value;
    assert_eq!(nybl_slide["hit_floor"], serde_json::json!(false));
}
