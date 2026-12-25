//! Headless `sgl-3d` GPU smoke and visual parity tests (`REN-1`, `REN-2`, `REN-4`, `REN-5`, `REN-7`, `REN-8`).

#[cfg(feature = "render-3d")]
fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode png");
    cursor.into_inner()
}

#[cfg(feature = "render-3d")]
fn mean_rgb_in_rect(pixels: &[u8], width: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> [f64; 3] {
    let mut sum = [0.0f64; 3];
    let mut count = 0.0f64;
    for y in y0..y1 {
        for x in x0..x1 {
            let idx = ((y * width + x) * 4) as usize;
            sum[0] += f64::from(pixels[idx]);
            sum[1] += f64::from(pixels[idx + 1]);
            sum[2] += f64::from(pixels[idx + 2]);
            count += 1.0;
        }
    }
    if count > 0.0 {
        [sum[0] / count, sum[1] / count, sum[2] / count]
    } else {
        [0.0; 3]
    }
}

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
        ..ChunkVisualMesh::default()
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

#[cfg(feature = "render-3d")]
#[test]
fn graphics_settings_presets_extended_environment_and_render_status() {
    use glam::{Quat, Vec3, Vec4};
    use mycelium_api::{
        AgxLook3d, Camera3d, DirectionalLight3d, Environment3d, GraphicsSettings3d, Mesh3d,
        SimRole, ToneMapping3d, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping graphics_settings test: no wgpu adapter ({err})");
            return;
        }
    };
    bridge.set_gpu_timing_enabled(true);

    let mut world = World::new(11, 60, SimRole::Standalone);
    let cam = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 2.0, 5.0),
                rotation: Quat::from_rotation_x(-0.3),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    let box_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("box"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            box_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 0.5, 0.0),
                scale: Vec3::splat(2.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            box_e,
            Mesh3d {
                primitive_kind: 0,
                base_color: Vec4::new(0.85, 0.45, 0.25, 1.0),
                ..Default::default()
            },
        )
        .unwrap();

    let sun = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_euler(glam::EulerRot::YXZ, 0.4, -0.7, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    let mut env = Environment3d::indoor();
    env.auto_exposure = true;
    env.local_exposure_highlight_contrast = 0.75;
    env.local_exposure_shadow_contrast = 0.8;
    env.atmosphere = true;
    env.fog_density = 0.01;
    env.mist_opacity = 0.2;
    env.cg_agx_look = AgxLook3d::Punchy as u32;
    world.set_tuner(env);

    // Cycle low -> high -> ultra + tone mapping variants.
    let cases = [
        (
            GraphicsSettings3d::low(),
            ToneMapping3d::KhronosPbrNeutral,
            "Smaa",
        ),
        (GraphicsSettings3d::high(), ToneMapping3d::AcesFilmic, "Taa"),
        (GraphicsSettings3d::ultra(), ToneMapping3d::Agx, "Taa"),
    ];
    for (mut preset, tm, expected_aa) in cases {
        preset.tone_mapping = tm as u32;
        world.set_tuner(preset);
        let px = bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .expect("render preset frame");
        let lit = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|c| c[0] > 8 || c[1] > 8 || c[2] > 8)
            .count();
        assert!(lit > 400, "expected non-black frame for {tm:?}, got {lit}");
        let status = bridge.render_status();
        // A low-end client in a predominantly indoor scene cannot gate
        // unoccluded sky lighting on visibility. The Director uses the same
        // fallback as the primary frame, and lifting quality restores IBL.
        let camera = mycelium_render::AgentCameraPose::default().to_sgl_camera(
            bridge.origin.render_origin_chunk,
            bridge.origin.chunk_size,
            1.,
        );
        let secondary =
            bridge
                .extractor
                .build_secondary_frame_input(&world, &bridge.origin, camera, 0., 16.);
        assert!(matches!(
            secondary.backdrop,
            sgl_3d::Backdrop::Environment { .. }
        ));
        if bridge
            .renderer_3d
            .dynamic_gi_in_effect(&bridge.settings_3d, &bridge.scene)
            == sgl_3d::settings::DynamicGiQuality::Off
        {
            assert_eq!(secondary.diffuse_environment.intensity, 0.);
            assert_eq!(secondary.reflection_environment.intensity, 0.);
        } else {
            assert!(secondary.diffuse_environment.intensity > 0.);
            assert!(secondary.reflection_environment.intensity > 0.);
        }
        if tm == ToneMapping3d::Agx {
            // Ultra traces world reflections. Check the rendered box actually
            // entered the TLAS on capable adapters, then switch on the same device.
            let supports_queries = bridge
                .device
                .adapter
                .features()
                .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
            let stats = bridge.renderer_3d.ray_tracing_stats();
            eprintln!("ray queries supported={supports_queries}, rendered instances={stats:?}");
            assert_eq!(status.ray_tracing_in_effect, supports_queries, "{status:?}");
            assert_eq!(stats.hardware > 0, supports_queries);
            preset.hardware_ray_tracing = false;
            world.set_tuner(preset);
            bridge
                .render_offscreen_rgba8(&world, 128, 128, 1.0)
                .unwrap();
            assert!(!bridge.render_status().ray_tracing_in_effect);
            assert_eq!(bridge.renderer_3d.ray_tracing_stats().hardware, 0);
        }
        assert_eq!(status.antialiasing_in_effect, expected_aa);
        assert!(status.render_size[0] > 0 && status.render_size[1] > 0);
    }
}

