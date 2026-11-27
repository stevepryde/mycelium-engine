//! Scene graph (issue #15) and native 3D math host intrinsics (issue #17).

mod common;

use common::{int, load_clean, replicated, source, world_in};
use mycelium_core::{EntityId, Role, Target, Update, Value, World};

#[test]
fn child_named_and_find_descendant_survive_child_reordering() {
    let prefab_a = r#"(
        name: "rig",
        children: [
            (name: "head"),
            (name: "torso", children: [
                (name: "left_arm", children: [(name: "hand")]),
                (name: "right_arm", children: [(name: "hand"), (name: "sword")]),
            ]),
        ],
    )"#;
    let prefab_b = r#"(
        name: "rig",
        children: [
            (name: "torso", children: [
                (name: "right_arm", children: [(name: "sword"), (name: "hand")]),
                (name: "left_arm", children: [(name: "hand")]),
            ]),
            (name: "head"),
        ],
    )"#;

    for prefab in [prefab_a, prefab_b] {
        let mut world = load_clean(&[("rig.prefab.ron", prefab)]);
        let rig = world.spawn("rig", None).unwrap();
        assert_eq!(world.entity_name(rig), "rig");

        let head = world.child_named(rig, "head").expect("head");
        let torso = world.child_named(rig, "torso").expect("torso");
        assert_eq!(world.entity_name(head), "head");
        assert_eq!(world.entity_name(torso), "torso");
        assert_eq!(world.child_named(rig, "sword"), None);

        let sword = world.find_descendant(rig, "sword").expect("sword");
        assert_eq!(world.entity_name(sword), "sword");
        // Excludes root itself.
        assert_eq!(world.find_descendant(rig, "rig"), None);

        // Nybl host calls match Rust lookups.
        let via_nybl = world
            .eval(&format!(
                r#"[
                    entity_name({rig}),
                    child_named({rig}, "head"),
                    child_named({rig}, "missing"),
                    find_descendant({rig}, "sword"),
                    find_descendant({rig}, "rig")
                ]"#
            ))
            .unwrap()
            .value;
        assert_eq!(
            via_nybl,
            serde_json::json!(["rig", head.0, null, sword.0, null])
        );

        // Removing an entity hides it from child_named and find_descendant immediately.
        assert!(world.remove(sword));
        assert_eq!(world.find_descendant(rig, "sword"), None);
        assert_eq!(world.entity_name(sword), "");
    }
}

