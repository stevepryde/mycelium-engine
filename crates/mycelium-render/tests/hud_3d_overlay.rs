//! Integration tests for Issue #66:
//! - Screen-space `Sprite2d` (solid rect + PNG + `.ktx2`-aliased `game.bundle`) and crisp TTF `Text2d`
//!   (bundled default + custom `.ttf`) composited over lit 3D frames.
//! - Exact `View::output_encodes_srgb()` color-space parity across `Rgba8Unorm`, `Bgra8UnormSrgb`,
//!   and `Rgba16Float`.
//! - Live texture hot-reload + corrupt-asset preservation (`PROJ-4`).
//! - `AgentView` `include_hud` toggle and Director Mode UI isolation (`REN-11`).

#![cfg(feature = "render-3d")]

use glam::{Quat, Vec2, Vec3, Vec4};
use mycelium_api::{
    Camera3d, DirectionalLight3d, Mesh3d, SimRole, Sprite2d, TEXT_ALIGN_CENTER, Text2d,
    Transform2d, WorldHost, WorldPos3d, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_render::{
    AgentCameraPose, DEFAULT_HUD_FONT_TTF, ObserveChannel, ObservePreset, RenderBridge,
    adjust_hud_color_for_view, convert_screen_colors_srgb_to_linear, hud_needs_cpu_srgb_to_linear,
};
use mycelium_schema::{
    AssetId, BUNDLE_ALIGNMENT, BUNDLE_MAGIC, BUNDLE_VERSION, BundleReader, ChunkCoord, EntityFlags,
    SymbolId,
};
use sgl_2d::canvas::{Shape, SpriteInstance, Underlay, srgb_to_linear};

fn encode_solid_png(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut img = image::RgbaImage::new(width, height);
    for px in img.pixels_mut() {
        *px = image::Rgba(rgba);
    }
    let mut bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut bytes);
    img.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode png");
    bytes
}

fn encode_uncompressed_ktx2(width: u32, height: u32, format: ktx2::Format, rgba: &[u8]) -> Vec<u8> {
    let (dfd_basic, type_size) = ktx2::dfd::Basic::from_format(format).expect("dfd");
    let dfd_block = ktx2::dfd::Block::Basic(dfd_basic).to_vec();
    let dfd_total_len = 4u32 + dfd_block.len() as u32;
    let dfd_offset = ktx2::Header::LENGTH + ktx2::LevelIndex::LENGTH;
    let data_offset = (dfd_offset + dfd_total_len as usize + 3) & !3;

    let level = ktx2::LevelIndex {
        byte_offset: data_offset as u64,
        byte_length: rgba.len() as u64,
        uncompressed_byte_length: rgba.len() as u64,
    };
    let header = ktx2::Header {
        format: Some(format),
        type_size,
        pixel_width: width,
        pixel_height: height,
        pixel_depth: 0,
        layer_count: 0,
        face_count: 1,
        level_count: 1,
        supercompression_scheme: None,
        index: ktx2::Index {
            dfd_byte_offset: dfd_offset as u32,
            dfd_byte_length: dfd_total_len,
            kvd_byte_offset: 0,
            kvd_byte_length: 0,
            sgd_byte_offset: 0,
            sgd_byte_length: 0,
        },
    };
    let mut out = Vec::with_capacity(data_offset + rgba.len());
    out.extend_from_slice(&header.as_bytes());
    out.extend_from_slice(&level.as_bytes());
    out.resize(dfd_offset, 0);
    out.extend_from_slice(&dfd_total_len.to_le_bytes());
    out.extend_from_slice(&dfd_block);
    out.resize(data_offset, 0);
    out.extend_from_slice(rgba);
    out
}