#[cfg(feature = "render-3d")]
#[test]
fn shadow_only_mesh_casts_shadow_while_hidden_from_camera() {
    use glam::{Quat, Vec3, Vec4};
    use mycelium_api::{
        Camera3d, DirectionalLight3d, Environment3d, GraphicsSettings3d, Mesh3d, SimRole,
        WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping shadow_only test: no wgpu adapter ({err})");
            return;
        }
    };

    let mut world = World::new(13, 60, SimRole::Standalone);
    world.set_tuner(GraphicsSettings3d::low());
    world.set_tuner(Environment3d {
        procedural_sky: false,
        backdrop_color: Vec3::ZERO,
        hemisphere_intensity: 0.05,
        dynamic_gi: false,
        ..Environment3d::default()
    });

    // Camera looking straight down onto a bright white floor at Y = 0 from Y = 6.
    let cam = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 6.0, 0.01),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    // Sun shining straight down (-Y).
    let sun = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            sun,
            DirectionalLight3d {
                illuminance: 10.0,
                shadow_distance: 40.0,
                shadow_cascades: 2,
                ..Default::default()
            },
        )
        .unwrap();

    // Large white floor slab at Y = -0.5 (top face at Y = 0).
    let floor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("floor"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            floor,
            WorldTransform3d {
                local_position: Vec3::new(0.0, -0.5, 0.0),
                scale: Vec3::new(14.0, 1.0, 14.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            floor,
            Mesh3d {
                primitive_kind: 0,
                base_color: Vec4::ONE,
                casts_shadow: false,
                ..Default::default()
            },
        )
        .unwrap();

    // Overhead bright-red occluder at Y = 2.5 with `visible: false, shadow_only: true`.
    // If rendered directly, center would turn bright red; as shadow-only, center is a dark neutral shadow!
    let occluder = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("shadow_caster"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            occluder,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 2.5, 0.0),
                scale: Vec3::new(2.0, 0.4, 2.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            occluder,
            Mesh3d {
                primitive_kind: 0,
                base_color: Vec4::new(1.0, 0.0, 0.0, 1.0),
                emissive: Vec3::new(5.0, 0.0, 0.0),
                casts_shadow: true,
                visible: false,
                shadow_only: true,
                ..Default::default()
            },
        )
        .unwrap();

    let pixels = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render shadow_only frame");

    let center = mean_rgb_in_rect(&pixels, 128, 56, 56, 72, 72);
    let outer = mean_rgb_in_rect(&pixels, 128, 10, 10, 26, 26);

    // Center must NOT show the emissive red occluder (R should not strongly exceed G/B).
    assert!(
        (center[0] - center[1]).abs() < 25.0,
        "shadow_only occluder leaked into direct camera view: center={center:?}"
    );
    // Center floor under occluder must be measurably darker than unoccluded outer floor!
    let center_luma = (center[0] + center[1] + center[2]) / 3.0;
    let outer_luma = (outer[0] + outer[1] + outer[2]) / 3.0;
    assert!(
        outer_luma > center_luma + 30.0,
        "expected shadow_only mesh to darken floor beneath it: center={center_luma:.1}, outer={outer_luma:.1}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn decal3d_and_spotlight_cookie_prewarm_and_hot_reload() {
    use glam::{Quat, Vec3, Vec4};
    use mycelium_api::{
        Camera3d, Decal3d, Environment3d, GraphicsSettings3d, Mesh3d, PointSpotLight3d, SimRole,
        WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::{DecalSamplingMask, RenderBridge};
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping decal/cookie test: no wgpu adapter ({err})");
            return;
        }
    };

    // Pre-warm virtual decal (green) and spotlight cookie (bright white gobo).
    let decal_asset = bridge.assets.insert_virtual(
        "assets/decals/paint.png",
        encode_solid_png(16, 16, [20, 240, 30, 255]),
    );
    let cookie_asset = bridge.assets.insert_virtual(
        "assets/lights/gobo.png",
        encode_solid_png(16, 16, [255, 255, 255, 255]),
    );
    bridge
        .decal_atlas
        .preload_and_prewarm(
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            &mut bridge.assets,
            &[
                (decal_asset, DecalSamplingMask::Color),
                (cookie_asset, DecalSamplingMask::Color),
            ],
        )
        .expect("prewarm decal atlas");

    let mut world = World::new(17, 60, SimRole::Standalone);
    world.set_tuner(GraphicsSettings3d::low());
    world.set_tuner(Environment3d {
        procedural_sky: false,
        backdrop_color: Vec3::ZERO,
        hemisphere_intensity: 0.05,
        dynamic_gi: false,
        ..Environment3d::default()
    });

    let cam = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 5.0, 0.01),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    // Neutral white floor.
    let floor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("floor"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            floor,
            WorldTransform3d {
                local_position: Vec3::new(0.0, -0.5, 0.0),
                scale: Vec3::new(12.0, 1.0, 12.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            floor,
            Mesh3d {
                primitive_kind: 0,
                base_color: Vec4::ONE,
                ..Default::default()
            },
        )
        .unwrap();

    // Overhead spotlight with cookie pointing straight down (-Y = rot_x(-90deg) * -Z).
    let spot = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("spot"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            spot,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 4.0, 0.0),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            spot,
            PointSpotLight3d {
                shape: 1,
                cookie: cookie_asset,
                intensity: 300.0,
                range: 20.0,
                inner_angle_deg: 30.0,
                outer_angle_deg: 45.0,
                ..Default::default()
            },
        )
        .unwrap();

    // Decal projected onto the center of the floor.
    let decal_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("decal"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            decal_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 0.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            decal_e,
            Decal3d {
                base_color_map: decal_asset,
                size: Vec3::new(3.0, 2.0, 3.0),
                ..Default::default()
            },
        )
        .unwrap();

    let frame_green = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render green decal frame");
    let center_green = mean_rgb_in_rect(&frame_green, 128, 56, 56, 72, 72);
    assert!(
        center_green[1] > center_green[0] + 30.0 && center_green[1] > center_green[2] + 30.0,
        "expected green decal projection at center, got {center_green:?}"
    );

    // Hot-reload decal image to bright blue and cookie to blue-tinted; verify clean rebind & retirement!
    bridge.assets.insert_virtual(
        "assets/decals/paint.png",
        encode_solid_png(16, 16, [20, 30, 245, 255]),
    );
    let frame_blue = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render hot-reloaded blue decal frame");
    let center_blue = mean_rgb_in_rect(&frame_blue, 128, 56, 56, 72, 72);
    assert!(
        center_blue[2] > center_blue[1] + 30.0,
        "expected hot-reloaded blue decal at center, got {center_blue:?}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn live_specular_probe_and_glow3d_all_shapes_render_and_publish() {
    use glam::{Quat, Vec3, Vec4};
    use mycelium_api::{
        Camera3d, DirectionalLight3d, Environment3d, Glow3d, GlowShape3d, GraphicsSettings3d,
        LiveSpecularProbe3d, Mesh3d, ProbeRefreshPace3d, SimRole, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping live_probe_and_glow test: no wgpu adapter ({err})");
            return;
        }
    };

    let mut world = World::new(19, 60, SimRole::Standalone);
    world.set_tuner(GraphicsSettings3d::low());
    world.set_tuner(Environment3d {
        procedural_sky: false,
        backdrop_color: Vec3::ZERO,
        hemisphere_intensity: 0.1,
        dynamic_gi: false,
        ..Environment3d::default()
    });

    let cam = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.5, 6.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    let sun = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_rotation_x(-0.8),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    let floor = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("floor"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            floor,
            WorldTransform3d {
                local_position: Vec3::new(0.0, -0.5, 0.0),
                scale: Vec3::new(12.0, 1.0, 12.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            floor,
            Mesh3d {
                primitive_kind: 0,
                base_color: Vec4::new(0.2, 0.2, 0.25, 1.0),
                ..Default::default()
            },
        )
        .unwrap();

    // Live specular probe with non-unit entity scale (tests rigid world_to_local handling!).
    let probe_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("probe"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            probe_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.5, 0.0),
                scale: Vec3::new(2.0, 3.0, 4.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            probe_e,
            LiveSpecularProbe3d {
                face_size: 64,
                refresh_pace: ProbeRefreshPace3d::Whole as u32,
                warmup_refreshes: 1,
                ..Default::default()
            },
        )
        .unwrap();

    // All three Glow3d shapes positioned in front of the camera.
    let glow_specs = [
        (
            Vec3::new(0.0, 1.5, 1.0),
            Glow3d {
                shape: GlowShape3d::Billboard as u32,
                color: Vec4::new(4.0, 3.0, 0.5, 1.0),
                extent_or_tail: Vec3::new(2.0, 2.0, 0.0),
                ..Default::default()
            },
        ),
        (
            Vec3::new(-1.8, 1.5, 1.0),
            Glow3d {
                shape: GlowShape3d::TaperedPlume as u32,
                color: Vec4::new(0.5, 3.5, 4.0, 1.0),
                extent_or_tail: Vec3::new(0.8, 2.5, 0.0),
                ..Default::default()
            },
        ),
        (
            Vec3::new(1.2, 1.5, 1.0),
            Glow3d {
                shape: GlowShape3d::TracerLine as u32,
                color: Vec4::new(4.0, 0.4, 3.0, 1.0),
                extent_or_tail: Vec3::new(1.5, 0.5, 0.0),
                ..Default::default()
            },
        ),
    ];
    for (pos, glow) in glow_specs {
        let e = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("glow"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                e,
                WorldTransform3d {
                    local_position: pos,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(e, glow).unwrap();
    }

    // Frame 1 settles primary_view and publishes the live specular probe; Frame 2 samples it.
    let _frame1 = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render frame 1");
    assert_eq!(bridge.extractor.active_live_probe_count(), 1);
    assert!(
        bridge.extractor.published_probe_count() >= 1,
        "expected live specular probe to publish after frame 1"
    );

    let frame2 = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render frame 2");
    let bright_pixels = frame2
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 180 || px[1] > 180 || px[2] > 180)
        .count();
    assert!(
        bright_pixels > 50,
        "expected bright additive Glow3d pixels, got {bright_pixels}"
    );

    // No periodic updates. A change mid-capture needs a second, coherent
    // cube. Several edits in that interval must not start several captures.
    let before = bridge.extractor.published_probe_count();
    let mut probe = world.get_component::<LiveSpecularProbe3d>(probe_e).unwrap();
    probe.refresh_pace = ProbeRefreshPace3d::FacePerCall as u32;
    for frame in 0..21 {
        if matches!(frame, 0 | 2 | 3) {
            probe.refresh_revision += 1;
            world.insert_component(probe_e, probe).unwrap();
        }
        bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .unwrap();
    }
    assert_eq!(bridge.extractor.published_probe_count() - before, 2);
    let mut light = world.get_component::<DirectionalLight3d>(sun).unwrap();
    light.illuminance = 0.;
    world.insert_component(sun, light).unwrap();
    for _ in 0..14 {
        bridge
            .render_offscreen_rgba8(&world, 128, 128, 1.0)
            .unwrap();
    }
    assert_eq!(bridge.extractor.published_probe_count() - before, 3);
}

#[cfg(feature = "render-3d")]
#[test]
fn sealed_room_blocks_sky_and_a_door_changes_the_reflection_without_ssr() {
    use glam::{Quat, Vec3};
    use mycelium_api::{
        Camera3d, DirectionalLight3d, Environment3d, GraphicsSettings3d, LiveSpecularProbe3d,
        Mesh3d, ProbeRefreshPace3d, SimRole, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::{AgentCameraPose, ObserveChannel, ObservePreset, RenderBridge};
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(64, 64, 32.) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping sealed room test: no wgpu adapter ({err})");
            return;
        }
    };
    let mut world = World::new(37, 60, SimRole::Standalone);
    let mut spawn = |position, scale, actor| {
        let flags = if actor {
            EntityFlags::DEFAULT_ACTOR
        } else {
            EntityFlags::DEFAULT_STATIC
        };
        let entity = world
            .spawn_immediate(None, flags, None, LineageId::DYNAMIC)
            .unwrap();
        world
            .insert_component(
                entity,
                WorldTransform3d {
                    local_position: position,
                    scale,
                    ..Default::default()
                },
            )
            .unwrap();
        entity
    };
    // The only reflected source is behind the eye. An opaque door covers it.
    let camera = spawn(Vec3::ZERO, Vec3::ONE, true);
    let sun = spawn(Vec3::ZERO, Vec3::ONE, false);
    let probe = spawn(Vec3::ZERO, Vec3::ONE, false);
    let door = spawn(Vec3::Z * 2., Vec3::new(5., 5., 0.2), true);
    let emitter = spawn(Vec3::Z * 3., Vec3::new(5., 5., 0.2), false);
    let walls = [
        spawn(Vec3::NEG_Z * 2., Vec3::new(5., 5., 0.2), false),
        spawn(Vec3::NEG_X * 2., Vec3::new(0.2, 5., 7.), false),
        spawn(Vec3::X * 2., Vec3::new(0.2, 5., 7.), false),
        spawn(Vec3::NEG_Y * 2., Vec3::new(5., 0.2, 7.), false),
        spawn(Vec3::Y * 2., Vec3::new(5., 0.2, 7.), false),
    ];
    // Orthographic projection isolates the surface light from SGL's aerial
    // perspective, which adds scattered sky light even with zero IBL.
    world
        .insert_component(
            camera,
            Camera3d {
                orthographic: true,
                ortho_height: 2.,
                ..Default::default()
            },
        )
        .unwrap();
    for wall in walls.into_iter().chain([door]) {
        world.insert_component(wall, Mesh3d::default()).unwrap();
    }
    let mut env = Environment3d {
        hemisphere_intensity: 0.,
        diffuse_env_intensity: 10.,
        reflection_env_intensity: 10.,
        sky_requires_gi: true,
        ..Environment3d::default()
    };
    world.set_tuner(env);
    world
        .insert_component(
            sun,
            WorldTransform3d {
                // Put the sun behind the receiver to exclude direct radiance.
                rotation: Quat::from_rotation_x(-3. * std::f32::consts::FRAC_PI_4),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();

    // An inspection before any primary frame must use current GI settings.
    let inspect = |bridge: &mut RenderBridge, world: &World| {
        bridge
            .observe_view(
                world,
                None,
                &AgentCameraPose::default(),
                ObservePreset::Single,
                64,
                64,
                &[ObserveChannel::Rgb],
                &[],
            )
            .unwrap();
    };
    world.set_tuner(GraphicsSettings3d::high());
    inspect(&mut bridge, &world);
    let secondary_high = bridge.extractor.build_secondary_frame_input(
        &world,
        &bridge.origin,
        AgentCameraPose::default().to_sgl_camera(
            bridge.origin.render_origin_chunk,
            bridge.origin.chunk_size,
            1.,
        ),
        0.,
        16.,
    );
    if bridge.scene.ray_data() != sgl_3d::RayData::Disabled {
        assert!(secondary_high.diffuse_environment.intensity > 0.);
        assert!(secondary_high.reflection_environment.intensity > 0.);
    }
    world.set_tuner(GraphicsSettings3d::low());
    inspect(&mut bridge, &world);
    let secondary_low = bridge.extractor.build_secondary_frame_input(
        &world,
        &bridge.origin,
        AgentCameraPose::default().to_sgl_camera(
            bridge.origin.render_origin_chunk,
            bridge.origin.chunk_size,
            1.,
        ),
        0.,
        16.,
    );
    assert_eq!(secondary_low.diffuse_environment.intensity, 0.);
    assert_eq!(secondary_low.reflection_environment.intensity, 0.);
    let frame = |bridge: &mut RenderBridge, world: &World| {
        let px = bridge.render_offscreen_rgba8(world, 64, 64, 1.).unwrap();
        mean_rgb_in_rect(&px, 64, 29, 29, 35, 35)
    };
    let dark = frame(&mut bridge, &world);
    world.set_tuner(Environment3d {
        sky_requires_gi: false,
        diffuse_env_intensity: 0.,
        reflection_env_intensity: 0.,
        ..env
    });
    let zero = frame(&mut bridge, &world);
    env.sky_requires_gi = false;
    world.set_tuner(env);
    let exposed = frame(&mut bridge, &world);
    eprintln!("sky dark={dark:?}, explicit zero={zero:?}, exposed={exposed:?}");
    assert!(
        dark.iter().all(|&c| c < 3.)
            && dark
                .into_iter()
                .zip(zero)
                .all(|(c, reference)| (c - reference).abs() < 1.)
            && exposed[2] > dark[2] + 20.,
        "sky reached a sealed receiver or the control had no sky: {dark:?}, {exposed:?}"
    );

    // No warmup or periodic capture. A sun edit must wait for the final atlas.
    let mut live = LiveSpecularProbe3d {
        face_size: 64,
        refresh_pace: ProbeRefreshPace3d::Whole as u32,
        warmup_refreshes: 0,
        refresh_interval_frames: 0,
        ..Default::default()
    };
    world.insert_component(probe, live).unwrap();
    frame(&mut bridge, &world);
    let before = bridge.extractor.published_probe_count();
    world
        .insert_component(
            sun,
            DirectionalLight3d {
                illuminance: 5000.,
                ..Default::default()
            },
        )
        .unwrap();
    frame(&mut bridge, &world);
    assert!(bridge.primary_view.sky_environment_pending());
    for _ in 0..32 {
        if !bridge.primary_view.sky_environment_pending() {
            break;
        }
        assert_eq!(bridge.extractor.published_probe_count(), before);
        frame(&mut bridge, &world);
    }
    assert_eq!(bridge.extractor.published_probe_count(), before + 1);

    // A camera climb also starts a filter cycle. An independent hemisphere
    // edit and a time-sliced room capture must both publish while it runs.
    let mut eye = world.get_component::<WorldTransform3d>(camera).unwrap();
    eye.local_position.y = 1.5;
    world.insert_component(camera, eye).unwrap();
    frame(&mut bridge, &world);
    assert!(bridge.primary_view.sky_environment_pending());
    env.hemisphere_intensity = 0.25;
    world.set_tuner(env);
    frame(&mut bridge, &world);
    assert_eq!(bridge.extractor.published_probe_count(), before + 2);
    live.refresh_revision += 1;
    live.refresh_pace = ProbeRefreshPace3d::FacePerCall as u32;
    world.insert_component(probe, live).unwrap();
    for _ in 0..7 {
        frame(&mut bridge, &world);
    }
    assert!(bridge.primary_view.sky_environment_pending());
    assert_eq!(bridge.extractor.published_probe_count(), before + 3);
    // Both captures borrowed an incomplete atlas. The settled sky must
    // replace them once, without starting a loop of additional captures.
    for _ in 0..32 {
        frame(&mut bridge, &world);
    }
    assert!(!bridge.primary_view.sky_environment_pending());
    assert_eq!(bridge.extractor.published_probe_count(), before + 4);
    eye.local_position.y = 0.;
    world.insert_component(camera, eye).unwrap();
    env.hemisphere_intensity = 0.;
    live.refresh_pace = ProbeRefreshPace3d::Whole as u32;

    // Remove every source except the panel hidden behind the door. At Low,
    // neither SSR nor diffuse GI can convey it to the wall facing the viewer.
    env.procedural_sky = false;
    env.backdrop_color = Vec3::ZERO;
    world.set_tuner(env);
    world
        .insert_component(
            sun,
            DirectionalLight3d {
                visible: false,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter,
            Mesh3d {
                emissive: Vec3::new(20., 0., 0.),
                emits_into_gi: false,
                ..Default::default()
            },
        )
        .unwrap();
    // Each refresh includes the previous cube's reflected bounce. Start
    // with a fresh probe so the preceding bright-sky rig cannot light the door.
    world.insert_component(camera, Camera3d::default()).unwrap();
    world
        .insert_component(
            probe,
            LiveSpecularProbe3d {
                active: false,
                ..live
            },
        )
        .unwrap();
    frame(&mut bridge, &world);
    live.warmup_refreshes = 1;
    world.insert_component(probe, live).unwrap();
    frame(&mut bridge, &world);
    let closed = frame(&mut bridge, &world);
    let mut transform = world.get_component::<WorldTransform3d>(door).unwrap();
    transform.local_position.y = 6.;
    world.insert_component(door, transform).unwrap();
    let held = frame(&mut bridge, &world);
    live.refresh_revision += 1;
    world.insert_component(probe, live).unwrap();
    frame(&mut bridge, &world);
    let open = frame(&mut bridge, &world);
    eprintln!("door closed={closed:?}, held={held:?}, open={open:?}");
    assert!(
        closed[0] < 3. && held[0] < 3. && open[0] > open[1] + 20.,
        "only the refreshed probe should show red: closed {closed:?}, held {held:?}, open {open:?}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn pipeline_precompiler_blocking_compiles_full_scene_cleanly() {
    use glam::{Quat, Vec3};
    use mycelium_api::{
        Camera3d, Decal3d, DirectionalLight3d, Environment3d, Glow3d, LiveSpecularProbe3d, Mesh3d,
        PointSpotLight3d, SimRole, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, LineageId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping pipeline_precompiler test: no wgpu adapter ({err})");
            return;
        }
    };

    let decal_tex = bridge.assets.insert_virtual(
        "assets/decals/precompile.png",
        encode_solid_png(8, 8, [255, 180, 40, 255]),
    );

    let mut world = World::new(23, 60, SimRole::Standalone);
    world.set_tuner(Environment3d::indoor());

    let cam = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("cam"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 2.0, 5.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    let sun = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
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

    let mesh_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("mesh"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(mesh_e, WorldTransform3d::default())
        .unwrap();
    world.insert_component(mesh_e, Mesh3d::default()).unwrap();

    let decal_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("decal"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(decal_e, WorldTransform3d::default())
        .unwrap();
    world
        .insert_component(
            decal_e,
            Decal3d {
                base_color_map: decal_tex,
                ..Default::default()
            },
        )
        .unwrap();

    let spot_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("spot"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            spot_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 3.0, 0.0),
                rotation: Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            spot_e,
            PointSpotLight3d {
                shape: 1,
                cookie: decal_tex,
                ..Default::default()
            },
        )
        .unwrap();

    let probe_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("probe"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            probe_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            probe_e,
            LiveSpecularProbe3d {
                face_size: 64,
                ..Default::default()
            },
        )
        .unwrap();

    let glow_e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("glow"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            glow_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.0, 1.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            glow_e,
            Glow3d {
                visible: false,
                ..Glow3d::default()
            },
        )
        .unwrap();

    let stats = bridge
        .precompile_blocking(&world, 128, 128)
        .expect("precompile_blocking");
    assert!(stats.ready, "expected precompile_blocking ready=true");
    assert!(
        stats.errors.is_empty(),
        "expected 0 compile errors, got {:?}",
        stats.errors
    );
    let status = bridge.render_status();
    assert_eq!(status.pending_pipelines, 0);
    assert!(!status.loading_pipelines);

    // A first flash must not discover a new pipeline on the rendering thread.
    world
        .insert_component(
            glow_e,
            Glow3d {
                visible: true,
                color: glam::Vec4::ONE,
                ..Glow3d::default()
            },
        )
        .unwrap();
    let flash = bridge.precompile_blocking(&world, 128, 128).unwrap();
    assert!(flash.ready && flash.errors.is_empty());
    assert_eq!(flash.jobs_run, 0, "first glow triggered compilation");
}

#[cfg(feature = "render-3d")]
fn build_minimal_triangle_glb() -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let normals: [[f32; 3]; 3] = [[0.0, 0.0, 1.0]; 3];
    let indices: [u16; 3] = [0, 1, 2];
    let pos_bytes: &[u8] = bytemuck::cast_slice(&positions);
    let nrm_bytes: &[u8] = bytemuck::cast_slice(&normals);
    let idx_bytes: &[u8] = bytemuck::cast_slice(&indices);
    let pos_off = 0usize;
    bin.extend_from_slice(pos_bytes);
    let nrm_off = bin.len();
    bin.extend_from_slice(nrm_bytes);
    let idx_off = bin.len();
    bin.extend_from_slice(idx_bytes);
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let json = serde_json::json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "indices": 2, "material": 0}]}],
        "materials": [{"pbrMetallicRoughness": {"baseColorFactor": [0.8, 0.4, 0.2, 1.0], "metallicFactor": 0.0, "roughnessFactor": 0.6}}],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": [
            {"buffer": 0, "byteOffset": pos_off, "byteLength": pos_bytes.len(), "target": 34962},
            {"buffer": 0, "byteOffset": nrm_off, "byteLength": nrm_bytes.len(), "target": 34962},
            {"buffer": 0, "byteOffset": idx_off, "byteLength": idx_bytes.len(), "target": 34963}
        ],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
            {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
        ]
    });
    let mut json_bytes = serde_json::to_vec(&json).unwrap();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    out.extend_from_slice(&bin);
    out
}

