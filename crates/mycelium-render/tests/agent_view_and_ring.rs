//! Tests for `AgentView` (`Single`, `Turntable4`, `OrthoTopMap`, `Annotated` occlusion culling,
//! `Depth`/`Normal`/`Segmentation`), `PrimaryView` isolation (`REN-11`), `TripleStagingRing`
//! 10-frame reuse without buffer reallocation (`CAP-1`), and `pick_pixel` (`REN-12`).

#![cfg(feature = "render-3d")]

use glam::{Quat, Vec2, Vec3, Vec4};
use mycelium_api::sgl_physics::{Contacts, MoverState, Unanswered};
use mycelium_api::{
    Camera3d, DirectionalLight3d, Environment3d, GroundHit3d, Mesh3d, Mover2d, Mover3d,
    OverlapHit3d, RayHit3d, SimRole, SpatialQueryBackend, SphereCastHit3d, WorldHost, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_render::{
    AgentCameraPose, ObserveChannel, ObservePinMarker, ObservePreset, RenderBridge,
    TripleStagingRing, pick_pixel,
};
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId, SymbolId};

struct MockBox {
    entity: EntityId,
    lineage: LineageId,
    center: Vec3,
    half_extents: Vec3,
}

struct MockSpatialBackend {
    chunk_size: f32,
    boxes: Vec<MockBox>,
}

