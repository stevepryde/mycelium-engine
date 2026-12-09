//! Zero-steady-state heap allocation tests (`ARCH-4`, `REN-10`) using `CountingAllocator`.

use glam::{Quat, Vec3};
use mycelium_api::{AudioEmitter3d, Camera3d, SimRole, WorldHost, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_render::{AudioBridge, FloatingOriginTracker, PoseInterpolator};
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};
use mycelium_test_alloc::{CountingAllocator, count_allocations};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

#[test]
fn steady_state_origin_pose_and_audio_sync_allocate_zero_bytes() {
    let mut world = World::new(1, 60, SimRole::Standalone);

    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let emitter = world.reserve_entity();
    world.queue_spawn(emitter, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let clip_id = AssetId(1);
    world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: ChunkCoord::new(10, 0, -5),
                local_position: Vec3::new(4.0, 2.0, 8.0),
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            emitter,
            WorldTransform3d {
                chunk: ChunkCoord::new(10, 0, -5),
                local_position: Vec3::new(9.0, 2.0, 8.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter,
            AudioEmitter3d {
                clip: clip_id,
                volume: 0.8,
                range: 25.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let mut origin = FloatingOriginTracker::new(ChunkCoord::new(10, 0, -5), 32.0);
    let interp = PoseInterpolator::default();
    let mut audio = AudioBridge::new_headless();
    audio.load_clip(clip_id, "ambient_hum", vec![1, 2, 3]);

    // Warm up internal maps & scratch buffers.
    for _ in 0..3 {
        audio.sync_from_world(&world, &origin);
    }

    let prev = WorldTransform3d {
        chunk: ChunkCoord::new(10, 0, -5),
        local_position: Vec3::new(4.0, 2.0, 8.0),
        ..Default::default()
    };
    let curr = WorldTransform3d {
        chunk: ChunkCoord::new(10, 0, -5),
        local_position: Vec3::new(5.5, 2.0, 8.0),
        ..Default::default()
    };

    let allocs = count_allocations(|| {
        for i in 0..100 {
            let _ = origin.update(ChunkCoord::new(10, 0, -5));
            let posed = interp.interpolate(
                &prev,
                &curr,
                origin.render_origin_chunk,
                origin.chunk_size,
                (i as f32) * 0.01,
            );
            audio.set_listener_pose(posed.position, posed.rotation);
            audio.sync_from_world(&world, &origin);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state origin/pose/audio sync must allocate 0 heap bytes, got {allocs}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn steady_state_scene_extractor_allocates_zero_bytes() {
    use mycelium_api::{DirectionalLight3d, Environment3d, Mesh3d, PointSpotLight3d};
    use mycelium_render::{RenderDevice, SceneExtractor};
    use sgl_3d::Scene;

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping SceneExtractor zero_alloc test: no wgpu adapter available");
        return;
    };

    let mut world = World::new(2, 60, SimRole::Standalone);
    world.set_tuner(Environment3d::default());

    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let actor = world.reserve_entity();
    world.queue_spawn(actor, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let static_prop = world.reserve_entity();
    world.queue_spawn(
        static_prop,
        None,
        EntityFlags::DEFAULT_STATIC,
        SymbolId::EMPTY,
    );
    let sun = world.reserve_entity();
    world.queue_spawn(sun, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    let lamp = world.reserve_entity();
    world.queue_spawn(lamp, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();

    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 2.0, 8.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            actor,
            WorldTransform3d {
                local_position: Vec3::new(1.0, 0.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            actor,
            Mesh3d {
                primitive_kind: 0,
                ..Default::default()
            },
        )
        .unwrap();

    world
        .insert_component(
            static_prop,
            WorldTransform3d {
                local_position: Vec3::new(-3.0, 0.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            static_prop,
            Mesh3d {
                primitive_kind: 1,
                ..Default::default()
            },
        )
        .unwrap();

    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_rotation_x(-0.7),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    world
        .insert_component(
            lamp,
            WorldTransform3d {
                local_position: Vec3::new(2.0, 2.0, 1.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(lamp, PointSpotLight3d::default())
        .unwrap();

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut extractor =
        SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).expect("SceneExtractor::new");
    let origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
    let interp = PoseInterpolator::default();

    // Warm up tracking maps and DDGI volume state.
    for _ in 0..3 {
        extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                1.0,
                [128, 128],
                0.016,
                16.67,
            )
            .expect("warmup extract");
    }

    let allocs = count_allocations(|| {
        for tick in 0..60 {
            let _ = extractor
                .extract(
                    &world,
                    &mut scene,
                    &gpu.device,
                    &gpu.queue,
                    &origin,
                    &interp,
                    (tick as f32) / 60.0,
                    [128, 128],
                    f64::from(tick) * 0.016,
                    16.67,
                )
                .expect("steady-state extract");
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state SceneExtractor::extract must allocate 0 heap bytes, got {allocs}"
    );
}
