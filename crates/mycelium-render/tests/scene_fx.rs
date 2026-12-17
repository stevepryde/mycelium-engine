#![cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]

use mycelium_api::{ChunkVisualMesh, WorldHost, prelude::*};
use mycelium_ecs::World;
use mycelium_render::{
    AgentCameraPose, AssetSource, CinematicCaptureConfig, CinematicCapturer, ObserveChannel,
    ObservePreset, RenderBridge, graphics_settings_to_sgl,
};

fn spawn(world: &mut World, pos: Vec3) -> EntityId {
    let id = world.reserve_entity();
    world.queue_spawn(id, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            id,
            WorldTransform3d {
                local_position: pos,
                ..Default::default()
            },
        )
        .unwrap();
    id
}

fn setup() -> (World, RenderBridge) {
    let mut world = World::new(11, 60, SimRole::Standalone);
    let cam = spawn(&mut world, Vec3::Z * 4.);
    world.insert_component(cam, Camera3d::default()).unwrap();
    world.set_tuner(GraphicsSettings3d::low());
    world.set_tuner(Environment3d {
        procedural_sky: false,
        dynamic_gi: false,
        backdrop_color: Vec3::ZERO,
        ..Default::default()
    });
    let mut b = RenderBridge::new_headless(64, 64, 32.).unwrap();
    b.frame_time_ms = 16.;
    (world, b)
}

fn render(b: &mut RenderBridge, w: &World) -> Vec<u8> {
    b.render_offscreen_rgba8(w, 64, 64, 1.).unwrap()
}
fn red(rgba: &[u8]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > p[1].saturating_add(40))
        .count()
}

#[test]
fn particle_bursts_wait_for_primary_and_survive_origin_changes() {
    use sgl_3d::SceneError;
    let (mut w, mut b) = setup();
    let pool = spawn(&mut w, Vec3::new(0.1, 0., 0.));
    w.insert_component(
        pool,
        ParticlePool3d {
            size: 0.65,
            gravity: Vec3::ZERO,
            color: Vec4::new(8., 0., 0., 1.),
            ..Default::default()
        },
    )
    .unwrap();
    for x in [-1., 1.] {
        let id = spawn(&mut w, Vec3::X * x);
        w.insert_component(
            id,
            ParticleBurst3d {
                count: 1,
                serial: 1,
                ..Default::default()
            },
        )
        .unwrap();
    }
    b.precompile_blocking(&w, 64, 64).unwrap();
    b.scene.step_particles(0., None).unwrap();
    b.observe_view(
        &w,
        None,
        &AgentCameraPose::default(),
        ObservePreset::Single,
        64,
        64,
        &[ObserveChannel::Rgb],
        &[],
    )
    .unwrap();
    b.scene.step_particles(0., None).unwrap();
    b.set_presentation_state(true, false);
    assert_eq!(red(&render(&mut b, &w)), 0);
    b.set_presentation_state(false, false);
    b.sync_scene_fx(&w, 0.016).unwrap();
    assert!(matches!(
        b.scene.step_particles(0., None),
        Err(SceneError::ParticleStepPending)
    ));
    let first = red(&render(&mut b, &w));
    assert!(first > 10, "no visible burst");
    let delta = b.origin.update(ChunkCoord::new(4, 0, 0)).unwrap();
    b.move_origin(delta).unwrap();
    b.sync_scene_fx(&w, 0.016).unwrap();
    assert!(
        red(&render(&mut b, &w)) > first * 3 / 2,
        "lost a burst on rebase"
    );
    let invalid = spawn(&mut w, Vec3::splat(100.));
    w.insert_component(
        invalid,
        ParticleBurst3d {
            count: 1,
            ..Default::default()
        },
    )
    .unwrap();
    b.precompiler
        .request(mycelium_render::PrecompileMode::LoadingGate);
    b.sync_scene_fx(&w, 0.016).unwrap();
    b.scene.step_particles(0., None).unwrap();
    b.precompile_blocking(&w, 64, 64).unwrap();
    render(&mut b, &w);
    w.despawn_immediate(pool);
    b.sync_scene_fx(&w, 0.016).unwrap();
    assert!(matches!(
        b.scene.step_particles(0., None),
        Err(SceneError::MissingParticlePool)
    ));
}

#[test]
fn textured_fields_render_change_and_detach() {
    let (mut w, mut b) = setup();
    w.set_tuner(GraphicsSettings3d {
        atmosphere: true,
        fog_fields: true,
        ..GraphicsSettings3d::medium()
    });
    w.set_tuner(Environment3d {
        atmosphere: true,
        fog_density: 0.,
        fog_length: 12.,
        procedural_sky: false,
        dynamic_gi: false,
        backdrop_color: Vec3::ZERO,
        ..Default::default()
    });
    let id = spawn(&mut w, Vec3::ZERO);
    let mut counts = Vec::new();
    for pattern in 0..4 {
        w.insert_component(
            id,
            FogField3d {
                pattern,
                phase: pattern as f32,
                emission: Vec3::X * 12.,
                ..Default::default()
            },
        )
        .unwrap();
        let pixels = red(&render(&mut b, &w));
        assert!(pixels > 0, "pattern {pattern} invisible");
        counts.push(pixels);
    }
    counts.sort_unstable();
    counts.dedup();
    assert!(counts.len() > 1, "all fog masks identical");
    w.despawn_immediate(id);
    for _ in 0..4 {
        render(&mut b, &w);
    }
    assert_eq!(red(&render(&mut b, &w)), 0);
}