impl SpatialQueryBackend for MockSpatialBackend {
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
        let origin_abs = origin.relative_to(ChunkCoord::ZERO, self.chunk_size);
        let mut best: Option<(f32, Vec3, EntityId, LineageId)> = None;
        for b in &self.boxes {
            if let Some((t, n)) = ray_aabb(
                origin_abs,
                dir,
                b.center - b.half_extents,
                b.center + b.half_extents,
            ) && t <= max_dist
                && best.is_none_or(|(bt, _, _, _)| t < bt)
            {
                best = Some((t, n, b.entity, b.lineage));
            }
        }
        best.map(|(t, n, entity, lineage)| RayHit3d {
            entity: Some(entity),
            distance: t,
            point: WorldPos3d::from_chunk_and_local_normalized(
                ChunkCoord::ZERO,
                origin_abs + dir * t,
                self.chunk_size,
            ),
            normal: n,
            collider_id: entity.raw(),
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

fn spawn_box(
    world: &mut World,
    pos: Vec3,
    scale: Vec3,
    color: Vec4,
    lineage: LineageId,
) -> EntityId {
    let e = world.reserve_entity();
    world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world.set_entity_lineage(e, lineage);
    world
        .insert_component(
            e,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: pos,
                scale,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            e,
            Mesh3d {
                primitive_kind: 0,
                base_color: color,
                ..Default::default()
            },
        )
        .unwrap();
    e
}

#[test]
fn agent_view_presets_annotated_culling_primary_isolation_and_pick_pixel() {
    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping agent_view_and_ring test: no wgpu adapter ({err})");
            return;
        }
    };
    assert!(!bridge.agent_view_active());
    assert_eq!(bridge.agent_view_staging_allocations(), None);

    let mut world = World::new(11, 60, SimRole::Standalone);
    world.set_tuner(Environment3d {
        procedural_sky: true,
        dynamic_gi: false,
        ..Environment3d::default()
    });

    // Primary camera at chunk (0, 0, 0), pos (0, 2, 6).
    let cam_e = world.reserve_entity();
    world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let sun_e = world.reserve_entity();
    world.queue_spawn(sun_e, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            cam_e,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(0.0, 2.0, 6.0),
                rotation: Quat::from_rotation_x(-0.25),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam_e, Camera3d::default()).unwrap();
    world
        .insert_component(
            sun_e,
            WorldTransform3d {
                rotation: Quat::from_euler(glam::EulerRot::YXZ, 0.5, -0.7, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun_e, DirectionalLight3d::default())
        .unwrap();

    // Visible center cube, wall, and an occluded cube hidden directly behind the wall from AgentView.
    let visible_box = spawn_box(
        &mut world,
        Vec3::new(0.0, 0.5, 0.0),
        Vec3::splat(1.4),
        Vec4::new(0.95, 0.3, 0.2, 1.0),
        LineageId(77),
    );
    let wall_box = spawn_box(
        &mut world,
        Vec3::new(3.0, 0.5, 1.5),
        Vec3::new(2.5, 2.5, 0.5),
        Vec4::new(0.3, 0.6, 0.9, 1.0),
        LineageId(88),
    );
    let occluded_box = spawn_box(
        &mut world,
        Vec3::new(3.6, 0.5, -2.0),
        Vec3::splat(1.0),
        Vec4::new(0.2, 0.95, 0.3, 1.0),
        LineageId(99),
    );

    let spatial = MockSpatialBackend {
        chunk_size: 32.0,
        boxes: vec![
            MockBox {
                entity: visible_box,
                lineage: LineageId(77),
                center: Vec3::new(0.0, 0.5, 0.0),
                half_extents: Vec3::splat(0.7),
            },
            MockBox {
                entity: wall_box,
                lineage: LineageId(88),
                center: Vec3::new(3.0, 0.5, 1.5),
                half_extents: Vec3::new(1.25, 1.25, 0.25),
            },
            MockBox {
                entity: occluded_box,
                lineage: LineageId(99),
                center: Vec3::new(3.6, 0.5, -2.0),
                half_extents: Vec3::splat(0.5),
            },
        ],
    };

    // 1. Render PrimaryView first and snapshot its pose/origin.
    let primary_before = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("primary render before");
    let primary_origin_before = bridge.origin.render_origin_chunk;

    // 2. Observe Single with all 5 channels + @pin_1 from an off-center AgentView.
    let agent_pose = AgentCameraPose {
        eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(1.5, 1.5, 6.0)),
        look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(1.5, 0.5, 0.0)),
        ..Default::default()
    };
    let pins = [ObservePinMarker {
        label: "1".into(),
        pos: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 1.4, 0.0)),
    }];
    let all_channels = [
        ObserveChannel::Rgb,
        ObserveChannel::Annotated,
        ObserveChannel::Depth,
        ObserveChannel::Normal,
        ObserveChannel::Segmentation,
    ];
    let single = bridge
        .observe_view(
            &world,
            Some(&spatial),
            &agent_pose,
            ObservePreset::Single,
            128,
            128,
            &all_channels,
            &pins,
        )
        .expect("observe_view Single");

    assert_eq!(single.width, 128);
    assert_eq!(single.height, 128);
    for ch in all_channels {
        let png_bytes = single.channels.get(ch.as_str()).expect("channel PNG");
        let img = image::load_from_memory(png_bytes).expect("decode channel PNG");
        assert_eq!(img.width(), 128);
        assert_eq!(img.height(), 128);
    }
    assert!(
        single.visible_entities.contains(&visible_box.raw()),
        "visible cube must be annotated"
    );
    assert!(
        single.visible_entities.contains(&wall_box.raw()),
        "wall must be annotated"
    );
    assert!(
        !single.visible_entities.contains(&occluded_box.raw()),
        "occluded cube behind wall must be culled from Annotated overlay"
    );

    // 3. Observe Turntable4 & OrthoTopMap presets.
    let turntable = bridge
        .observe_view(
            &world,
            Some(&spatial),
            &AgentCameraPose {
                eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 1.5, 5.0)),
                look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
                ..Default::default()
            },
            ObservePreset::Turntable4,
            128,
            128,
            &[ObserveChannel::Rgb, ObserveChannel::Annotated],
            &pins,
        )
        .expect("observe_view Turntable4");
    assert_eq!(turntable.width, 128);
    assert_eq!(turntable.height, 128);
    let tt_img =
        image::load_from_memory(turntable.channels.get("rgb").unwrap()).expect("turntable png");
    assert_eq!((tt_img.width(), tt_img.height()), (128, 128));

    let ortho = bridge
        .observe_view(
            &world,
            Some(&spatial),
            &agent_pose,
            ObservePreset::OrthoTopMap,
            128,
            128,
            &[ObserveChannel::Rgb, ObserveChannel::Annotated],
            &pins,
        )
        .expect("observe_view OrthoTopMap");
    let ortho_img =
        image::load_from_memory(ortho.channels.get("annotated").unwrap()).expect("ortho png");
    assert_eq!((ortho_img.width(), ortho_img.height()), (128, 128));

    // 4. PrimaryView camera chunk & rendered image remain untouched!
    assert_eq!(bridge.origin.render_origin_chunk, primary_origin_before);
    let primary_after = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("primary render after");
    assert_eq!(primary_before.len(), primary_after.len());
    let mean_diff: f32 = primary_before
        .iter()
        .zip(&primary_after)
        .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs() as f32)
        .sum::<f32>()
        / (primary_before.len() as f32);
    assert!(
        mean_diff < 8.0,
        "PrimaryView output must remain stable after AgentView calls, got mean_diff={mean_diff}"
    );

    // 5. pick_pixel resolves exact center entity (`visible_box`) & LineageId(77).
    let center_pose = AgentCameraPose {
        eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 5.0)),
        look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
        ..Default::default()
    };
    let picked = pick_pixel(64, 64, 128, 128, &center_pose, &spatial)
        .expect("center pixel must hit visible_box");
    assert_eq!(picked.entity, Some(visible_box));
    assert_eq!(picked.lineage, LineageId(77));
    assert!(
        (picked.normal.z - 1.0).abs() < 1e-4,
        "expected +Z normal, got {picked:?}"
    );

    // 6. TripleStagingRing cycles 10 frames across its 3 pre-allocated buffers without reallocating!
    bridge
        .set_agent_view_active(true, center_pose, 64, 64)
        .expect("activate AgentView");
    assert!(bridge.agent_view_active());
    let allocs_before = bridge
        .agent_view_staging_allocations()
        .expect("staging ring allocated");

    let mut captured_ids = Vec::new();
    for _ in 0..10 {
        let (_, frame_id) = bridge
            .render_primary_and_agent_offscreen(&world, 128, 128, 1.0)
            .expect("multiview render");
        assert!(frame_id.is_some());
        for (fid, rgba) in bridge.poll_agent_view_captures() {
            assert_eq!(rgba.len(), 64 * 64 * 4);
            captured_ids.push(fid);
        }
    }
    // Wait briefly via non-blocking poll retries until the remaining in-flight GPU slots finish.
    for _ in 0..200 {
        if captured_ids.len() == 10 {
            break;
        }
        for (fid, rgba) in bridge.poll_agent_view_captures() {
            assert_eq!(rgba.len(), 64 * 64 * 4);
            captured_ids.push(fid);
        }
        std::thread::yield_now();
    }
    assert_eq!(captured_ids.len(), 10, "all 10 frames must drain cleanly");
    assert_eq!(
        bridge.agent_view_staging_allocations(),
        Some(allocs_before),
        "TripleStagingRing must never reallocate buffers in steady state"
    );

    // Direct TripleStagingRing test across 10 texture copies verifying zero reallocations.
    let mut ring = TripleStagingRing::new(&bridge.device.device, 32, 32);
    assert_eq!(ring.allocations(), 3);
    assert_eq!(ring.free_slots(), 3);
    let (tex, _) = bridge
        .device
        .create_offscreen_rgba8_target(32, 32, "ring-unit-tex");
    let mut drained = 0usize;
    for frame_id in 1..=10_u64 {
        if ring.free_slots() == 0 {
            while ring.free_slots() == 0 {
                drained += ring.poll_completed(&bridge.device.device).len();
                std::thread::yield_now();
            }
        }
        let mut enc = bridge
            .device
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        assert!(ring.encode_frame_copy(&mut enc, &tex, frame_id).is_some());
        bridge.device.queue.submit(Some(enc.finish()));
        ring.kick_async_maps();
        drained += ring.poll_completed(&bridge.device.device).len();
    }
    while ring.has_pending() {
        drained += ring.poll_completed(&bridge.device.device).len();
        std::thread::yield_now();
    }
    assert_eq!(drained, 10);
    assert_eq!(ring.allocations(), 3);
}
