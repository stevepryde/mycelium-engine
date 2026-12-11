//! Regression tests for:
//! - `DIR-3` `RenderBridge::set_director_outline` (`PrimaryView` only, isolated from `AgentView`),
//! - `REN-3` `Camera3d` sub-tick `alpha` pose interpolation & `REN-2` vertical `render_origin_chunk.y` fog offset,
//! - `CAP-2` distinct 5×7 font (`'A'..='Z'`, `'0'..='9'`, punctuation), `Mover3d` velocity arrows, `@zone` wireframes,
//! - `CAP-3` `ObservePreset::BeforeAfter` `3*w × h` diff sheet & `pick_pixel_with_world` collider-less `Mesh3d` fallback,
//! - `DIR-7` `RenderBridge::update_agent_pip_texture` `240×135` reuse without handle leaks,
//! - `CAP-6` `build_contact_sheet_stamped` keyframe timestamps & `ClipCaptureReport` telemetry fields.

use std::collections::HashSet;

use mycelium_render::{
    ClipCaptureReport, OfflineAudioBouncer, build_contact_sheet_stamped, draw_text_5x7,
    encode_clip_artifacts, glyph_5x7,
};

#[test]
fn glyph_5x7_and_draw_text_5x7_produce_distinct_alphanumeric_and_punctuation_bitmaps() {
    let mut seen_bitmaps: HashSet<[u8; 7]> = HashSet::new();
    let mut seen_renders: HashSet<Vec<u8>> = HashSet::new();

    for ch in ('A'..='Z').chain('0'..='9') {
        let rows = glyph_5x7(ch);
        assert_ne!(rows, [0; 7], "glyph for '{ch}' must be non-empty");
        assert!(
            rows.iter().all(|&r| r <= 0b11111),
            "glyph for '{ch}' must fit in 5 bits"
        );
        assert!(
            seen_bitmaps.insert(rows),
            "duplicate 5x7 glyph bitmap detected for '{ch}': {rows:?}"
        );

        let mut canvas = vec![0_u8; 12 * 12 * 4];
        draw_text_5x7(
            &mut canvas,
            12,
            12,
            2,
            2,
            &ch.to_string(),
            [255, 255, 255, 255],
        );
        assert!(
            canvas.iter().any(|&b| b > 0),
            "draw_text_5x7 produced empty pixels for '{ch}'"
        );
        assert!(
            seen_renders.insert(canvas),
            "draw_text_5x7 produced duplicate rendered image for '{ch}'"
        );
    }
    assert_eq!(seen_bitmaps.len(), 36);
    assert_eq!(seen_renders.len(), 36);

    let mut lower_seen: HashSet<[u8; 7]> = HashSet::new();
    for ch in 'a'..='z' {
        let rows = glyph_5x7(ch);
        assert_ne!(rows, [0; 7], "lowercase glyph for '{ch}' must be non-empty");
        assert!(
            lower_seen.insert(rows),
            "duplicate lowercase 5x7 glyph for '{ch}'"
        );
    }

    assert_eq!(glyph_5x7(' '), [0; 7]);
    for sym in ['.', ':', '/', '(', ')', '+', '%', '#', '@', '-', '_'] {
        assert_ne!(
            glyph_5x7(sym),
            [0; 7],
            "punctuation glyph '{sym}' must be non-empty"
        );
    }
}