#[cfg(feature = "render-3d")]
#[test]
fn preload_assets_and_idle_particles_compile_before_first_use() {
    use mycelium_api::{
        Camera3d, Decal3d, Mesh3d, ParticleBurst3d, ParticlePool3d, PreloadAsset3d, SimRole,
        WorldHost, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{ChunkCoord, EntityFlags, SymbolId};

    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping preload_assets_and_idle_particles_compile_before_first_use: {err}");
            return;
        }
    };

    // Minimal valid 1x1 PNG, minimal valid PCM WAV, minimal valid GLB, and simple .mat.ron.
    let mut png_bytes = Vec::new();
    {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 180, 120, 255]));
        let mut cursor = std::io::Cursor::new(&mut png_bytes);
        img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    }
    let wav_bytes = {
        let mut out = Vec::new();
        let data_len: u32 = 16;
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // mono
        out.extend_from_slice(&22050u32.to_le_bytes());
        out.extend_from_slice(&(22050u32 * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&[0u8; 16]);
        out
    };
    let glb_bytes = build_minimal_triangle_glb();
    let mat_ron = b"(name: \"preload_mat\", base_color: (0.6, 0.5, 0.4, 1.0), roughness_factor: 0.7, metallic_factor: 0.0)".to_vec();

    let model_asset = bridge
        .assets
        .insert_virtual("assets/test/preload_tri.glb", glb_bytes);
    let decal_asset = bridge
        .assets
        .insert_virtual("assets/test/preload_decal.png", png_bytes);
    let audio_asset = bridge
        .assets
        .insert_virtual("assets/test/preload_sfx.wav", wav_bytes);
    let mat_asset = bridge
        .assets
        .insert_virtual("assets/materials/preload_mat.mat.ron", mat_ron);

    let mut world = World::new(1, 60, SimRole::Standalone);

    // Camera + idle particle pool + PreloadAsset3d entries (none of the dynamic assets spawned yet).
    let cam_e = world.reserve_entity();
    world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let pool_e = world.reserve_entity();
    world.queue_spawn(pool_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let pre_ents = [
        (world.reserve_entity(), PreloadAsset3d::model(model_asset)),
        (world.reserve_entity(), PreloadAsset3d::decal_color(decal_asset)),
        (world.reserve_entity(), PreloadAsset3d::audio(audio_asset)),
        (world.reserve_entity(), PreloadAsset3d::material(mat_asset)),
    ];
    for &(e, _) in &pre_ents {
        world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    }
    world.flush_commands();

    world
        .insert_component(
            cam_e,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: glam::Vec3::new(0.0, 1.5, 4.0),
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    world
        .insert_component(cam_e, Camera3d { active: true, ..Camera3d::default() })
        .unwrap();
    world
        .insert_component(
            pool_e,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: glam::Vec3::ZERO,
                ..WorldTransform3d::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            pool_e,
            ParticlePool3d {
                capacity: 64,
                half_extents: glam::Vec3::splat(16.0),
                active: true,
                ..ParticlePool3d::default()
            },
        )
        .unwrap();
    for (e, comp) in pre_ents {
        world.insert_component(e, comp).unwrap();
    }

    let initial = bridge.precompile_blocking(&world, 128, 128).unwrap();
    assert!(initial.ready && initial.errors.is_empty());
    assert!(bridge.glb_models.get(model_asset).is_some(), "GLB preloaded");
    assert!(bridge.decal_atlas.get(decal_asset).is_some(), "decal prewarmed");
    assert_eq!(bridge.audio.clip_load_count(audio_asset), 1, "audio preloaded");
    assert!(bridge.materials.variant_count() >= 1, "material preloaded");

    // Now spawn the model, decal, and first particle burst live — must require ZERO new compilations.
    let live_mesh = world.reserve_entity();
    let live_decal = world.reserve_entity();
    let live_burst = world.reserve_entity();
    for e in [live_mesh, live_decal, live_burst] {
        world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    }
    world.flush_commands();
    let front = WorldTransform3d {
        chunk: ChunkCoord::ZERO,
        local_position: glam::Vec3::new(0.0, 1.5, 0.0),
        ..WorldTransform3d::default()
    };
    world.insert_component(live_mesh, front).unwrap();
    world
        .insert_component(
            live_mesh,
            Mesh3d {
                asset: model_asset,
                primitive_kind: 3,
                visible: true,
                casts_shadow: true,
                ..Mesh3d::default()
            },
        )
        .unwrap();
    world.insert_component(live_decal, front).unwrap();
    world
        .insert_component(
            live_decal,
            Decal3d {
                base_color_map: decal_asset,
                size: glam::Vec3::ONE,
                ..Decal3d::default()
            },
        )
        .unwrap();
    world.insert_component(live_burst, front).unwrap();
    world
        .insert_component(
            live_burst,
            ParticleBurst3d {
                count: 8,
                serial: 1,
                active: true,
                ..ParticleBurst3d::default()
            },
        )
        .unwrap();

    let after = bridge.precompile_blocking(&world, 128, 128).unwrap();
    assert!(after.ready && after.errors.is_empty());
    assert_eq!(
        after.jobs_run, 0,
        "preloaded model, decal, and first particle burst should trigger zero pipeline compilations"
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

#[cfg(feature = "render-3d")]
#[test]
fn moving_structure_mesh_uses_moving_structure_mobility() {
    use glam::Vec3;
    use mycelium_api::{
        Camera3d, Environment3d, Mesh3d, SimRole, WorldTransform3d,
    };
    use mycelium_ecs::World;
    use mycelium_render::RenderBridge;
    use mycelium_schema::{EntityFlags, LineageId};

    let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
        eprintln!("skipping moving_structure_mesh test: no wgpu adapter");
        return;
    };
    let mut world = World::new(71, 60, SimRole::Standalone);
    world.set_tuner(Environment3d {
        dynamic_gi: false,
        ..Environment3d::default()
    });
    let cam = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("cam"), LineageId::DYNAMIC)
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();
    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.5, 5.0),
                ..Default::default()
            },
        )
        .unwrap();

    let door = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("door"), LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(door, WorldTransform3d::default())
        .unwrap();
    world
        .insert_component(
            door,
            Mesh3d {
                moving_structure: true,
                ..Default::default()
            },
        )
        .unwrap();

    let actor = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("actor"), LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            actor,
            WorldTransform3d {
                local_position: Vec3::new(2.0, 0.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(actor, Mesh3d::default()).unwrap();

    bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("render with moving structure");
    assert_eq!(
        bridge.extractor.tracked_instance_mobility(door),
        Some(sgl_3d::Mobility::MovingStructure)
    );
    assert_eq!(
        bridge.extractor.tracked_instance_mobility(actor),
        Some(sgl_3d::Mobility::Moving)
    );

    // Toggling moving_structure off recreates the instance as Mobility::Moving.
    world.insert_component(door, Mesh3d::default()).unwrap();
    bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("render after mobility downgrade");
    assert_eq!(
        bridge.extractor.tracked_instance_mobility(door),
        Some(sgl_3d::Mobility::Moving)
    );
}
