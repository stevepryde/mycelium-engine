//! 3D spatial queries and collision helpers (issue #14):
//! `collider3d`, `walk_surface`, `raycast3d`, `ground_height`, `move_capsule`, `overlap_sphere`.

mod common;

use common::{load_clean, source, world_in};
use mycelium_core::{COLLIDER3D, EntityId, Role, Update, Value, WALK_SURFACE, World};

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
    assert!(
        !world
            .raycast3d((0.0, 1.0, 0.0), (0.0, 0.0, -1.0), 10.0, 1)
            .hit
    );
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
    assert!(
        !world
            .raycast3d((21.9, 2.0, 1.9), (0.0, -1.0, 0.0), 10.0, 8)
            .hit
    );

    // Toggling `collider3d.active = false` disables collision immediately.
    world
        .set_field(box_wall, COLLIDER3D, "active", Value::Bool(false))
        .unwrap();
    assert!(
        !world
            .raycast3d((0.0, 1.0, 0.0), (1.0, 0.0, 0.0), 10.0, 1)
            .hit
    );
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
    let expected_json: Vec<serde_json::Value> = expected_l1
        .iter()
        .map(|id| serde_json::json!(id.0))
        .collect();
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
    assert!(
        report.failed.is_empty(),
        "reload failed: {:?}",
        report.failed
    );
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
    let prism = world
        .find_descendant(scene, "rotated_scaled_prism")
        .unwrap();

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
    assert!(
        !world
            .raycast3d((16.0, 3.5, 0.0), (-1.0, 0.0, 0.0), 10.0, 2)
            .hit
    );

    // 6. Invalid empty and >16-vertex convex colliders are safely skipped without panicking.
    assert!(
        !world
            .raycast3d((-10.0, 5.0, 0.0), (0.0, -1.0, 0.0), 10.0, 0)
            .hit
    );
    assert!(
        !world
            .raycast3d((-15.0, 5.0, 0.0), (0.0, -1.0, 0.0), 10.0, 0)
            .hit
    );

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

// ---------------------------------------------------------------------------
// Mesh colliders: `collider3d(shape: "mesh")` against a `.glb`'s triangles.
// ---------------------------------------------------------------------------

/// A `.glb` holding one triangle mesh (`positions`, `indices`) on a child
/// node under a parent node, with `parent` and `child` the two nodes' glTF
/// transform properties (`translation`, `rotation`, `scale`) as JSON.
fn glb(
    positions: &[[f32; 3]],
    indices: &[u32],
    parent: serde_json::Value,
    child: serde_json::Value,
) -> Vec<u8> {
    let mut bin: Vec<u8> = Vec::new();
    for p in positions {
        for c in p {
            bin.extend(c.to_le_bytes());
        }
    }
    let position_bytes = bin.len();
    for i in indices {
        bin.extend(i.to_le_bytes());
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in positions {
        for axis in 0..3 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    let mut parent = parent;
    parent["children"] = serde_json::json!([1]);
    let mut child = child;
    child["mesh"] = serde_json::json!(0);
    let json = serde_json::json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [parent, child],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": position_bytes},
            {"buffer": 0, "byteOffset": position_bytes, "byteLength": indices.len() * 4},
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3", "min": min, "max": max},
            {"bufferView": 1, "componentType": 5125, "count": indices.len(), "type": "SCALAR"},
        ],
    });
    let mut json = serde_json::to_vec(&json).unwrap();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend(b"glTF");
    out.extend(2u32.to_le_bytes());
    out.extend(u32::try_from(total).unwrap().to_le_bytes());
    out.extend(u32::try_from(json.len()).unwrap().to_le_bytes());
    out.extend(b"JSON");
    out.extend(&json);
    out.extend(u32::try_from(bin.len()).unwrap().to_le_bytes());
    out.extend(b"BIN\0");
    out.extend(&bin);
    out
}

/// Triangles for `glb`: quads cut into two triangles each.
#[derive(Default)]
struct Sheets {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
}