#[test]
fn dirty_flagged_world_position_and_rotation_update_when_parent_moves() {
    let quarter = std::f64::consts::FRAC_PI_2;
    let mut world = load_clean(&[
        ("spin.event.ron", "()"),
        (
            "spinner.behaviour.nybl",
            r#"components("transform3d")
pub fn on_spin(me, event) {
    me.transform3d.position = vec3(10.0, 0.0, 0.0)
    me.transform3d.rotation = vec3(0.0, 1.5707963267948966, 0.0)
    return me
}
"#,
        ),
        (
            "rig3d.prefab.ron",
            r#"(
                name: "root_rig",
                components: (transform3d: (position: (1.0, 2.0, 3.0))),
                behaviours: ["spinner"],
                children: [
                    (
                        name: "mid",
                        components: (transform3d: (position: (2.0, 0.0, 0.0))),
                        children: [
                            (
                                name: "tip",
                                components: (transform3d: (position: (0.0, 0.0, 4.0), rotation: (0.0, 0.5, 0.0))),
                            ),
                        ],
                    ),
                ],
            )"#,
        ),
        (
            "rig2d.prefab.ron",
            r#"(
                name: "root_2d",
                components: (transform: (position: (10.0, 20.0), rotation: 1.5707963267948966)),
                children: [
                    (
                        name: "child_2d",
                        components: (transform: (position: (5.0, 0.0), rotation: 0.25)),
                    ),
                ],
            )"#,
        ),
    ]);

    let rig = world.spawn("rig3d", None).unwrap();
    let tip = world.find_descendant(rig, "tip").unwrap();

    // Populate the cache first.
    let (px, py, pz) = world.world_position(tip);
    assert!((px - 3.0).abs() < 1e-5 && (py - 2.0).abs() < 1e-5 && (pz - 7.0).abs() < 1e-5);
    let (rx, ry, rz) = world.world_rotation(tip);
    assert!(rx.abs() < 1e-5 && (ry - 0.5).abs() < 1e-5 && rz.abs() < 1e-5);

    // Move and rotate parent via Nybl handler; cache must invalidate descendants.
    world.send("spin", Target::Entity(rig), &[]).unwrap();
    world.step();

    // Local tip offset relative to rig is (2, 0, 4). Rotating +90 deg around Y maps
    // (x, y, z) -> (z, y, -x) = (4, 0, -2), plus parent translation (10, 0, 0) = (14, 0, -2).
    let (px, py, pz) = world.world_position(tip);
    assert!(
        (px - 14.0).abs() < 1e-4 && py.abs() < 1e-4 && (pz + 2.0).abs() < 1e-4,
        "unexpected tip world_position: ({px}, {py}, {pz})"
    );
    // Intrinsic XYZ Euler canonicalizes the middle (Y) angle to [-pi/2, pi/2]:
    // (0, pi/2 + 0.5, 0) == (pi, pi/2 - 0.5, pi). Verify exact rotation equivalence,
    // and also verify a direct in-range angle below.
    let (rx, ry, rz) = world.world_rotation(tip);
    assert!(
        (ry - (quarter - 0.5)).abs() < 1e-4
            && (rx.abs() - std::f64::consts::PI).abs() < 1e-4
            && (rz.abs() - std::f64::consts::PI).abs() < 1e-4,
        "unexpected tip world_rotation: ({rx}, {ry}, {rz})"
    );

    // Direct in-range parent + child rotation: 0.3 + 0.5 = 0.8 rad around Y.
    world
        .set_field(rig, "transform3d", "rotation", Value::Vec3(0.0, 0.3, 0.0))
        .unwrap();
    let (rx, ry, rz) = world.world_rotation(tip);
    assert!(
        rx.abs() < 1e-4 && (ry - 0.8).abs() < 1e-4 && rz.abs() < 1e-4,
        "unexpected tip world_rotation after parent update: ({rx}, {ry}, {rz})"
    );

    // Verify via Nybl host calls as well.
    let pos_json = world.eval(&format!("world_position({tip})")).unwrap().value;
    assert!(pos_json["x"].as_f64().unwrap().is_finite());
    let rot_json = world.eval(&format!("world_rotation({tip})")).unwrap().value;
    assert!((rot_json["y"].as_f64().unwrap() - 0.8).abs() < 1e-4);

    // 2D hierarchy check: parent at (10, 20) rotated +90 deg maps child (5, 0) to (10, 25).
    let rig2d = world.spawn("rig2d", None).unwrap();
    let child2d = world.child_named(rig2d, "child_2d").unwrap();
    let (x2, y2, z2) = world.world_position(child2d);
    assert!((x2 - 10.0).abs() < 1e-4 && (y2 - 25.0).abs() < 1e-4 && z2 == 0.0);
    let (rx2, ry2, rz2) = world.world_rotation(child2d);
    assert!(rx2 == 0.0 && ry2 == 0.0 && (rz2 - (quarter + 0.25)).abs() < 1e-4);

    // Mutate parent via Rust `set_field` and confirm cache invalidation.
    world
        .set_field(rig2d, "transform", "position", Value::Vec2(100.0, 200.0))
        .unwrap();
    let (x2, y2, _) = world.world_position(child2d);
    assert!((x2 - 100.0).abs() < 1e-4 && (y2 - 205.0).abs() < 1e-4);
}

