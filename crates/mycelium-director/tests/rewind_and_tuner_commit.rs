use glam::Vec3;
use mycelium_api::prelude::*;
use mycelium_api::{EmptySpatialNavBackend, WorldPos3d};
use mycelium_director::{DirectorController, HoverTarget};
use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::LineageInfo;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use serde_json::json;
use sgl_2d::assets::{Assets, Texture};

#[derive(Clone, Copy, Debug, PartialEq, Component, Tune)]
#[component(slug = "player_tuning")]
#[tune_resource(slug = "player_tuning")]
#[repr(C)]
struct PlayerTuning {
    #[tune(min = 1.0, max = 30.0, step = 0.5, unit = "m/s")]
    pub move_speed: f32,
    #[tune(min = 0.0, max = 10.0, step = 0.25, unit = "m")]
    pub jump_height: f32,
}

impl Default for PlayerTuning {
    fn default() -> Self {
        Self {
            move_speed: 6.5,
            jump_height: 2.0,
        }
    }
}

fn advance_transform_system(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut::<WorldTransform3d>(|_eid, wt| {
        wt.local_position.x += 0.5;
    });
}

#[test]
fn rewind_scrub_pin_clip_and_tuner_revert_and_commit_to_source() {
    let mut world = World::new(7, 60, SimRole::Standalone);
    world
        .register_host_system(SystemDescriptor::new(
            "advance_transform",
            advance_transform_system,
        ))
        .expect("register system");
    world.set_tuner(Environment3d::default());
    world.set_tuner(PlayerTuning::default());

    let actor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("crate"),
            LineageId(3),
        )
        .expect("spawn actor");
    world
        .insert_component(actor, WorldTransform3d::default())
        .expect("insert transform");

    let mut ring = RewindRing::new();
    for _ in 0..240 {
        ring.step_and_record(&mut world);
    }
    assert_eq!(world.tick(), 240);
    let wt_live = world
        .get_component::<WorldTransform3d>(actor)
        .expect("live transform");
    assert!((wt_live.local_position.x - 120.0).abs() < 1e-4);

    let mut assets = Assets::<Texture>::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();

    // Scrub backward 120 ticks (`T - 120` = tick 120).
    let target_tick = world.tick() - 120;
    dir.rewind
        .scrub_to(target_tick, &mut world, &ring)
        .expect("scrub backward");
    assert_eq!(world.tick(), 120);
    assert!(dir.rewind.is_rewound());
    let wt_rewound = world
        .get_component::<WorldTransform3d>(actor)
        .expect("rewound transform");
    assert!((wt_rewound.local_position.x - 60.0).abs() < 1e-4);

    // Bookmark `@clip_1` over `[100, 140]` and drop `@1` on the entity in the rewound state.
    let clip = dir.rewind.bookmark_clip(100, 140, None);
    assert_eq!(clip.name, "@clip_1");
    assert_eq!((clip.start_tick, clip.end_tick), (100, 140));

    let nav = EmptySpatialNavBackend::default();
    let hover = HoverTarget {
        position: WorldPos3d::new(ChunkCoord::ZERO, wt_rewound.local_position),
        normal: Vec3::Y,
        entity: Some(actor),
        lineage: LineageId(3),
        material: "wood".to_string(),
        distance: 5.0,
        from_gpu: false,
    };
    let pin = dir
        .deixis
        .place_pin(&hover, &nav, &|_| LineageInfo::Dynamic, None);
    assert_eq!(pin.name, "@1");
    assert_eq!(pin.entity, Some(actor.raw()));

    // Scrub `#[tune]` fields live in `World`, verify immediate update + Revert.
    dir.tuner.present_tuners(&[
        "environment3d.hemisphere_intensity".to_string(),
        "player_tuning.move_speed".to_string(),
    ]);
    assert!(dir.tuner.open);
    let fields = dir.tuner.collect_fields(&world, None);
    assert_eq!(fields.len(), 2);

    dir.tuner
        .scrub_field(
            &mut world,
            "environment3d",
            None,
            "hemisphere_intensity",
            json!(3.25),
        )
        .expect("scrub env");
    assert!((world.get_tuner::<Environment3d>().hemisphere_intensity - 3.25).abs() < 1e-5);
    assert_eq!(dir.tuner.dirty_tuners.len(), 1);

    let reverted = dir.tuner.revert_all(&mut world).expect("revert");
    assert_eq!(reverted, 1);
    assert!((world.get_tuner::<Environment3d>().hemisphere_intensity - 1.0).abs() < 1e-5);
    assert!(dir.tuner.dirty_tuners.is_empty());

    // Now scrub BOTH `environment3d.hemisphere_intensity` (`.ron`) and `player_tuning.move_speed` (`.rs` `impl Default`),
    // plus a `const` item, and Commit to Source!
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("world/tuning")).unwrap();
    std::fs::create_dir_all(root.join("crates/game-logic/src")).unwrap();

    let ron_path = root.join("world/tuning/environment3d.ron");
    std::fs::write(
        &ron_path,
        "// Environment defaults\n(\n    hemisphere_intensity: 1.0,\n    fog_density: 0.02,\n)\n",
    )
    .unwrap();

    let rs_path = root.join("crates/game-logic/src/lib.rs");
    std::fs::write(
        &rs_path,
        r#"pub const GRAVITY: f32 = 9.81;

#[tune_resource(slug = "player_tuning")]
pub struct PlayerTuning {
    pub move_speed: f32,
    pub jump_height: f32,
}

impl Default for PlayerTuning {
    fn default() -> Self {
        Self {
            move_speed: 6.5,
            jump_height: 2.0,
        }
    }
}
"#,
    )
    .unwrap();

    dir.tuner
        .scrub_field(
            &mut world,
            "environment3d",
            None,
            "hemisphere_intensity",
            json!(2.75),
        )
        .expect("scrub env");
    dir.tuner
        .scrub_field(
            &mut world,
            "player_tuning",
            None,
            "move_speed",
            json!(11.25),
        )
        .expect("scrub player move_speed");

    // Sync focus state before committing to verify clips + pins + dirty tuners.
    {
        let focus = dir.sync_focus_state(world.tick(), true);
        assert_eq!(focus.tick, 120);
        assert_eq!(focus.clips.len(), 1);
        assert_eq!(focus.pins.len(), 1);
        assert_eq!(focus.dirty_tuners.len(), 2);
    }

    let committed = dir.tuner.commit_to_source(root).expect("commit to source");
    assert_eq!(committed.len(), 2);
    assert!(dir.tuner.dirty_tuners.is_empty());

    let updated_ron = std::fs::read_to_string(&ron_path).unwrap();
    assert!(
        updated_ron.contains("hemisphere_intensity: 2.75,"),
        "{updated_ron}"
    );
    assert!(updated_ron.contains("fog_density: 0.02,"), "{updated_ron}");

    let updated_rs = std::fs::read_to_string(&rs_path).unwrap();
    assert!(updated_rs.contains("move_speed: 11.25,"), "{updated_rs}");
    assert!(updated_rs.contains("jump_height: 2.0,"), "{updated_rs}");
    assert!(
        updated_rs.contains("pub const GRAVITY: f32 = 9.81;"),
        "{updated_rs}"
    );

    // Scrub an entity component `#[tune]` field (`mover3d.step_height`), revert it, then commit a `const` item.
    world
        .insert_component(actor, Mover3d::default())
        .expect("insert mover3d");
    dir.tuner.clear_presented();
    let entity_fields = dir.tuner.collect_fields(&world, Some(actor));
    assert!(
        entity_fields
            .iter()
            .any(|f| f.target == "mover3d" && f.entity == Some(actor) && f.field == "step_height")
    );
    dir.tuner
        .scrub_field(
            &mut world,
            "mover3d",
            Some(actor),
            "step_height",
            json!(0.85),
        )
        .expect("scrub entity mover3d");
    assert!((world.get_component::<Mover3d>(actor).unwrap().step_height - 0.85).abs() < 1e-5);
    assert_eq!(dir.tuner.revert_all(&mut world).expect("revert entity"), 1);
    assert!((world.get_component::<Mover3d>(actor).unwrap().step_height - 0.35).abs() < 1e-5);

    // Commit a Rust `const` literal (`GRAVITY`).
    #[derive(Clone, Copy, Debug, PartialEq, Tune)]
    #[tune_resource(slug = "physics")]
    #[repr(C)]
    struct PhysicsConsts {
        #[tune(min = 0.0, max = 50.0, step = 0.1)]
        pub gravity: f32,
    }
    impl Default for PhysicsConsts {
        fn default() -> Self {
            Self { gravity: 9.81 }
        }
    }
    world.set_tuner(PhysicsConsts::default());
    dir.tuner
        .scrub_field(&mut world, "physics", None, "gravity", json!(12.5))
        .expect("scrub gravity");
    dir.tuner
        .commit_to_source(root)
        .expect("commit const gravity");
    let updated_rs_const = std::fs::read_to_string(&rs_path).unwrap();
    assert!(
        updated_rs_const.contains("pub const GRAVITY: f32 = 12.5;"),
        "{updated_rs_const}"
    );

    // Also verify `resume_live` restores tick 240.
    dir.rewind
        .resume_live(&mut world, &ring)
        .expect("resume live");
    assert_eq!(world.tick(), 240);
    assert!(!dir.rewind.is_rewound());

    // Verify Vec3/Vec4 color tuner scrubbing & revert (`DIR-6`) and cylinder `@zone` handle resize (`DIR-4`).
    dir.tuner
        .scrub_field(
            &mut world,
            "environment3d",
            None,
            "fog_albedo",
            json!([0.25, 0.5, 0.75]),
        )
        .expect("scrub Vec3 color field");
    assert_eq!(
        world.get_tuner::<Environment3d>().fog_albedo,
        Vec3::new(0.25, 0.5, 0.75)
    );
    dir.tuner.revert_all(&mut world).expect("revert color");

    dir.deixis.zone_shape_cylinder = true;
    dir.deixis
        .begin_zone_drag(WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(2.0, 0.0, 2.0)));
    dir.deixis
        .update_zone_drag(WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(6.0, 2.0, 6.0)));
    let cyl = dir
        .deixis
        .finish_zone_drag(dir.deixis.zone_shape_cylinder, 32.0)
        .expect("cylinder zone");
    assert!(cyl.cylinder);
    let orig_r = cyl.half_extents.x;
    let orig_h = cyl.half_extents.y;
    assert!(dir.deixis.adjust_zone_extents(&cyl.name, 1.5, 2.0));
    assert!((dir.deixis.zones[0].half_extents.x - (orig_r + 1.5)).abs() < 1e-5);
    assert!((dir.deixis.zones[0].half_extents.y - (orig_h + 2.0)).abs() < 1e-5);
}