impl Sheets {
    /// A grid of `cells` quads from `origin` along `u` and `v`, each that
    /// long, alternating diagonals, with every inner vertex moved within
    /// its plane by up to a fifth of a cell (from a fixed sequence), so
    /// triangles of many shapes meet at the seams as an exporter leaves
    /// them.
    fn sheet(&mut self, origin: [f32; 3], u: [f32; 3], v: [f32; 3], cells: (u32, u32)) {
        let base = u32::try_from(self.positions.len()).unwrap();
        let mut wobble = 0.37f32;
        for j in 0..=cells.1 {
            for i in 0..=cells.0 {
                let inner = i > 0 && j > 0 && i < cells.0 && j < cells.1;
                let (du, dv) = if inner {
                    wobble = (wobble * 7.13 + 0.31).fract();
                    let a = wobble - 0.5;
                    wobble = (wobble * 5.71 + 0.17).fract();
                    (a * 0.4, (wobble - 0.5) * 0.4)
                } else {
                    (0.0, 0.0)
                };
                let (fi, fj) = (i as f32 + du, j as f32 + dv);
                self.positions.push(std::array::from_fn(|axis| {
                    origin[axis] + u[axis] * fi + v[axis] * fj
                }));
            }
        }
        let row = cells.0 + 1;
        for j in 0..cells.1 {
            for i in 0..cells.0 {
                let a = base + j * row + i;
                let quad = [a, a + 1, a + row + 1, a + row];
                if (i + j) % 2 == 0 {
                    self.indices
                        .extend([quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
                } else {
                    self.indices
                        .extend([quad[0], quad[1], quad[3], quad[1], quad[2], quad[3]]);
                }
            }
        }
    }
}

/// The level model, in its own space: under a parent node moved (0.5,
/// `raise`, 0) and a child node scaled (2, 1, 2), a floor at y = 0 over x
/// and z in [-3, 3], a wall at x = 2.5 and a tunnel roof 1.3 above the
/// floor over x in [-3, -1]. glTF places a node by its parent's transform
/// times its own, so in the world (the level's entity at the origin,
/// `raise` 0.5): the floor at y = 0.5 over x in [-5.5, 6.5] and z in [-6,
/// 6], the wall at x = 5.5, the roof at y = 1.8 over x in [-5.5, -1.5].
fn level_glb(raise: f32) -> Vec<u8> {
    let mut mesh = Sheets::default();
    mesh.sheet(
        [-3.0, 0.0, -3.0],
        [0.25, 0.0, 0.0],
        [0.0, 0.0, 0.25],
        (24, 24),
    );
    mesh.sheet([2.5, 0.0, -3.0], [0.0, 0.0, 0.5], [0.0, 0.5, 0.0], (12, 6));
    mesh.sheet([-3.0, 1.3, -3.0], [0.0, 0.0, 0.5], [0.5, 0.0, 0.0], (12, 4));
    glb(
        &mesh.positions,
        &mesh.indices,
        serde_json::json!({"translation": [0.5, raise, 0.0]}),
        serde_json::json!({"scale": [2.0, 1.0, 2.0]}),
    )
}

/// tan 25 degrees: the ramp's slope.
const RAMP_SLOPE: f64 = 0.466_307_658_154_998_8;

/// A ramp rising 25 degrees along +x from x = 0 to 4, z in [-1, 1], with no
/// node transform.
fn ramp_glb() -> Vec<u8> {
    let mut mesh = Sheets::default();
    let rise = RAMP_SLOPE as f32 * 0.5;
    mesh.sheet([0.0, 0.0, -1.0], [0.5, rise, 0.0], [0.0, 0.0, 0.5], (8, 4));
    glb(
        &mesh.positions,
        &mesh.indices,
        serde_json::json!({}),
        serde_json::json!({}),
    )
}

fn mesh_files() -> mycelium_core::MemorySource {
    source(&[(
        "scene.prefab.ron",
        r#"(
            children: [
                (
                    name: "level",
                    components: (
                        transform3d: (),
                        collider3d: (shape: "mesh", model: "models/level.glb", material: "wood"),
                    ),
                ),
                (
                    name: "ramp",
                    components: (
                        transform3d: (position: (0.0, 0.5, 10.0), rotation: (0.0, 3.141592653589793, 0.0)),
                        mesh3d: (model: "models/ramp.glb"),
                        collider3d: (shape: "mesh", layer: 4),
                    ),
                ),
                (
                    name: "crate",
                    components: (
                        transform3d: (position: (2.0, 1.0, -4.0)),
                        collider3d: (shape: "box", size: (1.0, 1.0, 1.0)),
                    ),
                ),
            ],
        )"#,
    )])
    .with("models/level.glb", level_glb(0.5))
    .with("models/ramp.glb", ramp_glb())
}

/// Defect: a mesh collider's model is not read, read in the wrong place
/// (node transforms composed in the wrong order, the entity's transform not
/// applied), or its triangles do not back the four queries as the
/// primitive colliders do. Oracle: the geometry the two models describe
/// (`level_glb`, `ramp_glb`) placed by glTF's node rule (parent times
/// child) and the entities' transforms, and the motions asked for.
#[test]
fn mesh_collider3d_backs_every_spatial_query_with_a_glb_s_triangles() {
    let files = mesh_files();
    let mut world = World::new(1);
    world.load_project(&files);
    assert_eq!(world.drain_diagnostics(), []);
    // The scene loads after the project, as a game loads its regions.
    world.load_scene("scene").unwrap();
    let scene = world.scene().unwrap();
    let level = world.find_descendant(scene, "level").unwrap();
    let ramp = world.find_descendant(scene, "ramp").unwrap();
    let crate_box = world.find_descendant(scene, "crate").unwrap();

    // ground_height: the floor's own height and normal, the level's material.
    let ground = world.ground_height(1.3, 0.5, 0.7, 0.3, 0.5);
    assert!(ground.supported);
    assert!(approx(ground.y, 0.5, 1e-5), "{ground:?}");
    assert!(approx(ground.normal.1, 1.0, 1e-5));
    assert_eq!(ground.entity, Some(level));
    assert_eq!(ground.material, "wood");
    assert_eq!(ground.ceiling_y, 0.0, "nothing over the open floor");
    // Under the tunnel's roof, the roof is the ceiling.
    let under_roof = world.ground_height(-4.0, 0.5, 0.3, 0.3, 0.5);
    assert!(approx(under_roof.y, 0.5, 1e-5));
    assert!(approx(under_roof.ceiling_y, 1.8, 1e-4), "{under_roof:?}");
    // Reaching only 0.5 up from below the floor finds nothing above it.
    assert!(!world.ground_height(1.3, -0.2, 0.7, 0.0, 0.5).supported);
    assert!(!world.ground_height(50.0, 0.5, 50.0, 0.3, 0.5).supported);
    // The ramp, turned half a turn about y: it rises toward -x in the world.
    let on_ramp = world.ground_height(-2.0, 2.0, 10.3, 0.0, 0.5);
    assert!(on_ramp.supported);
    assert_eq!(on_ramp.entity, Some(ramp));
    assert!(
        approx(on_ramp.y, 0.5 + 2.0 * RAMP_SLOPE, 1e-4),
        "{on_ramp:?}"
    );
    let cos25 = 1.0 / (1.0 + RAMP_SLOPE * RAMP_SLOPE).sqrt();
    assert!(approx(on_ramp.normal.1, cos25, 1e-4));
    assert!(on_ramp.normal.0 > 0.0, "the ramp faces +x: {on_ramp:?}");
    // Just off the ramp's footprint, its rim within the radius still holds.
    let rim = world.ground_height(-2.0, 2.0, 11.2, 0.3, 0.5);
    assert!(rim.supported && rim.entity == Some(ramp));

    // move_capsule: with its feet exactly on the floor's height, as a game
    // snaps them, a capsule walks across the floor's seams in every
    // direction, all of the way, at that height.
    for k in 0..32 {
        let turn = std::f64::consts::TAU * f64::from(k) / 32.0;
        let from = (
            0.5 + 0.1 * f64::from(k % 5),
            0.5,
            1.0 - 0.1 * f64::from(k % 7),
        );
        let delta = (0.6 * turn.cos(), 0.0, 0.6 * turn.sin());
        let moved = world.move_capsule(from, delta, 0.26, 1.65, 1);
        assert!(
            !moved.hit_wall && !moved.hit_ceiling,
            "heading {k} caught: {moved:?}"
        );
        let to = (from.0 + delta.0, from.1, from.2 + delta.2);
        assert!(
            approx(moved.position.0, to.0, 1e-4)
                && approx(moved.position.1, to.1, 1e-4)
                && approx(moved.position.2, to.2, 1e-4),
            "heading {k}: {moved:?}, asked to reach {to:?}"
        );
    }
    // The wall stops a capsule a radius and the skin short of it, keeping
    // the run along it.
    let walled = world.move_capsule((3.5, 0.5, 0.0), (3.0, 0.0, 1.0), 0.35, 1.65, 1);
    assert!(walled.hit_wall);
    assert_eq!(walled.blocker, Some(level));
    assert!(approx(walled.position.0 + 0.35, 5.5, 0.01), "{walled:?}");
    assert!(approx(walled.position.2, 1.0, 1e-3), "{walled:?}");
    // A box collider on the floor still blocks: both worlds are asked.
    let crated = world.move_capsule((0.0, 0.5, -4.0), (3.0, 0.0, 0.0), 0.35, 1.65, 1);
    assert!(crated.hit_wall);
    assert_eq!(crated.blocker, Some(crate_box));
    // The tunnel's roof stops a standing capsule at its mouth and lets a
    // crouched one through.
    let standing = world.move_capsule((-0.5, 0.5, 0.0), (-3.0, 0.0, 0.0), 0.35, 1.65, 1);
    assert!(standing.hit_wall || standing.hit_ceiling, "{standing:?}");
    assert!(
        standing.position.0 > -1.5 + 0.3,
        "walked under the roof: {standing:?}"
    );
    let crouched = world.move_capsule((-0.5, 0.5, 0.0), (-3.0, 0.0, 0.0), 0.35, 0.95, 1);
    assert!(!crouched.hit_wall && !crouched.hit_ceiling, "{crouched:?}");
    assert!(approx(crouched.position.0, -3.5, 1e-4));
    // A crouched capsule rising under the roof bumps its head on it.
    let bump = world.move_capsule((-4.0, 0.5, 0.0), (0.0, 1.0, 0.0), 0.35, 0.95, 1);
    assert!(bump.hit_ceiling, "{bump:?}");
    assert!(
        bump.position.1 + 0.95 <= 1.8 && bump.position.1 + 0.95 > 1.79,
        "{bump:?}"
    );
    // A walk up the ramp follows its slope.
    let foot = 0.5 + 0.3 * RAMP_SLOPE;
    let climb = world.move_capsule((-0.3, foot, 10.0), (-2.0, 0.0, 0.0), 0.26, 1.65, 4);
    assert!(climb.hit_floor && !climb.hit_wall, "{climb:?}");
    assert!(approx(climb.position.0, -2.3, 0.02), "{climb:?}");
    assert!(
        approx(climb.position.1, 0.5 + 2.3 * RAMP_SLOPE, 0.02),
        "{climb:?}"
    );
    // The ramp is on layer 4 only.
    let missed = world.move_capsule((-0.3, foot, 10.0), (-2.0, 0.0, 0.0), 0.26, 1.65, 1);
    assert!(approx(missed.position.0, -2.3, 1e-4) && approx(missed.position.1, foot, 1e-4));

    // raycast3d meets the wall and the floor where they are.
    let hit = world.raycast3d((0.0, 1.5, 0.0), (1.0, 0.0, 0.0), 10.0, 1);
    assert!(hit.hit && hit.entity == Some(level));
    assert!(
        approx(hit.distance, 5.5, 1e-4) && approx(hit.normal.0, -1.0, 1e-4),
        "{hit:?}"
    );
    let down = world.raycast3d((1.0, 3.0, 1.0), (0.0, -1.0, 0.0), 10.0, 0);
    assert!(
        approx(down.distance, 2.5, 1e-4) && approx(down.normal.1, 1.0, 1e-4),
        "{down:?}"
    );
    assert!(
        !world
            .raycast3d((-2.0, 3.0, 10.0), (0.0, -1.0, 0.0), 10.0, 1)
            .hit
    );
    assert_eq!(
        world
            .raycast3d((-2.0, 3.0, 10.0), (0.0, -1.0, 0.0), 10.0, 4)
            .entity,
        Some(ramp)
    );

    // overlap_sphere finds the mesh it touches.
    assert!(
        world
            .overlap_sphere((1.0, 0.6, 1.0), 0.3, 0)
            .contains(&level)
    );
    assert!(
        !world
            .overlap_sphere((1.0, 1.5, 1.0), 0.3, 0)
            .contains(&level)
    );

    // Inactive, the mesh is gone; moved, its triangles move with it.
    world
        .set_field(level, COLLIDER3D, "active", Value::Bool(false))
        .unwrap();
    assert!(!world.ground_height(1.3, 0.5, 0.7, 0.3, 0.5).supported);
    assert!(
        !world
            .raycast3d((0.0, 1.5, 0.0), (1.0, 0.0, 0.0), 10.0, 1)
            .hit
    );
    world
        .set_field(level, COLLIDER3D, "active", Value::Bool(true))
        .unwrap();
    world
        .set_field(level, "transform3d", "position", Value::Vec3(0.0, 1.0, 0.0))
        .unwrap();
    assert!(approx(
        world.ground_height(1.3, 1.5, 0.7, 0.3, 0.5).y,
        1.5,
        1e-5
    ));
}

/// Defect: a changed model keeps its old triangles after a reload, or a
/// model that cannot be read fails silently. Oracle: the files: the level
/// raised to 1.0 in its model is ground at 1.0 after the reload names it;
/// a prefab naming a missing model reports that model's path.
#[test]
fn mesh_collider3d_reloads_its_model_and_reports_one_it_cannot_read() {
    let files = mesh_files();
    let mut world = World::new(1);
    world.load_project(&files);
    world.load_scene("scene").unwrap();
    assert!(approx(
        world.ground_height(1.3, 0.5, 0.7, 0.3, 0.5).y,
        0.5,
        1e-5
    ));
    let files = files.with("models/level.glb", level_glb(1.0));
    world.reload(&files, &["models/level.glb".to_string()]);
    let raised = world.ground_height(1.3, 1.0, 0.7, 0.3, 0.5);
    assert!(approx(raised.y, 1.0, 1e-5), "{raised:?}");

    let files = files.with(
        "rock.prefab.ron",
        r#"(components: (transform3d: (), collider3d: (shape: "mesh", model: "models/rock.glb")))"#,
    );
    let mut world = World::new(1);
    world.load_project(&files);
    let reports = world.drain_diagnostics();
    assert!(
        reports
            .iter()
            .any(|report| report.file == "models/rock.glb"),
        "{reports:?}"
    );
}

#[test]
fn move_capsule_step_up_climbs_mesh_stairs_and_stops_at_wall() {
    let mut mesh = Sheets::default();
    // Base floor at y = 0 over x in [-2, 1], z in [-2, 2].
    mesh.sheet([-2.0, 0.0, -2.0], [0.5, 0.0, 0.0], [0.0, 0.0, 0.5], (6, 8));
    // Step 1: riser at x = 1.0 (y in [0, 0.25]), tread at y = 0.25 (x in [1, 2.5]).
    mesh.sheet([1.0, 0.0, -2.0], [0.0, 0.0, 0.5], [0.0, 0.25, 0.0], (8, 1));
    mesh.sheet([1.0, 0.25, -2.0], [0.5, 0.0, 0.0], [0.0, 0.0, 0.5], (3, 8));
    // Step 2: riser at x = 2.5 (y in [0.25, 0.50]), tread at y = 0.50 (x in [2.5, 4.5]).
    mesh.sheet([2.5, 0.25, -2.0], [0.0, 0.0, 0.5], [0.0, 0.25, 0.0], (8, 1));
    mesh.sheet([2.5, 0.50, -2.0], [0.5, 0.0, 0.0], [0.0, 0.0, 0.5], (4, 8));
    // Tall wall at x = 4.5 (y in [0.5, 2.5]): must block even with step_up = 0.42.
    mesh.sheet([4.5, 0.5, -2.0], [0.0, 0.0, 0.5], [0.0, 0.5, 0.0], (8, 4));
    let stairs_glb = glb(
        &mesh.positions,
        &mesh.indices,
        serde_json::json!({}),
        serde_json::json!({}),
    );

    let files = source(&[
        (
            "stairs.prefab.ron",
            r#"(
                children: [
                    (
                        name: "stairs",
                        components: (
                            transform3d: (),
                            collider3d: (shape: "mesh", model: "models/stairs.glb", material: "stone"),
                        ),
                    ),
                ],
            )"#,
        ),
        (
            "step_up.test.nybl",
            r#"pub fn test_nybl_6_arg_move_capsule_climbs_mesh_stairs() {
    load_scene("stairs")
    let p = vec3(0.5, 0.0, 0.0)
    for i in range(40) {
        let r = move_capsule(p, vec3(0.08, 0.0, 0.0), 0.26, 1.65, 1, 0.42)
        p = r.position
    }
    assert(p.x > 3.2)
    assert(p.y > 0.48 && p.y < 0.55)
}
"#,
        ),
    ])
    .with("models/stairs.glb", stairs_glb);

    let mut world = World::new(1);
    world.load_project(&files);
    assert_eq!(world.drain_diagnostics(), []);
    world.load_scene("stairs").unwrap();

    // Without step_up (0.0), walking into the 0.25m riser stops before x = 1.0 - radius.
    let mut blocked_pos = (0.5, 0.0, 0.0);
    let mut hit_riser = false;
    for _ in 0..20 {
        let r = world.move_capsule(blocked_pos, (0.08, 0.0, 0.0), 0.26, 1.65, 1);
        blocked_pos = r.position;
        if r.hit_wall {
            hit_riser = true;
        }
    }
    assert!(hit_riser, "zero step_up should block on riser");
    assert!(
        blocked_pos.0 < 0.80 && approx(blocked_pos.1, 0.0, 1e-3),
        "blocked_pos={blocked_pos:?}"
    );

    // With step_up = 0.42, capsule climbs both 0.25m steps and stops at the 2.0m wall at x = 4.5.
    let mut climb_pos = (0.5, 0.0, 0.0);
    let mut hit_tall_wall = false;
    for _ in 0..80 {
        let r = world.move_capsule_with_step_up(climb_pos, (0.08, 0.0, 0.0), 0.26, 1.65, 1, 0.42);
        climb_pos = r.position;
        if climb_pos.0 > 4.0 && r.hit_wall {
            hit_tall_wall = true;
        }
    }
    assert!(
        approx(climb_pos.1, 0.50, 0.02) && climb_pos.0 > 4.1 && climb_pos.0 < 4.30,
        "climb_pos={climb_pos:?}"
    );
    assert!(hit_tall_wall, "tall wall at x = 4.5 must still block");

    // Verify Nybl 6-arg call works end-to-end.
    let report = mycelium_core::run_tests(&files, None);
    assert_eq!(report.problems, []);
    assert_eq!(report.content, []);
    assert_eq!(report.tests.len(), 1);
    assert_eq!(report.tests[0].failure, None, "{report:?}");
}