#[test]
fn procedural_ray_positions_follow_tracing_view() {
    use sgl_3d::RayDisplacement;
    let (mut w, mut b) = setup();
    w.set_tuner(GraphicsSettings3d {
        ray_traced_shadows: true,
        hardware_ray_tracing: false,
        ..GraphicsSettings3d::medium()
    });
    w.set_tuner(Environment3d {
        dynamic_gi: true,
        procedural_sky: false,
        ..Default::default()
    });
    let sun = spawn(&mut w, Vec3::ZERO);
    w.insert_component(sun, DirectionalLight3d::default())
        .unwrap();
    let id = spawn(&mut w, Vec3::ZERO);
    let path = "procedural/triangle";
    b.sync_procedural_models(
        1,
        Some(|visit| {
            visit(
                "procedural/triangle",
                &[(
                    String::new(),
                    ChunkVisualMesh {
                        positions: vec![[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.]],
                        indices: vec![0, 1, 2],
                        ray_displacement: true,
                        ..Default::default()
                    },
                )],
            )
        }),
    );
    w.insert_component(
        id,
        Mesh3d {
            asset: AssetId::from_path(path),
            primitive_kind: 3,
            ..Default::default()
        },
    )
    .unwrap();
    render(&mut b, &w);
    assert_eq!(
        b.instance_ray_displacement(id).unwrap(),
        RayDisplacement::Rest
    );
    b.set_instance_ray_positions(
        id,
        Some([[-1., -1., 0.], [1., -1., 0.], [0., 1., 0.5]].into()),
    )
    .unwrap();
    render(&mut b, &w);
    assert_eq!(
        b.instance_ray_displacement(id).unwrap(),
        RayDisplacement::Active
    );
    b.set_instance_ray_positions(id, None).unwrap();
    assert_eq!(
        b.instance_ray_displacement(id).unwrap(),
        RayDisplacement::Rest
    );
}

#[test]
fn private_multisample_still_preserves_hdr_and_integrates_shutter() {
    let (mut w, b) = setup();
    let id = spawn(&mut w, Vec3::ZERO);
    w.insert_component(
        id,
        Mesh3d {
            base_color: Vec4::new(0., 0., 0., 1.),
            emissive: Vec3::X * 4.,
            ..Default::default()
        },
    )
    .unwrap();
    let settings = graphics_settings_to_sgl(&GraphicsSettings3d::low());
    let config = CinematicCaptureConfig {
        width: 64,
        height: 64,
        samples: 2,
        shutter_seconds: None,
        aperture_radius: Some(0.01),
        focus_distance: Some(4.),
        export_hdr: true,
    };
    let mut capturer =
        CinematicCapturer::new(&b.device, AssetSource::new(), 32., settings, config).unwrap();
    let still = capturer.capture_still(&w, 0.).unwrap();
    assert_eq!(still.rgba8.len(), 64 * 64 * 4);
    assert!(red(&still.rgba8) > 10);
    let hdr = still.hdr_rgb.unwrap();
    assert_eq!(hdr.len(), 64 * 64);
    assert!(hdr.iter().any(|p| p[0] > 1. && p[0] > p[1]));
    assert!(b.extractor.instance_for_entity(id).is_none());
    let mut clip = CinematicCapturer::new(
        &b.device,
        AssetSource::new(),
        32.,
        settings,
        CinematicCaptureConfig {
            shutter_seconds: Some(0.02),

            ..config
        },
    )
    .unwrap();
    let mut green = w.fork();
    green
        .insert_component(
            id,
            Mesh3d {
                base_color: Vec4::new(0., 0., 0., 1.),
                emissive: Vec3::Y * 4.,
                ..Default::default()
            },
        )
        .unwrap();
    let mixed = pollster::block_on(
        clip.capture_sampled_async(0, 0., |t| Ok(if t < 0.01 { &w } else { &green })),
    )
    .unwrap();
    let centre = mixed.hdr_rgb.unwrap()[32 * 64 + 32];
    assert!(
        (centre[0] - 2.).abs() < 0.05 && (centre[1] - 2.).abs() < 0.05,
        "both samples must contribute: {centre:?}"
    );
    let mut times = Vec::new();
    let frames = pollster::block_on(clip.capture_clip_frames(1., 25, 2, |t| {
        times.push(t);
        Ok(&w)
    }))
    .unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(times.len(), 4);
    assert!(times.windows(2).all(|w| w[0] < w[1]));
    assert!(times[0] > 1. && times[1] < 1.02 && times[2] > 1.04 && times[3] < 1.06);
}