#[test]
fn hierarchical_enabled_and_visible_pause_descendants_and_respect_ask_rules() {
    let mut world = load_clean(&[
        (
            "stats.component.ron",
            "(fields: (ticks: (type: Int), timers: (type: Int), removed: (type: Int)))",
        ),
        ("check.ask.ron", "(answer: (type: Bool, default: false))"),
        (
            "worker.behaviour.nybl",
            r#"components("stats")
pub fn on_tick(me, event) {
    me.stats.ticks += 1
    return me
}
pub fn on_timer(me, event) {
    me.stats.timers += 1
    return me
}
pub fn on_removed(me, event) {
    set(root(), "stats", "removed", get(root(), "stats").removed + 1)
    return me
}
pub fn answer_check(me, params) {
    return is_visible(me.id) && is_enabled(me.id)
}
"#,
        ),
        (
            "bad_answer.behaviour.nybl",
            r#"pub fn answer_check(me, params) {
    set_visible(me.id, false)
    return true
}
"#,
        ),
        (
            "group.prefab.ron",
            r#"(
                name: "group",
                children: [
                    (
                        name: "child",
                        components: (
                            stats: (),
                            transform: (position: (0.0, 0.0)),
                            motion: (velocity: (60.0, 0.0)),
                            timer: (interval: 0.01, repeat: true, running: true),
                            animation3d: (clip: "walk", speed: 1.0),
                        ),
                        behaviours: ["worker"],
                    ),
                ],
            )"#,
        ),
        (
            "bad_asker.prefab.ron",
            r#"(behaviours: ["bad_answer"])"#,
        ),
    ]);
    world.insert_component(world.root(), "stats").unwrap();

    let group = world.spawn("group", None).unwrap();
    let child = world.child_named(group, "child").unwrap();

    assert!(world.is_visible(child) && world.effective_visible(child));
    assert!(world.is_enabled(child) && world.effective_enabled(child));

    // Disable parent via Nybl script `set_enabled`.
    world
        .eval(&format!("set_enabled({group}, false)"))
        .unwrap();
    assert!(!world.is_enabled(group));
    assert!(world.is_enabled(child)); // local flag untouched
    assert!(!world.effective_enabled(child));
    assert!(!world.effective_visible(child));
    assert_eq!(
        world
            .eval(&format!("[is_visible({child}), is_enabled({child})]"))
            .unwrap()
            .value,
        serde_json::json!([false, false])
    );

    // Step several ticks: tick handler, Movement, Timers, and Clocks must all skip `child`.
    for _ in 0..5 {
        world.step();
    }
    assert_eq!(int(&world, child, "stats", "ticks"), 0);
    assert_eq!(int(&world, child, "stats", "timers"), 0);
    assert_eq!(world.transform(child).unwrap().position.x, 0.0);
    assert_eq!(
        world.field(child, "animation3d", "time"),
        Some(&Value::Float(0.0))
    );

    // Re-enable parent, hide parent via `set_visible(group, false)`:
    // enabled resumes ticking, while effective visibility stays false.
    world.set_enabled(group, true).unwrap();
    world.set_visible(group, false).unwrap();
    assert!(world.effective_enabled(child));
    assert!(!world.effective_visible(child));
    assert_eq!(
        world
            .eval(&format!("ask({child}, \"check\")"))
            .unwrap()
            .value,
        serde_json::json!(false)
    );
    world.step();
    assert_eq!(int(&world, child, "stats", "ticks"), 1);
    assert!(world.transform(child).unwrap().position.x > 0.0);
    assert!(
        world
            .field(child, "animation3d", "time")
            .unwrap()
            .as_f64()
            .unwrap()
            > 0.0
    );

    // Make parent visible again -> `ask` returns true.
    world.set_visible(group, true).unwrap();
    assert!(world.effective_visible(child));
    assert_eq!(
        world
            .eval(&format!("ask({child}, \"check\")"))
            .unwrap()
            .value,
        serde_json::json!(true)
    );

    // Removing a disabled entity still delivers `on_removed`.
    world.set_enabled(group, false).unwrap();
    assert!(world.remove(group));
    world.step();
    assert_eq!(int(&world, world.root(), "stats", "removed"), 1);

    // Calling `set_visible` inside an `ask` answer is refused.
    let bad = world.spawn("bad_asker", None).unwrap();
    world.drain_diagnostics();
    let answer = world.eval(&format!("ask({bad}, \"check\")")).unwrap().value;
    assert_eq!(answer, serde_json::json!(false));
    let reports = world.drain_diagnostics();
    assert!(
        reports
            .iter()
            .any(|d| d.message.contains("set_visible") && d.message.contains("answering")),
        "expected refusal report, got {reports:?}"
    );
}

