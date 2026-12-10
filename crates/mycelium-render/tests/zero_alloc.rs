//! Zero-steady-state heap allocation tests (`ARCH-4`, `REN-10`) using `CountingAllocator`.

use glam::{Quat, Vec3};
use mycelium_api::{AudioEmitter3d, Camera3d, SimRole, WorldHost, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_render::{AssetSource, AudioBridge, FloatingOriginTracker, PoseInterpolator};
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};
use mycelium_test_alloc::{CountingAllocator, count_allocations};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

#[test]
fn steady_state_origin_pose_and_moving_audio_sync_allocate_zero_bytes() {
    let mut world = World::new(1, 60, SimRole::Standalone);

    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let emitter = world.reserve_entity();
    world.queue_spawn(emitter, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let clip_id = AssetId::from_path("assets/audio/ambient_hum.wav");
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

    let wt_cid = world
        .component_id_by_slug(<WorldTransform3d as mycelium_api::Component>::SCHEMA.slug)
        .unwrap();
    let mut wt_buf = [0u8; core::mem::size_of::<WorldTransform3d>()];

    let allocs = count_allocations(|| {
        for i in 0..100 {
            // Move the emitter every frame to verify the SGL 0.17 `ClipId` Copy path allocates 0 bytes!
            let moved_wt = WorldTransform3d {
                chunk: ChunkCoord::new(10, 0, -5),
                local_position: Vec3::new(9.0 + (i as f32) * 0.05, 2.0, 8.0),
                ..Default::default()
            };
            <WorldTransform3d as mycelium_api::Component>::write_component_bytes(
                &moved_wt,
                &mut wt_buf,
            );
            world.for_each_write_single_pages(wt_cid, &[], &[], &mut |ids, bytes, _| {
                let sz = core::mem::size_of::<WorldTransform3d>();
                for (row, &eid) in ids.iter().enumerate() {
                    if eid == emitter {
                        bytes[row * sz..(row + 1) * sz].copy_from_slice(&wt_buf);
                    }
                }
            });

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
        "steady-state origin/pose/moving-audio sync must allocate 0 heap bytes, got {allocs}"
    );
}

#[test]
fn steady_state_audio_bridge_with_assets_and_play_sound_events_allocates_zero_bytes() {
    use mycelium_api::{PlaySoundEvent, SystemCtx, WorldPos3d};

    let mut world = World::new(3, 60, SimRole::Standalone);
    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let emitter = world.reserve_entity();
    world.queue_spawn(emitter, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let mut assets = AssetSource::new();
    let loop_clip = assets.insert_virtual("assets/sfx/loop.wav", vec![1, 2, 3, 4]);
    let hit_clip = assets.insert_virtual("assets/sfx/hit.wav", vec![5, 6, 7, 8]);

    let far_chunk = ChunkCoord::new(20, 0, -20);
    world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: far_chunk,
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
                chunk: far_chunk,
                local_position: Vec3::new(9.0, 2.0, 8.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter,
            AudioEmitter3d {
                clip: loop_clip,
                volume: 0.8,
                range: 25.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let origin = FloatingOriginTracker::new(far_chunk, 32.0);
    let mut audio = AudioBridge::new_headless();

    // Warm up lazy clip loads, emitter tracking, and PlaySoundEvent ring/scratch buffers.
    for _ in 0..3 {
        world.step();
        {
            let mut ctx = SystemCtx::new(&mut world);
            ctx.emit(PlaySoundEvent::spatial(
                hit_clip,
                WorldPos3d::new(far_chunk, Vec3::new(6.0, 2.0, 8.0)),
                20.0,
                0.7,
            ));
        }
        audio.sync_from_world_with_assets(&world, &origin, Some(&mut assets));
    }

    let wt_cid = world
        .component_id_by_slug(<WorldTransform3d as mycelium_api::Component>::SCHEMA.slug)
        .unwrap();
    let mut wt_buf = [0u8; core::mem::size_of::<WorldTransform3d>()];
    let before_oneshots = audio.oneshots_played();

    let allocs = count_allocations(|| {
        for i in 0..100_u32 {
            // Step world + emit a PlaySoundEvent + move emitter + sync with AssetSource.
            world.step();
            {
                let mut ctx = SystemCtx::new(&mut world);
                ctx.emit(PlaySoundEvent::spatial(
                    hit_clip,
                    WorldPos3d::new(far_chunk, Vec3::new(6.0 + (i as f32) * 0.02, 2.0, 8.0)),
                    20.0,
                    0.7,
                ));
            }
            let moved_wt = WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(9.0 + (i as f32) * 0.05, 2.0, 8.0),
                ..Default::default()
            };
            <WorldTransform3d as mycelium_api::Component>::write_component_bytes(
                &moved_wt,
                &mut wt_buf,
            );
            world.for_each_write_single_pages(wt_cid, &[], &[], &mut |ids, bytes, _| {
                let sz = core::mem::size_of::<WorldTransform3d>();
                for (row, &eid) in ids.iter().enumerate() {
                    if eid == emitter {
                        bytes[row * sz..(row + 1) * sz].copy_from_slice(&wt_buf);
                    }
                }
            });
            audio.sync_from_world_with_assets(&world, &origin, Some(&mut assets));
        }
    });

    assert_eq!(audio.oneshots_played() - before_oneshots, 100);
    assert_eq!(
        allocs, 0,
        "steady-state AudioBridge::sync_from_world_with_assets + PlaySoundEvent must allocate 0 bytes, got {allocs}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn steady_state_asset_sync_graphics_frame_input_and_glow_builder_allocate_zero_bytes() {
    use glam::Vec4;
    use mycelium_api::{
        ColorGradingSection3d, Environment3d, Glow3d, GlowShape3d, GraphicsSettings3d,
    };
    use mycelium_render::{append_glow_vertices, build_frame_input, graphics_settings_to_sgl};
    use sgl_3d::{Camera, perspective};

    let mut world = World::new(9, 60, SimRole::Standalone);
    let _ = world.arena_mut().intern_symbol("assets/decals/scorch.png");
    let mut assets = AssetSource::new();
    assets.sync_arena_symbols(world.arena());

    let gs = GraphicsSettings3d::ultra();
    let mut env = Environment3d::indoor_tight([0.40, 0.95, 2.20, 6.0], 10, 6);
    env.auto_exposure = true;
    env.local_exposure_highlight_contrast = 0.7;
    env.local_exposure_shadow_contrast = 0.8;
    env.atmosphere = true;
    env.mist_opacity = 0.4;
    env.cg_agx_look = 1;
    env.cg_shadows = ColorGradingSection3d {
        saturation: 1.1,
        contrast: 1.05,
        gamma: 1.0,
        gain: 1.0,
        lift: -0.02,
    };

    let cam = Camera {
        view: glam::Mat4::IDENTITY,
        projection: perspective(60.0_f32.to_radians(), 16.0 / 9.0, 0.1),
        eye: Vec3::new(0.0, 2.0, 5.0),
    };
    let glows = [
        Glow3d {
            shape: GlowShape3d::Billboard as u32,
            color: Vec4::new(2.0, 1.5, 0.5, 1.0),
            ..Default::default()
        },
        Glow3d {
            shape: GlowShape3d::TaperedPlume as u32,
            color: Vec4::new(0.5, 1.8, 3.0, 1.0),
            extent_or_tail: Vec3::new(0.4, 2.5, 0.0),
            ..Default::default()
        },
        Glow3d {
            shape: GlowShape3d::TracerLine as u32,
            color: Vec4::new(3.0, 0.4, 0.2, 1.0),
            extent_or_tail: Vec3::new(0.0, 0.0, -4.0),
            ..Default::default()
        },
    ];
    let mut glow_verts = Vec::with_capacity(64);
    for g in &glows {
        append_glow_vertices(
            g,
            Vec3::ZERO,
            Quat::IDENTITY,
            Vec3::X,
            Vec3::Y,
            &mut glow_verts,
        );
    }
    assert_eq!(glow_verts.len(), 6 + 12 + 6);

    let dir_cid = world.component_id_by_slug("directional_light3d");
    let wt_cid = world.component_id_by_slug("world_transform3d");
    let origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);

    let allocs = count_allocations(|| {
        for tick in 0..60 {
            assets.sync_arena_symbols(world.arena());
            let sgl_settings = graphics_settings_to_sgl(&gs);
            std::hint::black_box(sgl_settings);
            let frame = build_frame_input(
                &world,
                dir_cid,
                wt_cid,
                &origin,
                cam,
                0,
                false,
                f64::from(tick) * 0.016,
                16.67,
                &env,
            );
            std::hint::black_box(frame);
            glow_verts.clear();
            for g in &glows {
                append_glow_vertices(
                    g,
                    Vec3::new(0.0, 1.0, 0.0),
                    Quat::IDENTITY,
                    Vec3::X,
                    Vec3::Y,
                    &mut glow_verts,
                );
            }
            std::hint::black_box(glow_verts.len());
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state AssetSource + GraphicsSettings3d + FrameInput + Glow3d builder must allocate 0 heap bytes, got {allocs}"
    );
}

#[cfg(feature = "render-3d")]
#[test]
fn steady_state_scene_extractor_allocates_zero_bytes() {
    use mycelium_api::{DirectionalLight3d, Environment3d, Glow3d, Mesh3d, PointSpotLight3d};
    use mycelium_render::{DecalAtlasRegistry, RenderDevice, SceneExtractor};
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
    let glow_e = world.reserve_entity();
    world.queue_spawn(glow_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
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

    world
        .insert_component(
            glow_e,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 1.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(glow_e, Glow3d::default()).unwrap();

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut extractor =
        SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).expect("SceneExtractor::new");
    let origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
    let interp = PoseInterpolator::default();
    let mut decal_atlas = DecalAtlasRegistry::new();
    let mut assets = AssetSource::new();
    let settings = sgl_3d::settings::Settings::default();

    // Warm up tracking maps, glow vertex buffer, and DDGI volume state.
    for _ in 0..3 {
        extractor
            .extract(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut assets,
                &settings,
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
                    &mut decal_atlas,
                    &mut assets,
                    &settings,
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

#[test]
fn steady_state_hud_extraction_text_and_sort_allocate_zero_bytes() {
    use glam::{Vec2, Vec4};
    use mycelium_api::{Sprite2d, TEXT_ALIGN_CENTER, Text2d, Transform2d};
    use mycelium_render::{DEFAULT_HUD_FONT_TTF, Hud2dCompositor, RenderDevice};
    use sgl_2d::assets::{Assets, white_texture};
    use sgl_2d::canvas::DrawList;

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping Hud2dCompositor zero_alloc test: no wgpu adapter available");
        return;
    };

    let mut world = World::new(66, 60, SimRole::Standalone);
    let label_default = world.arena_mut().intern_symbol("HP 100 / 100");
    let label_custom = world.arena_mut().intern_symbol("WAVE 04");

    let mut assets = AssetSource::new();
    let mut png_bytes = Vec::new();
    {
        let mut img = image::RgbaImage::new(8, 8);
        for px in img.pixels_mut() {
            *px = image::Rgba([255, 255, 255, 255]);
        }
        let mut cursor = std::io::Cursor::new(&mut png_bytes);
        img.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode png");
    }
    let tex_id = assets.insert_virtual("assets/ui/reticle.png", png_bytes);
    let font_id = assets.insert_virtual("assets/fonts/hud_custom.ttf", DEFAULT_HUD_FONT_TTF);

    let solid_e = world.reserve_entity();
    let tex_e = world.reserve_entity();
    let txt_default_e = world.reserve_entity();
    let txt_custom_e = world.reserve_entity();
    for e in [solid_e, tex_e, txt_default_e, txt_custom_e] {
        world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    }
    world.flush_commands();

    world
        .insert_component(
            solid_e,
            Transform2d {
                position: Vec2::new(64.0, 24.0),
                z_order: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            solid_e,
            Sprite2d::hud_rect(Vec2::new(120.0, 16.0), Vec4::new(0.8, 0.2, 0.1, 1.0)),
        )
        .unwrap();

    world
        .insert_component(
            tex_e,
            Transform2d {
                position: Vec2::new(160.0, 90.0),
                z_order: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            tex_e,
            Sprite2d::hud_textured(tex_id, Vec2::new(16.0, 16.0), Vec4::ONE),
        )
        .unwrap();

    world
        .insert_component(
            txt_default_e,
            Transform2d {
                position: Vec2::new(160.0, 140.0),
                z_order: 3.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            txt_default_e,
            Text2d {
                font: AssetId::NONE,
                text: label_default,
                font_size: 18.0,
                color: Vec4::ONE,
                align: TEXT_ALIGN_CENTER,
                screen_space: true,
                visible: true,
            },
        )
        .unwrap();

    world
        .insert_component(
            txt_custom_e,
            Transform2d {
                position: Vec2::new(160.0, 170.0),
                z_order: 0.5,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            txt_custom_e,
            Text2d {
                font: font_id,
                text: label_custom,
                font_size: 16.0,
                color: Vec4::new(0.9, 0.9, 0.2, 1.0),
                align: TEXT_ALIGN_CENTER,
                screen_space: true,
                visible: true,
            },
        )
        .unwrap();

    let mut assets_2d = Assets::new();
    let white = white_texture(&mut assets_2d);
    let mut hud = Hud2dCompositor::new(
        &gpu.device,
        &gpu.queue,
        wgpu::TextureFormat::Rgba8Unorm,
        &assets_2d,
        white,
    );
    let mut draw_list = DrawList::new();

    // Warm up texture decode, font glyph pages, DrawList capacity, and sort scratch for 3 frames.
    for _ in 0..3 {
        hud.extract_game_hud(
            &world,
            &mut assets,
            &mut assets_2d,
            white,
            &gpu.device,
            &gpu.queue,
            1.0,
            &mut draw_list,
        );
        draw_list.sort();
    }
    assert!(
        draw_list.screen.len() >= 10,
        "expected sprites + rasterized text glyph quads in DrawList, got {}",
        draw_list.screen.len()
    );

    let allocs = count_allocations(|| {
        for _ in 0..100 {
            hud.extract_game_hud(
                &world,
                &mut assets,
                &mut assets_2d,
                white,
                &gpu.device,
                &gpu.queue,
                1.0,
                &mut draw_list,
            );
            draw_list.sort();
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state HUD extraction + TextRenderer::end_frame + DrawList::sort must allocate 0 heap bytes, got {allocs}"
    );
}

#[test]
fn steady_state_loading_overlay_formatting_allocates_zero_bytes() {
    use mycelium_render::{Hud2dCompositor, RenderDevice};
    use sgl_2d::assets::{Assets, white_texture};
    use sgl_2d::canvas::DrawList;

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping loading overlay zero_alloc test: no wgpu adapter available");
        return;
    };

    let mut assets_2d = Assets::new();
    let white = white_texture(&mut assets_2d);
    let mut hud = Hud2dCompositor::new(
        &gpu.device,
        &gpu.queue,
        wgpu::TextureFormat::Rgba8Unorm,
        &assets_2d,
        white,
    );
    let mut draw_list = DrawList::new();

    // Warm up glyph atlas pages for title, digits, bullet, and pipeline label characters.
    let labels = [
        Some("pbr_opaque_forward"),
        Some("shadow_depth_skinned"),
        Some("bloom_downsample"),
        None,
    ];
    for step in 0..=20 {
        hud.build_loading_overlay(
            &mut assets_2d,
            white,
            &gpu.device,
            &gpu.queue,
            (1280, 720),
            1.0,
            step,
            20,
            labels[step % labels.len()],
            &mut draw_list,
        );
        draw_list.sort();
    }
    assert!(
        draw_list.screen.len() >= 10,
        "expected progress bar track/fill + glyph quads in loading overlay"
    );

    let allocs = count_allocations(|| {
        for i in 0..60 {
            let completed = i % 21;
            hud.build_loading_overlay(
                &mut assets_2d,
                white,
                &gpu.device,
                &gpu.queue,
                (1280, 720),
                1.0,
                completed,
                20,
                labels[completed % labels.len()],
                &mut draw_list,
            );
            draw_list.sort();
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state Hud2dCompositor::build_loading_overlay must allocate 0 heap bytes, got {allocs}"
    );
}