#[test]
fn contact_sheet_stamps_timestamps_and_clip_report_serde_defaults() {
    let (w, h) = (80_u32, 48_u32);
    let mut frames = Vec::with_capacity(6);
    for _ in 0..6 {
        let mut frame = vec![0_u8; (w * h * 4) as usize];
        for px in frame.as_chunks_mut::<4>().0 {
            *px = [40, 80, 140, 255];
        }
        frames.push(frame);
    }

    let (sheet_w, sheet_h, sheet) = build_contact_sheet_stamped(w, h, 30, &frames);
    assert_eq!((sheet_w, sheet_h), (w * 4, h * 2));

    // Each of the 6 sampled cells must have dark pill + crisp white timestamp pixels in its top-left corner,
    // while keeping its interior untouched.
    for slot in 0..6_u32 {
        let col = slot % 4;
        let row = slot / 4;
        let cx0 = col * w;
        let cy0 = row * h;
        let mut saw_white_glyph = false;
        let mut saw_dark_pill = false;
        for y in (cy0 + 2)..(cy0 + 11) {
            for x in (cx0 + 2)..(cx0 + 68) {
                let off = ((y * sheet_w + x) as usize) * 4;
                let px = [sheet[off], sheet[off + 1], sheet[off + 2]];
                if px == [245, 248, 255] {
                    saw_white_glyph = true;
                } else if px[0] < 30 && px[1] < 40 && px[2] < 60 {
                    saw_dark_pill = true;
                }
            }
        }
        assert!(saw_white_glyph, "cell {slot} missing white timestamp text");
        assert!(saw_dark_pill, "cell {slot} missing dark timestamp pill");

        let center_off = (((cy0 + h / 2) * sheet_w + (cx0 + w / 2)) as usize) * 4;
        assert_eq!(
            &sheet[center_off..center_off + 4],
            &[40, 80, 140, 255],
            "cell {slot} center must remain original frame color"
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let bouncer = OfflineAudioBouncer::new();
    let mut report =
        encode_clip_artifacts(dir.path(), "stamped_test", w, h, 30, 12, &frames, &bouncer)
            .expect("encode_clip_artifacts");
    assert_eq!(report.gpu_frame_ms, None);
    assert_eq!(report.drawn_triangles, None);

    // Verify optional telemetry fields serialize and `#[serde(default)]` accepts legacy JSON without them.
    let mut legacy_val = serde_json::to_value(&report).expect("to_value");
    legacy_val.as_object_mut().unwrap().remove("gpu_frame_ms");
    legacy_val
        .as_object_mut()
        .unwrap()
        .remove("drawn_triangles");
    let parsed_legacy: ClipCaptureReport =
        serde_json::from_value(legacy_val).expect("legacyClipCaptureReport deserialize");
    assert_eq!(parsed_legacy.gpu_frame_ms, None);
    assert_eq!(parsed_legacy.drawn_triangles, None);

    report.gpu_frame_ms = Some(3.25);
    report.drawn_triangles = Some(48_000);
    let json_str = serde_json::to_string(&report).expect("serialize report");
    let roundtrip: ClipCaptureReport = serde_json::from_str(&json_str).expect("deserialize report");
    assert_eq!(roundtrip.gpu_frame_ms, Some(3.25));
    assert_eq!(roundtrip.drawn_triangles, Some(48_000));
}

#[cfg(feature = "render-3d")]
mod render_3d_tests {
    use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
    use mycelium_api::sgl_physics::{Contacts, MoverState, Unanswered};
    use mycelium_api::{
        Camera3d, DirectionalLight3d, Environment3d, GroundHit3d, Mesh3d, Mover2d, Mover3d,
        OverlapHit3d, RayHit3d, SimRole, SpatialQueryBackend, SphereCastHit3d, WorldHost,
        WorldPos3d, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::semantic_overlay::draw_annotated_overlay;
    use mycelium_render::{
        AGENT_PIP_HEIGHT, AGENT_PIP_WIDTH, AgentCameraPose, AssetSource, DecalAtlasRegistry,
        FloatingOriginTracker, ObserveChannel, ObservePreset, ObserveZoneMarker, PoseInterpolator,
        RenderBridge, RenderDevice, SceneExtractor, build_frame_input, pick_pixel,
        pick_pixel_with_world,
    };
    use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId, SymbolId};
    use sgl_3d::{Camera, Scene, perspective};

    struct ColliderBox {
        entity: Option<EntityId>,
        lineage: LineageId,
        center: Vec3,
        half_extents: Vec3,
    }

    struct TestSpatial {
        chunk_size: f32,
        colliders: Vec<ColliderBox>,
    }

    impl SpatialQueryBackend for TestSpatial {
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
            let dir = dir.normalize_or_zero();
            if dir == Vec3::ZERO {
                return None;
            }
            let o = origin.relative_to(ChunkCoord::ZERO, self.chunk_size);
            let mut best: Option<(f32, Vec3, Option<EntityId>, LineageId)> = None;
            for c in &self.colliders {
                if let Some((t, n)) =
                    ray_aabb(o, dir, c.center - c.half_extents, c.center + c.half_extents)
                    && t <= max_dist
                    && best.is_none_or(|(bt, _, _, _)| t < bt)
                {
                    best = Some((t, n, c.entity, c.lineage));
                }
            }
            best.map(|(t, n, entity, lineage)| RayHit3d {
                entity,
                distance: t,
                point: WorldPos3d::from_chunk_and_local_normalized(
                    ChunkCoord::ZERO,
                    o + dir * t,
                    self.chunk_size,
                ),
                normal: n,
                collider_id: entity.map_or(0, EntityId::raw),
                lineage,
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

        fn overlap_sphere3d_slice(
            &self,
            _center: WorldPos3d,
            _radius: f32,
            _mask: u32,
            _out: &mut [OverlapHit3d],
        ) -> usize {
            0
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

    fn ray_aabb(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> Option<(f32, Vec3)> {
        let mut tmin = 0.0_f32;
        let mut tmax = f32::INFINITY;
        let mut hit_n = Vec3::Y;
        for axis in 0..3 {
            let dir = d[axis];
            if dir.abs() < 1e-8 {
                if o[axis] < min[axis] || o[axis] > max[axis] {
                    return None;
                }
                continue;
            }
            let inv = 1.0 / dir;
            let mut t1 = (min[axis] - o[axis]) * inv;
            let mut t2 = (max[axis] - o[axis]) * inv;
            let mut n = Vec3::ZERO;
            n[axis] = if dir >= 0.0 { -1.0 } else { 1.0 };
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            if t1 > tmin {
                tmin = t1;
                hit_n = n;
            }
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
        (tmin > 0.0).then_some((tmin, hit_n))
    }

    #[test]
    fn vertical_floating_origin_offsets_fog_height_and_camera3d_interpolates_subtick_alpha() {
        let mut world = World::new(21, 60, SimRole::Standalone);
        let env = Environment3d {
            fog_height: 25.0,
            fog_density: 0.04,
            ..Environment3d::default()
        };
        let dummy_cam = Camera {
            view: Mat4::IDENTITY,
            projection: perspective(60.0_f32.to_radians(), 1.0, 0.1),
            eye: Vec3::ZERO,
        };

        let origin_zero = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
        let f_zero = build_frame_input(
            &world,
            None,
            None,
            &origin_zero,
            dummy_cam,
            0,
            false,
            0.0,
            16.0,
            &env,
        );
        assert!((f_zero.fog.height - 25.0).abs() < 1e-5);

        let origin_up = FloatingOriginTracker::new(ChunkCoord::new(0, 3, 0), 32.0);
        let f_up = build_frame_input(
            &world, None, None, &origin_up, dummy_cam, 0, false, 0.0, 16.0, &env,
        );
        assert!(
            (f_up.fog.height - (25.0 - 96.0)).abs() < 1e-5,
            "expected vertical origin y=+3 chunks to shift fog height to -71.0, got {}",
            f_up.fog.height
        );

        let origin_down = FloatingOriginTracker::new(ChunkCoord::new(0, -2, 0), 32.0);
        let f_down = build_frame_input(
            &world,
            None,
            None,
            &origin_down,
            dummy_cam,
            0,
            false,
            0.0,
            16.0,
            &env,
        );
        assert!(
            (f_down.fog.height - (25.0 + 64.0)).abs() < 1e-5,
            "expected vertical origin y=-2 chunks to shift fog height to 89.0, got {}",
            f_down.fog.height
        );

        // GPU SceneExtractor test for moving vs static Camera3d sub-tick interpolation.
        let Ok(gpu) = RenderDevice::new_headless() else {
            eprintln!("skipping Camera3d extractor GPU part: no wgpu adapter available");
            return;
        };
        let mut scene = Scene::new(&gpu.device, &gpu.queue);
        let mut extractor =
            SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).expect("SceneExtractor::new");
        let interp = PoseInterpolator::default();
        let mut decal_atlas = DecalAtlasRegistry::new();
        let mut assets = AssetSource::new();
        let settings = sgl_3d::settings::Settings::default();

        let moving_cam = world.reserve_entity();
        world.queue_spawn(
            moving_cam,
            None,
            EntityFlags::DEFAULT_ACTOR,
            SymbolId::EMPTY,
        );
        let static_cam = world.reserve_entity();
        world.queue_spawn(
            static_cam,
            None,
            EntityFlags::DEFAULT_STATIC,
            SymbolId::EMPTY,
        );
        world.flush_commands();

        world
            .insert_component(
                moving_cam,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 2.0, 10.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                moving_cam,
                Camera3d {
                    priority: 10,
                    active: true,
                    ..Default::default()
                },
            )
            .unwrap();

        let f0 = extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin_zero,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                0.016,
                16.67,
            )
            .expect("extract tick 0");
        assert!((f0.camera.eye - Vec3::new(0.0, 2.0, 10.0)).length() < 1e-4);

        // Advance simulation tick and move camera by (-4, 0, -4) -> alpha=0.5 must yield midpoint!
        world.step();
        world
            .insert_component(
                moving_cam,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(4.0, 2.0, 6.0),
                    ..Default::default()
                },
            )
            .unwrap();

        let f_half = extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin_zero,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
                0.5,
                [128, 128],
                0.032,
                16.67,
            )
            .expect("extract alpha=0.5");
        assert!(
            (f_half.camera.eye - Vec3::new(2.0, 2.0, 8.0)).length() < 1e-4,
            "moving Camera3d at alpha=0.5 must interpolate to (2, 2, 8), got {:?}",
            f_half.camera.eye
        );
        assert!(!f_half.camera_cut);

        let f_quarter = extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin_zero,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
                0.25,
                [128, 128],
                0.036,
                16.67,
            )
            .expect("extract alpha=0.25");
        assert!(
            (f_quarter.camera.eye - Vec3::new(1.0, 2.0, 9.0)).length() < 1e-4,
            "moving Camera3d at alpha=0.25 must interpolate to (1, 2, 9), got {:?}",
            f_quarter.camera.eye
        );

        // Activate higher-priority STATIC camera -> alpha=0.5 must NOT interpolate!
        world
            .insert_component(
                static_cam,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 3.0, 12.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                static_cam,
                Camera3d {
                    priority: 20,
                    active: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let fs0 = extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin_zero,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                0.048,
                16.67,
            )
            .expect("extract static tick 0");
        assert!((fs0.camera.eye - Vec3::new(0.0, 3.0, 12.0)).length() < 1e-4);

        world.step();
        world
            .insert_component(
                static_cam,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 3.0, 4.0),
                    ..Default::default()
                },
            )
            .unwrap();
        let fs_half = extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin_zero,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
                0.5,
                [128, 128],
                0.064,
                16.67,
            )
            .expect("extract static alpha=0.5");
        assert!(
            (fs_half.camera.eye - Vec3::new(0.0, 3.0, 4.0)).length() < 1e-4,
            "STATIC Camera3d must snap directly to (0, 3, 4) even at alpha=0.5, got {:?}",
            fs_half.camera.eye
        );
    }

    #[test]
    fn pick_pixel_with_world_picks_colliderless_mesh3d_and_annotated_overlay_draws_velocity_and_zones()
     {
        let mut world = World::new(33, 60, SimRole::Standalone);
        let prop = world.reserve_entity();
        world.queue_spawn(prop, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        world.flush_commands();
        world.set_entity_lineage(prop, LineageId(404));
        world
            .insert_component(
                prop,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 0.5, 0.0),
                    scale: Vec3::splat(1.2),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                prop,
                Mesh3d {
                    primitive_kind: 0,
                    base_color: Vec4::new(0.9, 0.4, 0.2, 1.0),
                    ..Default::default()
                },
            )
            .unwrap();

        let pose = AgentCameraPose {
            eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 5.0)),
            look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
            ..Default::default()
        };

        // Background wall collider behind the collider-less prop (`z = -4.0` vs prop at `z = 0.0`).
        let mut spatial = TestSpatial {
            chunk_size: 32.0,
            colliders: vec![ColliderBox {
                entity: None,
                lineage: LineageId(10),
                center: Vec3::new(0.0, 0.5, -4.0),
                half_extents: Vec3::new(4.0, 4.0, 0.5),
            }],
        };

        let legacy_hit = pick_pixel(64, 64, 128, 128, &pose, &spatial).expect("legacy wall hit");
        assert_eq!(legacy_hit.entity, None);
        assert_eq!(legacy_hit.lineage, LineageId(10));

        let world_hit = pick_pixel_with_world(64, 64, 128, 128, &pose, &spatial, &world)
            .expect("collider-less Mesh3d hit");
        assert_eq!(world_hit.entity, Some(prop));
        assert_eq!(world_hit.lineage, LineageId(404));
        assert_eq!(world_hit.material, "lineage_404");
        assert!(
            (world_hit.world_pos.local.z - 0.6).abs() < 0.05,
            "expected front face of 1.2m box near z=0.6, got {:?}",
            world_hit.world_pos
        );
        assert!(
            world_hit.normal.z > 0.95,
            "expected +Z normal on front box face, got {:?}",
            world_hit.normal
        );

        // Closer collider in front (`z = 2.5`) must still win over the collider-less prop behind it.
        let blocker = world.reserve_entity();
        world.queue_spawn(blocker, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
        world.flush_commands();
        spatial.colliders.push(ColliderBox {
            entity: Some(blocker),
            lineage: LineageId(55),
            center: Vec3::new(0.0, 0.5, 2.5),
            half_extents: Vec3::splat(0.5),
        });
        let blocked_hit = pick_pixel_with_world(64, 64, 128, 128, &pose, &spatial, &world)
            .expect("foreground collider hit");
        assert_eq!(blocked_hit.entity, Some(blocker));
        assert_eq!(blocked_hit.lineage, LineageId(55));

        // Remove foreground blocker and verify `draw_annotated_overlay` renders Mover3d velocity arrows & @zone wireframes.
        spatial.colliders.pop();
        let mut base_img = vec![10_u8; 128 * 128 * 4];
        for px in base_img.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut plain_overlay = base_img.clone();
        let _ = draw_annotated_overlay(
            &mut plain_overlay,
            128,
            128,
            &world,
            Some(&spatial),
            &pose,
            32.0,
            &[],
            &[],
            false,
        );

        world
            .insert_component(
                prop,
                Mover3d {
                    velocity: Vec3::new(5.0, 1.5, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut vel_overlay = base_img.clone();
        let _ = draw_annotated_overlay(
            &mut vel_overlay,
            128,
            128,
            &world,
            Some(&spatial),
            &pose,
            32.0,
            &[],
            &[],
            false,
        );
        let cyan_vel_pixels = vel_overlay
            .as_chunks::<4>()
            .0
            .iter()
            .zip(plain_overlay.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b && a[0] == 40 && a[1] == 240 && a[2] == 190)
            .count();
        assert!(
            cyan_vel_pixels >= 8,
            "expected Mover3d velocity arrow pixels [40, 240, 190], got {cyan_vel_pixels}"
        );

        let zones = [
            ObserveZoneMarker {
                label: "spawn_box".into(),
                center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(-1.0, 0.5, 0.0)),
                half_extents: Vec3::new(0.8, 0.8, 0.8),
                cylinder: false,
            },
            ObserveZoneMarker {
                label: "@goal_ring".into(),
                center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(1.2, 0.5, 0.0)),
                half_extents: Vec3::new(0.7, 0.9, 0.7),
                cylinder: true,
            },
        ];
        let mut zone_overlay = base_img;
        let _ = draw_annotated_overlay(
            &mut zone_overlay,
            128,
            128,
            &world,
            Some(&spatial),
            &pose,
            32.0,
            &[],
            &zones,
            false,
        );
        let added_zone_pixels = zone_overlay
            .as_chunks::<4>()
            .0
            .iter()
            .zip(vel_overlay.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            added_zone_pixels >= 40,
            "expected @zone wireframes + badges to add >=40 pixels, got {added_zone_pixels}"
        );
    }

    #[test]
    fn director_outline_isolates_primary_from_agent_view_and_before_after_and_pip_update() {
        let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
            Ok(b) => b,
            Err(err) => {
                eprintln!(
                    "skipping headless GPU outline/BeforeAfter/PiP test: no wgpu adapter ({err})"
                );
                return;
            }
        };

        let mut world = World::new(99, 60, SimRole::Standalone);
        world.set_tuner(Environment3d {
            procedural_sky: false,
            backdrop_color: Vec3::new(0.02, 0.02, 0.03),
            dynamic_gi: false,
            ..Environment3d::default()
        });

        let cam_e = world.reserve_entity();
        world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        let sun_e = world.reserve_entity();
        world.queue_spawn(sun_e, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
        let box_e = world.reserve_entity();
        world.queue_spawn(box_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        let second_box = world.reserve_entity();
        world.queue_spawn(
            second_box,
            None,
            EntityFlags::DEFAULT_ACTOR,
            SymbolId::EMPTY,
        );
        world.flush_commands();

        world
            .insert_component(
                cam_e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 0.5, 5.0),
                    rotation: Quat::IDENTITY,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(cam_e, Camera3d::default()).unwrap();

        world
            .insert_component(
                sun_e,
                WorldTransform3d {
                    rotation: Quat::from_euler(glam::EulerRot::YXZ, 0.4, -0.7, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(sun_e, DirectionalLight3d::default())
            .unwrap();

        world
            .insert_component(
                box_e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(0.0, 0.5, 0.0),
                    scale: Vec3::splat(1.5),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                box_e,
                Mesh3d {
                    primitive_kind: 0,
                    base_color: Vec4::new(0.25, 0.45, 0.85, 1.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                second_box,
                WorldTransform3d {
                    local_position: Vec3::new(1.9, 0.5, 0.0),
                    scale: Vec3::splat(0.65),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(second_box, Mesh3d::default())
            .unwrap();

        let same_pose = AgentCameraPose {
            eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 5.0)),
            look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
            ..Default::default()
        };

        // 1. Render baseline PrimaryView & AgentView without outline.
        let primary_plain = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("primary plain");
        assert!(
            bridge.extractor.instance_for_entity(box_e).is_some(),
            "SceneExtractor::instance_for_entity must resolve rendered box"
        );
        let agent_plain_out = bridge
            .observe_view(
                &world,
                None,
                &same_pose,
                ObservePreset::Single,
                128,
                128,
                &[ObserveChannel::Rgb],
                &[],
            )
            .expect("agent plain");
        let agent_plain = image::load_from_memory(agent_plain_out.channels.get("rgb").unwrap())
            .expect("decode agent plain")
            .into_rgba8()
            .into_raw();

        // 2. Both boxes are outlined on PrimaryView while AgentView stays clean.
        let style = |selection| sgl_3d::Outline {
            selection,
            visible_color: [1.0, 0.9, 0.05, 1.0],
            hidden_color: [0.1, 0.8, 1.0, 0.5],
            width: 5.0,
        };
        bridge.set_director_outline([box_e, second_box], style);
        bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("primary outlined");
        // Steady-state second outlined frame (reuses `director_selection_id` without `set_selection`).
        let primary_outlined_2 = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("primary outlined steady");
        let changed_pixels = |frame: &[u8], columns: std::ops::Range<usize>| {
            primary_plain
                .as_chunks::<4>()
                .0
                .iter()
                .zip(frame.as_chunks::<4>().0)
                .enumerate()
                .filter(|(i, (a, b))| {
                    columns.contains(&(i % 128))
                        && a[..3].iter().zip(&b[..3]).any(|(a, b)| a.abs_diff(*b) > 60)
                })
                .count()
        };
        let first_changes = changed_pixels(&primary_outlined_2, 0..90);
        let second_changes = changed_pixels(&primary_outlined_2, 90..128);
        assert!(
            first_changes >= 100 && second_changes >= 100,
            "both boxes must show a visible outline, got {first_changes} and {second_changes} changed pixels"
        );

        let agent_during_outline_out = bridge
            .observe_view(
                &world,
                None,
                &same_pose,
                ObservePreset::Single,
                128,
                128,
                &[ObserveChannel::Rgb],
                &[],
            )
            .expect("agent during outline");
        let agent_during_outline =
            image::load_from_memory(agent_during_outline_out.channels.get("rgb").unwrap())
                .expect("decode agent during outline")
                .into_rgba8()
                .into_raw();
        let agent_outline_leak_px = agent_plain
            .as_chunks::<4>()
            .0
            .iter()
            .zip(agent_during_outline.as_chunks::<4>().0.iter())
            .filter(|(a, b)| {
                (i32::from(a[0]) - i32::from(b[0])).abs() > 60
                    || (i32::from(a[1]) - i32::from(b[1])).abs() > 60
            })
            .count();
        assert_eq!(
            agent_outline_leak_px, 0,
            "Director outline must NEVER leak into AgentView"
        );

        bridge.set_director_outline([box_e], style);
        let primary_one_outline = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("primary with one outline");
        assert!(changed_pixels(&primary_one_outline, 0..90) >= 100);
        assert_eq!(changed_pixels(&primary_one_outline, 90..128), 0);

        bridge.clear_director_outline();
        let primary_cleared = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("primary cleared");
        assert_eq!(
            changed_pixels(&primary_cleared, 0..128),
            0,
            "clear_director_outline must restore clean PrimaryView"
        );

        // 3. ObservePreset::BeforeAfter comparison sheet (`3*w × h`):
        //    First capture Single at 96x64, then move/recolor `box_e`, then observe BeforeAfter!
        let _ = bridge
            .observe_view(
                &world,
                None,
                &same_pose,
                ObservePreset::Single,
                96,
                64,
                &[ObserveChannel::Rgb],
                &[],
            )
            .expect("baseline 96x64 Single");
        assert!(
            matches!(bridge.last_agent_rgba, Some((96, 64, ref buf)) if buf.len() == 96 * 64 * 4)
        );

        world.step();
        world
            .insert_component(
                box_e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(1.3, 0.5, 0.0),
                    scale: Vec3::splat(1.5),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                box_e,
                Mesh3d {
                    primitive_kind: 0,
                    base_color: Vec4::new(0.95, 0.25, 0.15, 1.0),
                    ..Default::default()
                },
            )
            .unwrap();

        let zone = ObserveZoneMarker {
            label: "stage".into(),
            center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
            half_extents: Vec3::splat(2.0),
            cylinder: false,
        };
        let ba_out = bridge
            .observe_view_with_hud_and_zones(
                &world,
                None,
                &same_pose,
                ObservePreset::BeforeAfter,
                96,
                64,
                &[ObserveChannel::Rgb, ObserveChannel::Annotated],
                &[],
                false,
                &[zone],
            )
            .expect("BeforeAfter observe_view");
        assert_eq!((ba_out.width, ba_out.height), (96 * 3, 64));

        let ba_img = image::load_from_memory(ba_out.channels.get("rgb").unwrap())
            .expect("decode BeforeAfter rgb")
            .into_rgba8();
        assert_eq!((ba_img.width(), ba_img.height()), (288, 64));

        // Verify the DIFF×4 third (`x in 192..288`, below the header row `y >= 16`) highlights the scene change!
        let mut lit_diff_pixels = 0usize;
        let mut before_after_differ_pixels = 0usize;
        for y in 16..64 {
            for x in 0..96 {
                let b = ba_img.get_pixel(x, y).0;
                let a = ba_img.get_pixel(x + 96, y).0;
                let d = ba_img.get_pixel(x + 192, y).0;
                if b != a {
                    before_after_differ_pixels += 1;
                }
                if d[0] > 40 || d[1] > 40 || d[2] > 40 {
                    lit_diff_pixels += 1;
                }
            }
        }
        assert!(
            before_after_differ_pixels > 100 && lit_diff_pixels > 100,
            "BeforeAfter sheet must show BEFORE!=AFTER ({before_after_differ_pixels}) and lit DIFFx4 pixels ({lit_diff_pixels})"
        );

        // 4. `update_agent_pip_texture` downsamples/resamples to 240x135 and reuses the single handle without leaking!
        let (lw, lh, last_rgba) = bridge.last_agent_rgba.clone().expect("last_agent_rgba");
        let h1 = bridge
            .update_agent_pip_texture(&last_rgba, lw, lh, None)
            .expect("initial PiP upload");
        {
            let tex1 = bridge.assets_2d.get(h1).expect("PiP texture in assets_2d");
            assert_eq!(
                (tex1.width, tex1.height),
                (AGENT_PIP_WIDTH, AGENT_PIP_HEIGHT)
            );
            assert_eq!(
                tex1.rgba.len(),
                (AGENT_PIP_WIDTH * AGENT_PIP_HEIGHT * 4) as usize
            );
        }

        // Downsample a larger 480x270 solid green buffer into existing handle `Some(h1)`.
        let mut green_hd = vec![0_u8; 480 * 270 * 4];
        for px in green_hd.as_chunks_mut::<4>().0 {
            *px = [20, 220, 60, 255];
        }
        let h2 = bridge
            .update_agent_pip_texture(&green_hd, 480, 270, Some(h1))
            .expect("in-place PiP update");
        assert_eq!(
            h2, h1,
            "update_agent_pip_texture must reuse existing handle"
        );
        {
            let tex2 = bridge.assets_2d.get(h2).expect("updated PiP texture");
            assert_eq!((tex2.width, tex2.height), (240, 135));
            assert_eq!(&tex2.rgba[0..4], &[20, 220, 60, 255]);
        }

        // Even passing `existing = None` again must reuse the canonical PiP handle without leaking slots.
        let h3 = bridge
            .update_agent_pip_texture(&green_hd, 480, 270, None)
            .expect("deduped PiP update");
        assert_eq!(
            h3, h1,
            "update_agent_pip_texture(None) must not leak new handles"
        );
    }
}