#[test]
fn persistent_singletons_survive_load_scene_deduplicate_and_restore() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "level_a")"#),
        ("campaign.component.ron", "(fields: (stage: (type: Int, default: 1)))"),
        ("journey.component.ron", "(fields: (steps: (type: Int, default: 7)))"),
        (
            "level_a.prefab.ron",
            r#"(
                name: "level_a_scene",
                children: [
                    (name: "campaign", persistent: true, components: (campaign: (stage: 1))),
                    (components: (journey: (steps: 7))),
                    (name: "ephemeral"),
                ],
            )"#,
        ),
        (
            "level_b.prefab.ron",
            r#"(
                name: "level_b_scene",
                children: [
                    (name: "campaign", persistent: true, components: (campaign: (stage: 99))),
                    (name: "room_b_marker"),
                ],
            )"#,
        ),
    ]);

    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    let campaign = world.singleton("campaign").expect("persistent campaign");
    assert_eq!(world.parent(campaign), Some(world.root()));
    assert!(world.entity_info(campaign).unwrap().persistent);
    assert_eq!(int(&world, campaign, "campaign", "stage"), 1);

    // Fallback singleton lookup by component name works without entity name!
    let journey = world.singleton("journey").expect("journey fallback");
    assert_eq!(int(&world, journey, "journey", "steps"), 7);
    assert_eq!(
        world
            .eval(r#"[singleton("campaign"), singleton("journey"), singleton("missing")]"#)
            .unwrap()
            .value,
        serde_json::json!([campaign.0, journey.0, null])
    );

    // Mutate persistent state, then switch scenes and switch back.
    world
        .set_field(campaign, "campaign", "stage", Value::Int(42))
        .unwrap();
    world.load_scene("level_b").unwrap();
    world.step();

    // Persistent entity survived without duplication, retaining stage == 42!
    let campaigns: Vec<EntityId> = world.entities_with(&["campaign"]).collect();
    assert_eq!(campaigns, [campaign]);
    assert_eq!(world.singleton("campaign"), Some(campaign));
    assert_eq!(int(&world, campaign, "campaign", "stage"), 42);
    assert_eq!(world.singleton("ephemeral"), None);
    assert!(world.singleton("room_b_marker").is_some());

    // Reloading level_a again also keeps the single persistent campaign.
    world.load_scene("level_a").unwrap();
    world.step();
    assert_eq!(
        world.entities_with(&["campaign"]).collect::<Vec<_>>(),
        [campaign]
    );
    assert_eq!(int(&world, campaign, "campaign", "stage"), 42);

    // Snapshot & restore preserve persistent entity + scene-graph fields.
    let snap = world.snapshot();
    let mut restored = World::new(9);
    assert!(restored.load_project(&files));
    restored.restore(&snap).unwrap();
    assert_eq!(restored.singleton("campaign"), Some(campaign));
    assert_eq!(int(&restored, campaign, "campaign", "stage"), 42);
    assert!(restored.entity_info(campaign).unwrap().persistent);

    // Legacy Format 2 snapshot (without name/visible/enabled/persistent fields) still restores!
    let mut json: serde_json::Value = serde_json::from_str(&snap).unwrap();
    for entity in json["entities"].as_array_mut().unwrap() {
        let obj = entity.as_object_mut().unwrap();
        obj.remove("name");
        obj.remove("visible");
        obj.remove("enabled");
        obj.remove("persistent");
    }
    let mut legacy = World::new(3);
    assert!(legacy.load_project(&files));
    legacy.restore(&json.to_string()).unwrap();
    let info = legacy.entity_info(campaign).unwrap();
    assert_eq!(info.name, None);
    assert!(info.visible);
    assert!(info.enabled);
    assert!(!info.persistent);
}

