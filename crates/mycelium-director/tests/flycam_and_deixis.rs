use glam::{Vec2, Vec3};
use mycelium_api::builtins::{Mover2d, Mover3d};
use mycelium_api::module::RayHit3d;
use mycelium_api::sgl_physics::{Contacts, MoverState, Unanswered};
use mycelium_api::{
    GroundHit3d, NavQueryBackend, OverlapHit3d, SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_director::{DirectorController, DirectorFlycam, FlycamInput};
use mycelium_protocol::LineageInfo;
use mycelium_schema::{ChunkCoord, EntityId, LineageId};
use sgl_2d::assets::{Assets, Texture};
use winit::keyboard::KeyCode;

struct MockSpatialNav {
    chunk_size: f32,
    hit_entity: EntityId,
    hit_lineage: LineageId,
    hit_distance: f32,
    hit_normal: Vec3,
    nav_walkable: bool,
}

impl SpatialQueryBackend for MockSpatialNav {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        _base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: local_pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn pick_ray3d(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        _mask: u32,
    ) -> Option<RayHit3d> {
        if self.hit_distance > max_dist {
            return None;
        }
        let hit_pos = origin.add_offset(dir.normalize() * self.hit_distance, self.chunk_size);
        Some(RayHit3d {
            entity: Some(self.hit_entity),
            collider_id: self.hit_entity.raw(),
            distance: self.hit_distance,
            point: hit_pos,
            normal: self.hit_normal,
            lineage: self.hit_lineage,
        })
    }

    fn cast_sphere3d(
        &self,
        _origin: WorldPos3d,
        _radius: f32,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
        _ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(
        &self,
        _pos: WorldPos3d,
        _radius: f32,
        _max_drop: f32,
        _mask: u32,
    ) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        _out: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
    }
}

impl NavQueryBackend for MockSpatialNav {
    fn find_path(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        out_waypoints.clear();
        out_waypoints.push(start);
        out_waypoints.push(goal);
        self.nav_walkable
    }

    fn find_path_slice(
        &self,
        _profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        if !self.nav_walkable || out_waypoints.is_empty() {
            return None;
        }
        out_waypoints[0] = start;
        if out_waypoints.len() >= 2 {
            out_waypoints[1] = goal;
            Some(2)
        } else {
            Some(1)
        }
    }

    fn closest_nav_point(
        &self,
        _profile_id: u32,
        pos: WorldPos3d,
        _search_radius: f32,
    ) -> Option<WorldPos3d> {
        self.nav_walkable.then_some(pos)
    }

    fn is_reachable(&self, _profile_id: u32, _start: WorldPos3d, _goal: WorldPos3d) -> bool {
        self.nav_walkable
    }
}

#[test]
fn tab_toggles_god_mode_and_flycam_normalizes_at_distant_chunks() {
    let mut assets = Assets::<Texture>::new();
    let mut dir = DirectorController::new(&mut assets);
    assert!(!dir.active);

    assert!(dir.handle_winit_key(KeyCode::Tab, true));
    assert!(dir.active);
    assert!(dir.handle_winit_key(KeyCode::Tab, true));
    assert!(!dir.active);
    assert!(dir.handle_winit_key(KeyCode::Tab, true));
    assert!(dir.active);

    // Logarithmic scroll speed clamping across 0.5..=500.0 m/s.
    let mut cam = DirectorFlycam::new(
        ChunkCoord::new(10_000, 0, -10_000),
        Vec3::new(31.0, 2.0, 1.0),
    );
    cam.step(
        &FlycamInput {
            scroll_steps: 200.0,
            ..FlycamInput::default()
        },
        0.016,
        32.0,
    );
    assert_eq!(cam.base_speed, 500.0);

    cam.step(
        &FlycamInput {
            scroll_steps: -200.0,
            ..FlycamInput::default()
        },
        0.016,
        32.0,
    );
    assert_eq!(cam.base_speed, 0.5);

    // Flycam crosses chunk boundaries cleanly at chunk (10_000, 0, -10_000) with Shift 4x boost.
    cam.base_speed = 10.0;
    cam.step(
        &FlycamInput {
            right: true, // +X: 10 * 4 * 0.5 = +20 m -> 31 + 20 = 51 -> chunk.x = 10_001, local.x = 19
            boost: true,
            ..FlycamInput::default()
        },
        0.5,
        32.0,
    );
    assert_eq!(cam.chunk, ChunkCoord::new(10_001, 0, -10_000));
    assert!((cam.local_pos.x - 19.0).abs() < 1e-4);

    // Fly forward (-Z) across negative chunk boundary: 1 - 10 * 1.0 = -9 -> chunk.z = -10_001, local.z = 23.
    cam.step(
        &FlycamInput {
            forward: true,
            ..FlycamInput::default()
        },
        1.0,
        32.0,
    );
    assert_eq!(cam.chunk, ChunkCoord::new(10_001, 0, -10_001));
    assert!((cam.local_pos.z - 23.0).abs() < 1e-4);

    // Smooth double-click surface glide-focus.
    let target = WorldPos3d::new(
        ChunkCoord::new(10_001, 0, -10_002),
        Vec3::new(19.0, 2.0, 20.0),
    );
    cam.begin_glide_to(target, 4.0);
    assert!(cam.is_gliding());
    for _ in 0..30 {
        cam.step(&FlycamInput::default(), 0.02, 32.0);
    }
    assert!(!cam.is_gliding());
    let expected_eye = target.add_offset(-cam.forward() * 4.0, 32.0);
    assert!(cam.world_pos().delta_to(expected_eye, 32.0).length() < 1e-3);
}

#[test]
fn pin_placement_rename_zone_paint_and_director_focus_sync() {
    let mut assets = Assets::<Texture>::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();
    dir.flycam = DirectorFlycam::new(
        ChunkCoord::new(10_000, 0, -10_000),
        Vec3::new(16.0, 5.0, 16.0),
    );

    let entity = EntityId::new(42, 3).expect("valid entity");
    let lineage_id = LineageId(7);
    let backend = MockSpatialNav {
        chunk_size: 32.0,
        hit_entity: entity,
        hit_lineage: lineage_id,
        hit_distance: 10.0,
        hit_normal: Vec3::Y,
        nav_walkable: true,
    };
    let viewport = Vec2::new(960.0, 540.0);
    let center = viewport * 0.5;

    // Ctrl+Click avatar teleport target query.
    let tp = dir
        .flycam
        .ctrl_click_teleport_target(center, viewport, &backend, 100.0)
        .expect("teleport hit");
    assert_eq!(tp.chunk, ChunkCoord::new(10_000, 0, -10_000));
    assert!((tp.local - Vec3::new(16.0, 5.1, 6.0)).length() < 1e-4);

    // Hybrid cursor picking + left-click `@1` pin placement.
    let hit = dir
        .deixis
        .update_hover(&dir.flycam, center, viewport, &backend, 100.0, None)
        .expect("hover hit")
        .clone();
    assert_eq!(hit.entity, Some(entity));
    let thumb = Some(dir.deixis.next_default_thumbnail_path());
    let pin = dir.deixis.place_pin(
        &hit,
        &backend,
        &|lid| {
            assert_eq!(lid, lineage_id);
            LineageInfo::Prefab {
                file: "world/prefabs/crate.prefab.ron".to_string(),
                prefab_slug: "wooden_crate".to_string(),
                key_path: vec!["root".to_string(), "body".to_string()],
            }
        },
        thumb,
    );
    assert_eq!(pin.name, "@1");
    assert_eq!(pin.chunk, ChunkCoord::new(10_000, 0, -10_000));
    assert!((pin.local_pos - Vec3::new(16.0, 5.0, 6.0)).length() < 1e-4);
    assert_eq!(pin.entity, Some(entity.raw()));
    assert!(pin.walkable);
    assert_eq!(
        pin.thumbnail_path.as_deref(),
        Some(".mycelium/pins/pin_1.png")
    );

    // Inline rename `@1` -> `@floating_crate`.
    dir.deixis
        .rename_pin("@1", "floating_crate")
        .expect("rename pin");
    assert_eq!(dir.deixis.pins[0].name, "@floating_crate");

    // Click-drag volume painting -> `@zone_1`.
    let anchor = WorldPos3d::new(
        ChunkCoord::new(10_000, 0, -10_000),
        Vec3::new(28.0, 0.0, 4.0),
    );
    let end = WorldPos3d::new(
        ChunkCoord::new(10_001, 0, -10_000),
        Vec3::new(4.0, 4.0, 12.0),
    );
    dir.deixis.begin_zone_drag(anchor);
    dir.deixis.update_zone_drag(end);
    let zone = dir
        .deixis
        .finish_zone_drag(false, 32.0)
        .expect("created @zone_1");
    assert_eq!(zone.name, "@zone_1");
    assert_eq!(zone.center_chunk, ChunkCoord::new(10_001, 0, -10_000));
    assert!((zone.center_local - Vec3::new(0.0, 2.0, 8.0)).length() < 1e-4);
    assert!((zone.half_extents - Vec3::new(4.0, 2.0, 4.0)).length() < 1e-4);
    assert!(!zone.cylinder);

    // Sync into DirectorFocusState.
    let focus = dir.sync_focus_state(480, false);
    assert!(focus.director_active);
    assert_eq!(focus.tick, 480);
    assert_eq!(focus.pins.len(), 1);
    assert_eq!(focus.pins[0].name, "@floating_crate");
    assert!(matches!(
        focus.pins[0].lineage,
        LineageInfo::Prefab { ref prefab_slug, .. } if prefab_slug == "wooden_crate"
    ));
    assert_eq!(focus.zones.len(), 1);
    assert_eq!(focus.zones[0].name, "@zone_1");

    // Hybrid GPU override: if GPU hit is closer than physics hit (e.g. skeletal animation), GPU wins.
    let gpu_entity = EntityId::new(99, 1).unwrap();
    let gpu_pos = dir
        .flycam
        .world_pos()
        .add_offset(dir.flycam.forward() * 5.0, 32.0);
    let gpu_hit = dir
        .deixis
        .update_hover(
            &dir.flycam,
            center,
            viewport,
            &backend,
            100.0,
            Some((gpu_entity, gpu_pos, Vec3::Z, LineageId(12))),
        )
        .expect("hybrid gpu hit");
    assert!(gpu_hit.from_gpu);
    assert_eq!(gpu_hit.entity, Some(gpu_entity));
    assert_eq!(gpu_hit.lineage, LineageId(12));

    // If GPU hit is farther than physics trigger (15m > 10m), physics trigger wins.
    let far_gpu_pos = dir
        .flycam
        .world_pos()
        .add_offset(dir.flycam.forward() * 15.0, 32.0);
    let phys_wins = dir
        .deixis
        .update_hover(
            &dir.flycam,
            center,
            viewport,
            &backend,
            100.0,
            Some((gpu_entity, far_gpu_pos, Vec3::Z, LineageId(12))),
        )
        .expect("physics closer hit");
    assert!(!phys_wins.from_gpu);
    assert_eq!(phys_wins.entity, Some(entity));

    // Clear pins works cleanly.
    dir.deixis.clear_pins();
    assert!(dir.deixis.pins.is_empty());
}

#[cfg(feature = "render-3d")]
#[test]
fn selection_outline_uses_translucent_hidden_and_crisp_visible_colors() {
    let builder: fn(sgl_3d::SelectionId) -> sgl_3d::Outline =
        mycelium_director::DeixisState::build_selection_outline;
    let _ = builder;
    const {
        assert!(mycelium_director::SELECTION_OUTLINE_VISIBLE_COLOR[3] >= 0.9);
        assert!(
            mycelium_director::SELECTION_OUTLINE_HIDDEN_COLOR[3] > 0.0
                && mycelium_director::SELECTION_OUTLINE_HIDDEN_COLOR[3] < 0.8
        );
    }
}
