//! Headless `sgl-3d` smoke test: stream chunk mesh + lit `Mesh3d` box + `DirectionalLight3d` +
//! `Camera3d`, cross 100 chunk boundaries (`3.2 km`) triggering `Scene::move_origin`, and render
//! non-black offscreen `Rgba8` frames (`REN-1`, `REN-2`, `REN-4`, `REN-5`).

#[cfg(feature = "render-3d")]
#[test]
fn headless_sgl3d_renders_lit_box_and_survives_100_chunk_origin_shifts() {
    use glam::{Quat, Vec3, Vec4};
    use mycelium_api::{
        Camera3d, ChunkVisualMesh, DirectionalLight3d, Environment3d, Mesh3d, SimRole, WorldHost,
        WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::{RenderBridge, prepare_chunk_visual_mesh};
    use mycelium_schema::{ChunkCoord, EntityFlags, LineageId, SymbolId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping headless_sgl3d_smoke: no wgpu adapter ({err})");
            return;
        }
    };

    let mut world = World::new(7, 60, SimRole::Standalone);
    world.set_tuner(Environment3d {
        procedural_sky: true,
        dynamic_gi: false,
        ..Environment3d::default()
    });

    // Camera looking slightly down at origin from (0, 2, 5).
    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    // Lit box at origin.
    let box_e = world.reserve_entity();
    world.queue_spawn(box_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    // Sun directional light.
    let sun = world.reserve_entity();
    world.queue_spawn(sun, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();

    let cam_rot = Quat::from_rotation_x(-0.35);
    world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(0.0, 2.0, 5.0),
                rotation: cam_rot,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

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
                base_color: Vec4::new(0.95, 0.35, 0.2, 1.0),
                ..Default::default()
            },
        )
        .unwrap();

    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_euler(glam::EulerRot::YXZ, 0.6, -0.8, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    // Stream a ground chunk quad at ChunkCoord(0, 0, 0).
    let chunk_mat = bridge.chunks.default_material();
    let ground_chunk = ChunkVisualMesh {
        chunk: ChunkCoord::ZERO,
        generation: 1,
        lineage: LineageId(1),
        positions: vec![
            [-10.0, 0.0, -10.0],
            [10.0, 0.0, -10.0],
            [10.0, 0.0, 10.0],
            [-10.0, 0.0, 10.0],
        ],
        normals: vec![[0.0, 1.0, 0.0]; 4],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        colors: vec![[140, 180, 120, 255]; 4],
        indices: vec![0, 2, 1, 0, 3, 2],
        base_color: [1.0; 4],
        roughness: 0.85,
        metallic: 0.0,
    };
    bridge
        .chunks
        .queue(prepare_chunk_visual_mesh(&ground_chunk, chunk_mat).expect("prepare ground chunk"));

    let frame1 = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render frame 1");
    assert_eq!(frame1.len(), 128 * 128 * 4);
    let non_black_1 = frame1
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 10 || px[1] > 10 || px[2] > 10)
        .count();
    assert!(
        non_black_1 > 500,
        "expected lit 3D frame to be non-black, got {non_black_1} lit pixels"
    );

    // Cross 100 chunk boundaries (3.2 km along +X), triggering `Scene::move_origin`.
    for step in (2..=100).step_by(2) {
        let far_chunk = ChunkCoord::new(step, 0, 0);
        world
            .insert_component(
                cam,
                WorldTransform3d {
                    chunk: far_chunk,
                    local_position: Vec3::new(0.0, 2.0, 5.0),
                    rotation: cam_rot,
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                box_e,
                WorldTransform3d {
                    chunk: far_chunk,
                    local_position: Vec3::new(0.0, 0.5, 0.0),
                    scale: Vec3::splat(1.5),
                    ..Default::default()
                },
            )
            .unwrap();

        if step == 100 {
            let far_ground = ChunkVisualMesh {
                chunk: far_chunk,
                ..ground_chunk.clone()
            };
            bridge.chunks.queue(
                prepare_chunk_visual_mesh(&far_ground, chunk_mat)
                    .expect("prepare far ground chunk"),
            );
        }

        let _ = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("render step");
    }

    assert_eq!(
        bridge.origin.render_origin_chunk,
        ChunkCoord::new(100, 0, 0)
    );

    let frame_far = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render frame at 3.2 km");
    let non_black_far = frame_far
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 10 || px[1] > 10 || px[2] > 10)
        .count();
    assert!(
        non_black_far > 500,
        "expected lit 3D frame at 3.2 km after move_origin to be non-black, got {non_black_far} lit pixels"
    );
}

#[cfg(not(feature = "render-3d"))]
#[test]
fn headless_2d_offscreen_renders_sprite() {
    use glam::{Vec2, Vec4};
    use mycelium_api::{SimRole, Sprite2d, Transform2d, WorldHost};
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, SymbolId};

    let mut bridge = match RenderBridge::new_headless(64, 64, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping headless_2d_offscreen_renders_sprite: no wgpu adapter ({err})");
            return;
        }
    };
    let mut world = World::new(1, 60, SimRole::Standalone);
    let e = world.reserve_entity();
    world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            e,
            Transform2d {
                position: Vec2::new(32.0, 32.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            e,
            Sprite2d {
                size: Vec2::splat(20.0),
                color: Vec4::new(0.2, 0.9, 0.4, 1.0),
                ..Default::default()
            },
        )
        .unwrap();

    let pixels = bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("2d render_offscreen_rgba8");
    assert_eq!(pixels.len(), 64 * 64 * 4);
    assert!(pixels.as_chunks::<4>().0.iter().any(|px| px[1] > 150));
}