#[test]
fn hot_reload_updates_authored_name_and_preserves_runtime_flags() {
    let mut files = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        (
            "room.prefab.ron",
            r#"(
                children: [
                    (name: "hero", visible: true, enabled: true),
                    (name: "lamp", visible: true, enabled: true),
                ],
            )"#,
        ),
    ]);
    let mut world = World::new(1);
    assert!(world.load_project(&files));
    let scene = world.scene().unwrap();
    let hero = world.child_named(scene, "hero").unwrap();
    let lamp = world.child_named(scene, "lamp").unwrap();

    // Mutate hero's visible & enabled at runtime; leave lamp untouched.
    world.set_visible(hero, false).unwrap();
    world.set_enabled(hero, false).unwrap();

    // Edit prefab: rename hero, toggle lamp's authored visibility & name.
    files = files.with(
        "room.prefab.ron",
        r#"(
            children: [
                (name: "champion", visible: true, enabled: true),
                (name: "lantern", visible: false, enabled: true),
            ],
        )"#,
    );
    let report = world.reload(&files, &["room.prefab.ron".to_string()]);
    assert_eq!(report.failed, []);

    // Untouched name updated, runtime-mutated visible/enabled preserved on hero!
    assert_eq!(world.entity_name(hero), "champion");
    assert_eq!(world.child_named(scene, "champion"), Some(hero));
    assert_eq!(world.child_named(scene, "hero"), None);
    assert!(!world.is_visible(hero));
    assert!(!world.is_enabled(hero));

    // Untouched lamp follows both new name and new authored visible=false!
    assert_eq!(world.entity_name(lamp), "lantern");
    assert_eq!(world.child_named(scene, "lantern"), Some(lamp));
    assert!(!world.is_visible(lamp));
    assert!(world.is_enabled(lamp));
}

#[test]
fn replication_round_trips_name_visible_enabled_and_persistent() {
    let content = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        (
            "room.prefab.ron",
            r#"(
                name: "room_root",
                children: [
                    (name: "campaign", persistent: true),
                    (name: "banner", visible: false, enabled: true),
                ],
            )"#,
        ),
    ]);
    let mut server = world_in(Role::Server, &content);
    let mut client = world_in(Role::Client, &content);

    // Initial snapshot replicates name, visible, enabled, persistent.
    client
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();
    assert_eq!(replicated(&client), replicated(&server));
    let banner = client.singleton("banner").expect("banner on client");
    let campaign = client.singleton("campaign").expect("campaign on client");
    assert!(!client.effective_visible(banner));
    assert!(client.effective_enabled(banner));
    assert!(client.entity_info(campaign).unwrap().persistent);

    // Delta replicates runtime set_visible / set_enabled and hot-reloaded name.
    server.set_visible(banner, true).unwrap();
    server.set_enabled(banner, false).unwrap();
    let renamed = content.with(
        "room.prefab.ron",
        r#"(
            name: "room_root",
            children: [
                (name: "campaign", persistent: true),
                (name: "flag", visible: false, enabled: true),
            ],
        )"#,
    );
    server.reload(&renamed, &["room.prefab.ron".to_string()]);
    server.step();
    let Update::Delta(delta) = server.replicate() else {
        panic!("expected delta");
    };
    client.apply_delta(&delta).unwrap();
    assert_eq!(replicated(&client), replicated(&server));
    assert_eq!(client.entity_name(banner), "flag");
    assert_eq!(client.singleton("flag"), Some(banner));
    assert!(client.is_visible(banner));
    assert!(!client.is_enabled(banner));
    assert!(!client.effective_visible(banner));
}