fn build_test_bundle(entries: &[(&str, &[u8])]) -> BundleReader {
    let mut table_bytes: u64 = 16;
    for (path, _) in entries {
        table_bytes += 4 + path.len() as u64 + 8 + 8 + 32;
    }
    let align_up = |v: u64| {
        let rem = v % BUNDLE_ALIGNMENT;
        if rem == 0 {
            v
        } else {
            v + (BUNDLE_ALIGNMENT - rem)
        }
    };
    let mut cursor = align_up(table_bytes);
    let mut meta = Vec::with_capacity(entries.len());
    for (path, data) in entries {
        let offset = cursor;
        let len = data.len() as u64;
        meta.push((*path, offset, len, [0u8; 32], *data));
        cursor = align_up(offset + len);
    }

    let mut out = Vec::with_capacity(cursor as usize);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (path, offset, len, hash, _) in &meta {
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(hash);
    }
    out.resize(align_up(table_bytes) as usize, 0);
    for (_, offset, _, _, data) in &meta {
        assert_eq!(out.len() as u64, *offset);
        out.extend_from_slice(data);
        out.resize(align_up(out.len() as u64) as usize, 0);
    }
    BundleReader::from_bytes(out).expect("parse synthetic bundle")
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn assert_rgb_near(actual: [u8; 4], expected: [u8; 3], tol: i32, label: &str) {
    for (ch, (&a, &e)) in actual[..3].iter().zip(expected.iter()).enumerate() {
        let diff = (i32::from(a) - i32::from(e)).abs();
        assert!(
            diff <= tol,
            "{label}: channel {ch} actual={a} expected={e} (diff={diff} > tol={tol}), full={actual:?}"
        );
    }
}

fn spawn_lit_3d_scene() -> World {
    let mut world = World::new(66, 60, SimRole::Standalone);
    let cam = world.reserve_entity();
    let cube = world.reserve_entity();
    let sun = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.queue_spawn(cube, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.queue_spawn(sun, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();

    world
        .insert_component(
            cam,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 2.0, 6.0),
                rotation: Quat::from_rotation_x(-0.25),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            cube,
            WorldTransform3d {
                local_position: Vec3::new(0.0, 0.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            cube,
            Mesh3d {
                primitive_kind: 0,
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
}

#[test]
fn color_space_parity_matches_view_output_encodes_srgb() {
    let sample = [0.8_f32, 0.2, 0.1, 0.75];

    // Non-sRGB 8-bit (`Rgba8Unorm`, `Bgra8Unorm`) where sgl-3d encodes sRGB itself: no CPU conversion.
    assert!(!hud_needs_cpu_srgb_to_linear(
        wgpu::TextureFormat::Rgba8Unorm,
        true
    ));
    assert_eq!(
        adjust_hud_color_for_view(sample, wgpu::TextureFormat::Rgba8Unorm, true),
        sample
    );

    // Hardware `*_Srgb` surface where `TARGET_SRGB = true` handles srgb->linear in WGSL: no CPU conversion.
    assert!(!hud_needs_cpu_srgb_to_linear(
        wgpu::TextureFormat::Bgra8UnormSrgb,
        false
    ));
    assert_eq!(
        adjust_hud_color_for_view(sample, wgpu::TextureFormat::Bgra8UnormSrgb, false),
        sample
    );

    // Linear float target (`Rgba16Float`, `output_encodes_srgb = false`): RGB converts to linear, alpha unchanged.
    assert!(hud_needs_cpu_srgb_to_linear(
        wgpu::TextureFormat::Rgba16Float,
        false
    ));
    let lin = adjust_hud_color_for_view(sample, wgpu::TextureFormat::Rgba16Float, false);
    assert!((lin[0] - srgb_to_linear(sample[0])).abs() < 1e-6);
    assert!((lin[1] - srgb_to_linear(sample[1])).abs() < 1e-6);
    assert!((lin[2] - srgb_to_linear(sample[2])).abs() < 1e-6);
    assert_eq!(lin[3], sample[3]);

    // `convert_screen_colors_srgb_to_linear` converts fill, underlay, and shape border colors.
    let mut assets = sgl_2d::assets::Assets::new();
    let white = sgl_2d::assets::white_texture(&mut assets);
    let mut inst = SpriteInstance::new(white, Vec2::ZERO);
    inst.color = sample;
    inst.underlay = Some(Underlay {
        offset: Vec2::new(1.0, 1.0),
        color: [0.5, 0.4, 0.3, 0.6],
    });
    inst.shape = Some(Shape {
        radius: 4.0,
        border: 1.0,
        border_color: [0.25, 0.75, 0.5, 0.9],
    });
    let mut list = [inst];
    convert_screen_colors_srgb_to_linear(&mut list);
    assert!((list[0].color[0] - srgb_to_linear(0.8)).abs() < 1e-6);
    assert_eq!(list[0].color[3], 0.75);
    let u = list[0].underlay.unwrap();
    assert!((u.color[0] - srgb_to_linear(0.5)).abs() < 1e-6);
    assert_eq!(u.color[3], 0.6);
    let s = list[0].shape.unwrap();
    assert!((s.border_color[1] - srgb_to_linear(0.75)).abs() < 1e-6);
    assert_eq!(s.border_color[3], 0.9);
}

#[test]
fn hud_sprites_png_ktx2_bundle_ttf_text_and_hot_reload_composite_over_3d() {
    let mut bridge = match RenderBridge::new_headless(256, 256, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping hud_3d_overlay test: no wgpu adapter ({err})");
            return;
        }
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("assets/ui")).unwrap();
    std::fs::create_dir_all(root.join("assets/fonts")).unwrap();

    // Write loose disk PNG crosshair (cyan [20, 220, 240, 255]) and custom TTF font.
    let crosshair_path = "assets/ui/crosshair.png";
    let custom_font_path = "assets/fonts/custom.ttf";
    std::fs::write(
        root.join(crosshair_path),
        encode_solid_png(16, 16, [20, 220, 240, 255]),
    )
    .unwrap();
    std::fs::write(root.join(custom_font_path), DEFAULT_HUD_FONT_TTF).unwrap();

    // Build packed `game.bundle` containing a `.ktx2` replacement for `assets/ui/badge.png`
    // (bright green [30, 230, 60, 255]).
    let badge_rgba: Vec<u8> = [30u8, 230, 60, 255].repeat(16 * 16);
    let badge_ktx2 = encode_uncompressed_ktx2(16, 16, ktx2::Format::R8G8B8A8_SRGB, &badge_rgba);
    let bundle = build_test_bundle(&[("assets/ui/badge.ktx2", &badge_ktx2)]);

    bridge.assets.set_project_root(root);
    bridge.assets.set_bundle(bundle);
    // Verify loose disk auto-indexing works with both stripped `"assets/"` and full paths
    // without any manual `register_path(...)` call.
    let crosshair_id = AssetId::from_path("ui/crosshair.png");
    let custom_font_id = AssetId::from_path(custom_font_path);
    let badge_id = AssetId::from_path("assets/ui/badge.png");

    let mut world = spawn_lit_3d_scene();
    let label_default = world.arena_mut().intern_symbol("HP 100");
    let label_custom = world.arena_mut().intern_symbol("READY");

    // 1. Solid HUD health bar at (64, 32), size 80x20, sRGB [0.8, 0.2, 0.1, 1.0] -> [204, 51, 26].
    let bar = world.reserve_entity();
    // 2. Disk PNG crosshair at (192, 48), size 24x24.
    let crosshair = world.reserve_entity();
    // 3. Bundle KTX2 badge at (192, 112), size 24x24.
    let badge = world.reserve_entity();
    // 4. Default bundled TTF label centered at (128, 170), pure white.
    let txt_default = world.reserve_entity();
    // 5. Custom TTF label centered at (128, 210), bright yellow.
    let txt_custom = world.reserve_entity();
    for e in [bar, crosshair, badge, txt_default, txt_custom] {
        world.queue_spawn(e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    }
    world.flush_commands();

    world
        .insert_component(
            bar,
            Transform2d {
                position: Vec2::new(64.0, 32.0),
                z_order: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            bar,
            Sprite2d::hud_rect(Vec2::new(80.0, 20.0), Vec4::new(0.8, 0.2, 0.1, 1.0)),
        )
        .unwrap();

    world
        .insert_component(
            crosshair,
            Transform2d {
                position: Vec2::new(192.0, 48.0),
                z_order: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            crosshair,
            Sprite2d::hud_textured(crosshair_id, Vec2::new(24.0, 24.0), Vec4::ONE),
        )
        .unwrap();

    world
        .insert_component(
            badge,
            Transform2d {
                position: Vec2::new(192.0, 112.0),
                z_order: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            badge,
            Sprite2d::hud_textured(badge_id, Vec2::new(24.0, 24.0), Vec4::ONE),
        )
        .unwrap();

    world
        .insert_component(
            txt_default,
            Transform2d {
                position: Vec2::new(128.0, 170.0),
                z_order: 5.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            txt_default,
            Text2d {
                font: AssetId::NONE,
                text: label_default,
                font_size: 24.0,
                color: Vec4::new(1.0, 1.0, 1.0, 1.0),
                align: TEXT_ALIGN_CENTER,
                screen_space: true,
                visible: true,
            },
        )
        .unwrap();

    world
        .insert_component(
            txt_custom,
            Transform2d {
                position: Vec2::new(128.0, 210.0),
                z_order: 5.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            txt_custom,
            Text2d {
                font: custom_font_id,
                text: label_custom,
                font_size: 24.0,
                color: Vec4::new(1.0, 0.95, 0.1, 1.0),
                align: TEXT_ALIGN_CENTER,
                screen_space: true,
                visible: true,
            },
        )
        .unwrap();

    let pixels = bridge
        .render_offscreen_rgba8(&world, 256, 256, 1.0)
        .expect("render_offscreen_rgba8");
    assert_eq!(pixels.len(), 256 * 256 * 4);

    // Health bar center (64, 32): exact sRGB [204, 51, 26] within ±2/255 (no double-gamma!).
    assert_rgb_near(
        pixel_at(&pixels, 256, 64, 32),
        [204, 51, 26],
        2,
        "solid HUD health bar",
    );
    // Disk PNG crosshair center (192, 48): exact sRGB [20, 220, 240] within ±2/255.
    assert_rgb_near(
        pixel_at(&pixels, 256, 192, 48),
        [20, 220, 240],
        2,
        "disk PNG crosshair",
    );
    // Bundle KTX2 badge center (192, 112): exact sRGB [30, 230, 60] within ±2/255.
    assert_rgb_near(
        pixel_at(&pixels, 256, 192, 112),
        [30, 230, 60],
        2,
        "bundle KTX2 badge",
    );

    // Default TTF text band (y in 170..198, x in 60..196): crisp white glyph ink present.
    let mut white_glyph_pixels = 0usize;
    for y in 170..198 {
        for x in 60..196 {
            let px = pixel_at(&pixels, 256, x, y);
            if px[0] >= 245 && px[1] >= 245 && px[2] >= 245 {
                white_glyph_pixels += 1;
            }
        }
    }
    assert!(
        white_glyph_pixels >= 40,
        "expected crisp default-TTF white glyph pixels in Text2d region, found {white_glyph_pixels}"
    );

    // Custom TTF text band (y in 210..238, x in 60..196): crisp yellow glyph ink present.
    let mut yellow_glyph_pixels = 0usize;
    for y in 210..238 {
        for x in 60..196 {
            let px = pixel_at(&pixels, 256, x, y);
            if px[0] >= 245 && px[1] >= 230 && px[2] <= 40 {
                yellow_glyph_pixels += 1;
            }
        }
    }
    assert!(
        yellow_glyph_pixels >= 40,
        "expected crisp custom-TTF yellow glyph pixels in Text2d region, found {yellow_glyph_pixels}"
    );

    // Hot-reload `assets/ui/crosshair.png` on disk to magenta [235, 30, 210, 255].
    std::fs::write(
        root.join(crosshair_path),
        encode_solid_png(16, 16, [235, 30, 210, 255]),
    )
    .unwrap();
    bridge
        .assets
        .notify_paths_changed(&[crosshair_path.to_string()]);
    let reloaded = bridge
        .render_offscreen_rgba8(&world, 256, 256, 1.0)
        .expect("reloaded render");
    assert_rgb_near(
        pixel_at(&reloaded, 256, 192, 48),
        [235, 30, 210],
        2,
        "hot-reloaded PNG crosshair",
    );

    // Corrupt hot-reload must preserve the previous valid texture (`PROJ-4`).
    std::fs::write(root.join(crosshair_path), b"not a valid png").unwrap();
    bridge
        .assets
        .notify_paths_changed(&[crosshair_path.to_string()]);
    let preserved = bridge
        .render_offscreen_rgba8(&world, 256, 256, 1.0)
        .expect("corrupt reload render");
    assert_rgb_near(
        pixel_at(&preserved, 256, 192, 48),
        [235, 30, 210],
        2,
        "preserved valid crosshair on corrupt hot-reload",
    );
}

#[test]
fn agent_view_include_hud_toggle_and_director_ui_isolation() {
    let mut bridge = match RenderBridge::new_headless(128, 128, 32.0) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("skipping agent_view HUD isolation test: no wgpu adapter ({err})");
            return;
        }
    };

    let mut world = spawn_lit_3d_scene();
    // Game HUD solid red rect at (32, 32), size 32x32, sRGB [0.9, 0.1, 0.1, 1.0] -> [230, 26, 26].
    let hud_e = world.reserve_entity();
    world.queue_spawn(hud_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            hud_e,
            Transform2d {
                position: Vec2::new(32.0, 32.0),
                z_order: 1.0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            hud_e,
            Sprite2d::hud_rect(Vec2::new(32.0, 32.0), Vec4::new(0.9, 0.1, 0.1, 1.0)),
        )
        .unwrap();

    // Queue Director UI chrome (solid bright cyan rect at (96, 96), size 32x32 -> [26, 230, 230]).
    let queue_director_rect = |b: &mut RenderBridge| {
        b.prepare_director_overlay(|_text, list, white, _vp| {
            let mut inst = SpriteInstance::new(white, Vec2::new(96.0, 96.0));
            inst.scale = Vec2::new(32.0, 32.0);
            inst.color = [0.1, 0.9, 0.9, 1.0];
            list.push_screen(inst);
        });
    };

    let pose = AgentCameraPose {
        eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 2.0, 6.0)),
        look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.5, 0.0)),
        ..Default::default()
    };

    // 1. `observe_view_with_hud(..., include_hud: false)` omits BOTH Game HUD and Director chrome.
    queue_director_rect(&mut bridge);
    let out_no_hud = bridge
        .observe_view_with_hud(
            &world,
            None,
            &pose,
            ObservePreset::Single,
            128,
            128,
            &[ObserveChannel::Rgb],
            &[],
            false,
        )
        .expect("observe include_hud=false");
    let img_no_hud = image::load_from_memory(&out_no_hud.channels["rgb"])
        .expect("decode png")
        .into_rgba8();
    let px_hud_off = img_no_hud.get_pixel(32, 32).0;
    let px_dir_off = img_no_hud.get_pixel(96, 96).0;
    assert!(
        !(px_hud_off[0] > 210 && px_hud_off[1] < 45 && px_hud_off[2] < 45),
        "Game HUD must NOT appear when include_hud=false, got {px_hud_off:?}"
    );
    assert!(
        !(px_dir_off[0] < 45 && px_dir_off[1] > 210 && px_dir_off[2] > 210),
        "Director UI must NOT appear in AgentView, got {px_dir_off:?}"
    );

    // Hiding the aim/UI layer in Director must leave its own chrome visible and
    // must not affect what an agent explicitly requests below.
    bridge.set_presentation_state(true, false);
    queue_director_rect(&mut bridge);
    let paused = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .unwrap();
    let hidden = pixel_at(&paused, 128, 32, 32);
    assert!(
        !(hidden[0] > 210 && hidden[1] < 45 && hidden[2] < 45),
        "game HUD leaked through paused Director view: {hidden:?}"
    );
    assert_rgb_near(
        pixel_at(&paused, 128, 96, 96),
        [26, 230, 230],
        2,
        "Director chrome survives hiding the game HUD",
    );

    // 2. `observe_view_with_hud(..., include_hud: true)` includes Game HUD, STILL excludes Director chrome.
    queue_director_rect(&mut bridge);
    let out_with_hud = bridge
        .observe_view_with_hud(
            &world,
            None,
            &pose,
            ObservePreset::Single,
            128,
            128,
            &[ObserveChannel::Rgb],
            &[],
            true,
        )
        .expect("observe include_hud=true");
    let img_with_hud = image::load_from_memory(&out_with_hud.channels["rgb"])
        .expect("decode png")
        .into_rgba8();
    assert_rgb_near(
        img_with_hud.get_pixel(32, 32).0,
        [230, 26, 26],
        2,
        "AgentView include_hud=true Game HUD",
    );
    let px_dir_with_hud = img_with_hud.get_pixel(96, 96).0;
    assert!(
        !(px_dir_with_hud[0] < 45 && px_dir_with_hud[1] > 210 && px_dir_with_hud[2] > 210),
        "Director UI must NEVER leak into AgentView even with include_hud=true, got {px_dir_with_hud:?}"
    );

    bridge.set_presentation_state(false, true);

    // 3. Multi-view `[PrimaryView, AgentView]` on the SAME CommandEncoder:
    // PrimaryView gets BOTH Game HUD + Director UI; AgentView gets Game HUD ONLY.
    bridge
        .set_agent_view_active(true, pose, 128, 128)
        .expect("activate agent view");
    bridge.set_agent_view_include_hud(true);
    assert!(bridge.agent_view_include_hud());

    queue_director_rect(&mut bridge);
    let (primary_rgba, frame_id) = bridge
        .render_primary_and_agent_offscreen(&world, 128, 128, 1.0)
        .expect("multiview render");
    assert!(frame_id.is_some());
    assert_rgb_near(
        pixel_at(&primary_rgba, 128, 32, 32),
        [230, 26, 26],
        2,
        "multiview PrimaryView Game HUD",
    );
    assert_rgb_near(
        pixel_at(&primary_rgba, 128, 96, 96),
        [26, 230, 230],
        2,
        "multiview PrimaryView Director UI",
    );

    // An annotation capture at a different size must leave the outstanding
    // agent readback intact. Resizing its active staging ring loses this frame.
    bridge.with_annotation_view(|b| {
        b.observe_view(
            &world,
            None,
            &pose,
            ObservePreset::Single,
            64,
            64,
            &[ObserveChannel::Rgb],
            &[],
        )
        .unwrap();
    });
    let mut captured = Vec::new();
    for _ in 0..8 {
        let _ = bridge.device.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        captured = bridge.poll_agent_view_captures();
        if !captured.is_empty() {
            break;
        }
    }
    assert!(
        !captured.is_empty(),
        "expected completed AgentView capture from staging ring"
    );
    let agent_rgba = &captured[0].1;
    assert_rgb_near(
        pixel_at(agent_rgba, 128, 32, 32),
        [230, 26, 26],
        2,
        "multiview AgentView Game HUD",
    );
    let agent_dir_px = pixel_at(agent_rgba, 128, 96, 96);
    assert!(
        !(agent_dir_px[0] < 45 && agent_dir_px[1] > 210 && agent_dir_px[2] > 210),
        "multiview AgentView must NOT include Director UI chrome, got {agent_dir_px:?}"
    );
}

#[test]
fn hdr_effect_follows_game_view_and_leaves_clean_capture_alone() {
    use mycelium_api::HdrEffect3d;

    let Ok(mut bridge) = RenderBridge::new_headless(96, 96, 32.) else {
        eprintln!("skipping HDR effect test without a GPU adapter");
        return;
    };
    let mut world = spawn_lit_3d_scene();
    let entity = world.reserve_entity();
    world.queue_spawn(entity, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    let path = "shaders/tint.wgsl";
    let shader = bridge.assets.register_path(path);
    bridge
        .shaders
        .register_or_reload_hdr_effect(
            &mut bridge.scene,
            shader,
            path,
            r"
        struct EffectParams { tint: vec4<f32>, }
        fn hdr_effect(color: vec3<f32>, ctx: EffectContext, params: EffectParams) -> vec3<f32> {
            return params.tint.rgb;
        }
    ",
        )
        .unwrap();
    let mut effect = HdrEffect3d {
        shader,
        params: Vec4::X,
        enabled: false,
    };
    world.insert_component(entity, effect).unwrap();
    bridge.precompile_blocking(&world, 96, 96).unwrap();
    let render = |bridge: &mut RenderBridge, world: &World| {
        let frame = bridge.render_offscreen_rgba8(world, 96, 96, 1.).unwrap();
        pixel_at(&frame, 96, 48, 48)
    };
    let red = |p: [u8; 4]| i32::from(p[0]) - i32::from(p[1]) > 90;
    assert!(
        !red(render(&mut bridge, &world)),
        "planning drew an inactive effect"
    );
    effect.enabled = true;
    world.insert_component(entity, effect).unwrap();
    assert!(
        red(render(&mut bridge, &world)),
        "the primary frame lost its scene effect"
    );

    let pose = AgentCameraPose {
        eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0., 2., 6.)),
        look_at: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0., 0.5, 0.)),
        ..Default::default()
    };
    for include_hud in [true, false] {
        let output = bridge
            .observe_view_with_hud(
                &world,
                None,
                &pose,
                ObservePreset::Single,
                96,
                96,
                &[ObserveChannel::Rgb],
                &[],
                include_hud,
            )
            .unwrap();
        let image = image::load_from_memory(&output.channels["rgb"])
            .unwrap()
            .into_rgba8();
        assert_eq!(
            red(image.get_pixel(48, 48).0),
            include_hud,
            "unexpected capture tint"
        );
    }
}