#[test]
fn native_3d_math_host_intrinsics_work_and_reject_invalid_inputs() {
    let mut world = load_clean(&[
        ("math_check.ask.ron", "(answer: (type: Float, default: 0.0))"),
        (
            "math_user.behaviour.nybl",
            r#"export_var("unit_x", "Vec3", normalize(vec3(3.0, 0.0, 0.0)))
pub fn answer_math_check(me, params) {
    let a = vec3(1.0, 2.0, 3.0)
    let b = vec3(4.0, 5.0, 6.0)
    return dot(a, b) + length(cross(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)))
}
"#,
        ),
        ("math_user.prefab.ron", r#"(behaviours: ["math_user"])"#),
    ]);

    let user = world.spawn("math_user", None).unwrap();
    assert_eq!(
        world.exports()["math_user"]["unit_x"],
        Value::Vec3(1.0, 0.0, 0.0)
    );

    // Works inside `ask` (read-only).
    let ans = world
        .eval(&format!("ask({user}, \"math_check\")"))
        .unwrap()
        .value;
    assert!((ans.as_f64().unwrap() - 33.0).abs() < 1e-9);

    // Trig intrinsics.
    let trig = world
        .eval("[atan2(1.0, 0.0), asin(1.0), acos(0.0), atan(1.0)]")
        .unwrap()
        .value;
    let half_pi = std::f64::consts::FRAC_PI_2;
    let quarter_pi = std::f64::consts::FRAC_PI_4;
    assert!((trig[0].as_f64().unwrap() - half_pi).abs() < 1e-12);
    assert!((trig[1].as_f64().unwrap() - half_pi).abs() < 1e-12);
    assert!((trig[2].as_f64().unwrap() - half_pi).abs() < 1e-12);
    assert!((trig[3].as_f64().unwrap() - quarter_pi).abs() < 1e-12);

    // Vec2 & Vec3 dot, cross, length, length_sq, normalize, distance, lerp.
    let v2 = world
        .eval(
            r#"[
                dot(vec2(3.0, 4.0), vec2(2.0, -1.0)),
                length(vec2(3.0, 4.0)),
                length_sq(vec2(3.0, 4.0)),
                distance(vec2(1.0, 2.0), vec2(4.0, 6.0)),
                normalize(vec2(3.0, 4.0)),
                normalize(vec2(0.0, 0.0)),
                lerp(vec2(0.0, 10.0), vec2(10.0, 20.0), 0.25)
            ]"#,
        )
        .unwrap()
        .value;
    assert!((v2[0].as_f64().unwrap() - 2.0).abs() < 1e-12);
    assert!((v2[1].as_f64().unwrap() - 5.0).abs() < 1e-12);
    assert!((v2[2].as_f64().unwrap() - 25.0).abs() < 1e-12);
    assert!((v2[3].as_f64().unwrap() - 5.0).abs() < 1e-12);
    assert!((v2[4]["x"].as_f64().unwrap() - 0.6).abs() < 1e-12);
    assert!((v2[4]["y"].as_f64().unwrap() - 0.8).abs() < 1e-12);
    assert_eq!(v2[5], serde_json::json!({"x": 0.0, "y": 0.0}));
    assert_eq!(v2[6], serde_json::json!({"x": 2.5, "y": 12.5}));

    let v3 = world
        .eval(
            r#"[
                dot(vec3(1.0, 2.0, 3.0), vec3(4.0, -5.0, 6.0)),
                cross(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0)),
                length(vec3(2.0, 3.0, 6.0)),
                length_sq(vec3(2.0, 3.0, 6.0)),
                distance(vec3(1.0, 2.0, 3.0), vec3(3.0, 5.0, 9.0)),
                normalize(vec3(0.0, 0.0, 0.0)),
                normalize(vec3(0.0, 3.0, 4.0)),
                lerp(10.0, 20.0, 0.3),
                lerp(vec3(0.0, 0.0, 0.0), vec3(2.0, 4.0, 6.0), 0.5)
            ]"#,
        )
        .unwrap()
        .value;
    assert!((v3[0].as_f64().unwrap() - 12.0).abs() < 1e-12);
    assert_eq!(v3[1], serde_json::json!({"x": 0.0, "y": 0.0, "z": 1.0}));
    assert!((v3[2].as_f64().unwrap() - 7.0).abs() < 1e-12);
    assert!((v3[3].as_f64().unwrap() - 49.0).abs() < 1e-12);
    assert!((v3[4].as_f64().unwrap() - 7.0).abs() < 1e-12);
    assert_eq!(v3[5], serde_json::json!({"x": 0.0, "y": 0.0, "z": 0.0}));
    assert!((v3[6]["y"].as_f64().unwrap() - 0.6).abs() < 1e-12);
    assert!((v3[6]["z"].as_f64().unwrap() - 0.8).abs() < 1e-12);
    assert!((v3[7].as_f64().unwrap() - 13.0).abs() < 1e-12);
    assert_eq!(v3[8], serde_json::json!({"x": 1.0, "y": 2.0, "z": 3.0}));

    // Out-of-domain and mismatched-type errors are rejected cleanly.
    for bad in [
        "asin(1.5)",
        "acos(-2.0)",
        "dot(vec2(1, 2), vec3(1, 2, 3))",
        "cross(vec2(1, 2), vec2(3, 4))",
        "distance(vec2(1, 2), vec3(1, 2, 3))",
        "lerp(1.0, vec2(1, 2), 0.5)",
        "lerp(vec2(1, 2), vec3(1, 2, 3), 0.5)",
    ] {
        assert!(world.eval(bad).is_err(), "`{bad}` should have failed");
    }

    // Floating-point drift slightly outside [-1, 1] is clamped cleanly for acos/asin.
    let clamped = world
        .eval("[acos(1.0000000000000002), asin(-1.0000000000000002)]")
        .unwrap()
        .value;
    assert!((clamped[0].as_f64().unwrap() - 0.0).abs() < 1e-12);
    assert!((clamped[1].as_f64().unwrap() + std::f64::consts::FRAC_PI_2).abs() < 1e-12);
}

#[test]
fn persistent_runtime_spawned_and_unnamed_scene_children_survive_without_duplication() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        ("tag.component.ron", "(fields: (val: (type: Int, default: 0)))"),
        (
            "keeper.prefab.ron",
            r#"(name: "keeper", persistent: true, components: (tag: (val: 42)))"#,
        ),
        (
            "room.prefab.ron",
            r#"(
                children: [
                    (persistent: true, components: (tag: (val: 7))),
                ],
            )"#,
        ),
    ]);
    let mut world = World::new(1);
    assert!(world.load_project(&files));
    assert_eq!(world.drain_diagnostics(), []);

    let scene = world.scene().unwrap();
    let keeper = world.spawn("keeper", Some(scene)).unwrap();
    assert_eq!(world.parent(keeper), Some(world.root()));

    // Reloading the scene twice must keep the runtime-spawned keeper AND avoid duplicating the unnamed persistent child.
    world.load_scene("room").unwrap();
    world.load_scene("room").unwrap();

    assert_eq!(world.singleton("keeper"), Some(keeper));
    assert_eq!(world.field(keeper, "tag", "val"), Some(&Value::Int(42)));
    let unnamed_count = world
        .entities_with(&["tag"])
        .filter(|&id| world.entity_name(id).is_empty())
        .count();
    assert_eq!(unnamed_count, 1, "unnamed persistent child must not duplicate on load_scene");
}

#[test]
fn shadowing_a_host_function_reports_a_load_time_diagnostic() {
    let files = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        ("room.prefab.ron", r#"(children: [(behaviours: ["bad"])])"#),
        (
            "bad.behaviour.nybl",
            r#"
fn distance(ax, az, bx, bz) {
    return ((bx - ax) * (bx - ax) + (bz - az) * (bz - az)).sqrt()
}
pub fn on_tick(me, event) { return me }
"#,
        ),
    ]);
    let mut world = World::new(1);
    assert!(!world.load_project(&files));
    let diags = world.drain_diagnostics();
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("distance") && d.message.contains("host function")),
        "expected host shadowing diagnostic, got {diags:?}"
    );
}
