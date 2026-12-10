//! Integration tests for Issue #65: multi-submesh `ChunkSceneTable` batching,
//! `PbrMaterialRegistry` (`.mat.ron`, ORM packing, `UvTransform`, DirectX normal flip +
//! double-flip guard, KTX2 `BundleReader` loading, procedural fallbacks), and live material
//! hot-reload via `Scene::set_model` (`PG-1`, `REN-4`).

#![cfg(feature = "render-3d")]

use std::io::Cursor;

use glam::{Quat, Vec3};
use image::{ImageFormat, Rgba, RgbaImage};
use mycelium_api::{
    Camera3d, ChunkVisualMesh, DirectionalLight3d, Environment3d, SimRole, WorldHost,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_render::{
    AssetOrigin, AssetSource, ChunkUploadBudget, PbrMaterialRegistry, RenderBridge,
    prepare_chunk_visual_meshes, validate_and_fix_normal_map,
};
use mycelium_schema::{
    AssetId, ChunkCoord, EntityFlags, LineageId, SymbolId,
    bundle::{BUNDLE_ALIGNMENT, BUNDLE_MAGIC, BUNDLE_VERSION, BundleReader},
};
use sgl_3d::{AlphaMode, PreparedModelOptions};

fn encode_solid_png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, Rgba(px));
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

fn encode_alpha_mask_png(w: u32, h: u32, solid_px: [u8; 4]) -> Vec<u8> {
    let mut img = RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            if x < w / 2 {
                img.put_pixel(x, y, Rgba([solid_px[0], solid_px[1], solid_px[2], 255]));
            } else {
                img.put_pixel(x, y, Rgba([0, 0, 0, 0]));
            }
        }
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .expect("encode alpha mask png");
    buf.into_inner()
}

/// Build a minimal valid uncompressed RGBA8 2D KTX2 payload (matching `mycelium-dev`'s `AssetCompiler`).
fn encode_rgba8_ktx2(width: u32, height: u32, srgb: bool, pixel: [u8; 4]) -> Vec<u8> {
    let format = if srgb {
        ktx2::Format::R8G8B8A8_SRGB
    } else {
        ktx2::Format::R8G8B8A8_UNORM
    };
    let (dfd_basic, type_size) = ktx2::dfd::Basic::from_format(format).expect("build KTX2 DFD");
    let dfd_block = ktx2::dfd::Block::Basic(dfd_basic).to_vec();
    let dfd_total_len = 4u32 + dfd_block.len() as u32;
    let level_data: Vec<u8> = std::iter::repeat_n(pixel, (width * height) as usize)
        .flatten()
        .collect();

    let dfd_offset = ktx2::Header::LENGTH + ktx2::LevelIndex::LENGTH;
    let data_offset = (dfd_offset + dfd_total_len as usize).div_ceil(4) * 4;
    let level_index = ktx2::LevelIndex {
        byte_offset: data_offset as u64,
        byte_length: level_data.len() as u64,
        uncompressed_byte_length: level_data.len() as u64,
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
    let mut out = Vec::with_capacity(data_offset + level_data.len());
    out.extend_from_slice(&header.as_bytes());
    out.extend_from_slice(&level_index.as_bytes());
    out.extend_from_slice(&dfd_total_len.to_le_bytes());
    out.extend_from_slice(&dfd_block);
    out.resize(data_offset, 0);
    out.extend_from_slice(&level_data);
    ktx2::Reader::new(&out).expect("valid test KTX2");
    out
}

/// Build an aligned `MYCEBNDL` archive in-memory matching `mycelium_schema::bundle::BundleReader`.
fn build_test_bundle(entries: &[(&str, &[u8])]) -> BundleReader {
    let align = BUNDLE_ALIGNMENT as usize;
    let mut toc_len = 0usize;
    for &(path, _) in entries {
        toc_len += 4 + path.len() + 8 + 8 + 32;
    }
    let header_and_toc = 16 + toc_len;
    let data_base = header_and_toc.div_ceil(align) * align;

    let mut offsets = Vec::with_capacity(entries.len());
    let mut cursor = data_base;
    for &(_, bytes) in entries {
        let rem = cursor % align;
        if rem != 0 {
            cursor += align - rem;
        }
        offsets.push(cursor);
        cursor += bytes.len();
    }

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (&(path, bytes), &offset) in entries.iter().zip(&offsets) {
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&(offset as u64).to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&[0u8; 32]);
    }
    out.resize(data_base, 0);
    for (&(_, bytes), &offset) in entries.iter().zip(&offsets) {
        if out.len() < offset {
            out.resize(offset, 0);
        }
        out.extend_from_slice(bytes);
    }

    BundleReader::from_bytes(out).expect("parse test bundle")
}

fn make_lit_topdown_world() -> World {
    let mut world = World::new(65, 60, SimRole::Standalone);
    world.set_tuner(Environment3d {
        procedural_sky: false,
        dynamic_gi: false,
        hemisphere_intensity: 0.35,
        ..Environment3d::default()
    });

    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let sun = world.reserve_entity();
    world.queue_spawn(sun, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();

    // Camera at (0, 9, 4) angled steeply down toward the origin on y = 0 (avoiding -Y gimbal lock).
    let look_down = Quat::from_rotation_x(-1.15);
    world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(0.0, 9.0, 4.0),
                rotation: look_down,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            sun,
            WorldTransform3d {
                rotation: Quat::from_euler(glam::EulerRot::YXZ, 0.4, -1.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            sun,
            DirectionalLight3d {
                illuminance: 3.0,
                ..Default::default()
            },
        )
        .unwrap();

    world
}

fn make_xz_quad(
    chunk: ChunkCoord,
    min_x: f32,
    max_x: f32,
    min_z: f32,
    max_z: f32,
    y: f32,
    material_key: AssetId,
) -> ChunkVisualMesh {
    ChunkVisualMesh {
        chunk,
        generation: 1,
        lineage: LineageId(10),
        material_key,
        positions: vec![
            [min_x, y, min_z],
            [min_x, y, max_z],
            [max_x, y, min_z],
            [max_x, y, max_z],
        ],
        normals: vec![[0.0, 1.0, 0.0]; 4],
        uvs: vec![[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]],
        tangents: vec![[1.0, 0.0, 0.0, 1.0]; 4],
        colors: vec![[255, 255, 255, 255]; 4],
        indices: vec![0, 1, 2, 3, 2, 1],
        ..ChunkVisualMesh::default()
    }
}

#[test]
fn multi_submesh_chunk_uploads_all_materials_and_batches_identical_variants() {
    let Ok(mut bridge) = RenderBridge::new_headless(128, 128, 32.0) else {
        eprintln!("skipping GPU test: no wgpu adapter available");
        return;
    };
    let world = make_lit_topdown_world();

    let stone_kit_path = "assets/materials/stone_wall.mat.ron";
    let foliage_kit_path = "assets/materials/foliage.mat.ron";
    bridge.assets.insert_virtual(
        "assets/textures/stone_albedo.png",
        encode_solid_png(8, 8, [30, 80, 240, 255]),
    );
    bridge.assets.insert_virtual(
        stone_kit_path,
        r#"(
            name: "stone_wall",
            albedo_texture: Some("assets/textures/stone_albedo.png"),
            roughness_factor: 0.7,
        )"#
        .as_bytes()
        .to_vec(),
    );
    bridge.assets.insert_virtual(
        "assets/textures/foliage_albedo.png",
        encode_alpha_mask_png(8, 8, [30, 230, 40, 255]),
    );
    bridge.assets.insert_virtual(
        foliage_kit_path,
        r#"(
            name: "foliage",
            albedo_texture: Some("assets/textures/foliage_albedo.png"),
            double_sided: true,
            alpha_masked: true,
            alpha_cutoff: 0.4,
        )"#
        .as_bytes()
        .to_vec(),
    );

    let stone_key = AssetId::from_path(stone_kit_path);
    let foliage_key = AssetId::from_path(foliage_kit_path);

    // 4 submeshes: terrain (default), 2 stone walls sharing `stone_key`, 1 double-sided alpha-masked foliage.
    let mut terrain = make_xz_quad(ChunkCoord::ZERO, -8.0, 8.0, -8.0, 8.0, -0.5, AssetId::NONE);
    terrain.colors = vec![[80, 80, 80, 255]; 4];
    let wall_a = make_xz_quad(ChunkCoord::ZERO, -5.0, -1.0, -3.0, 3.0, 0.0, stone_key);
    let wall_b = make_xz_quad(ChunkCoord::ZERO, 1.0, 5.0, -3.0, 3.0, 0.0, stone_key);
    let mut foliage = make_xz_quad(ChunkCoord::ZERO, -2.0, 2.0, -5.0, -1.0, 0.2, foliage_key);
    foliage.double_sided = true;
    foliage.alpha_masked = true;
    foliage.alpha_cutoff = 0.4;

    let default_mat = bridge.chunks.default_material();
    let submeshes_raw = vec![terrain, wall_a, wall_b, foliage];
    let mut resolved = Vec::with_capacity(submeshes_raw.len());
    for m in &submeshes_raw {
        let mat = bridge
            .materials
            .resolve_for_chunk_mesh(
                &mut bridge.assets,
                &mut bridge.scene,
                &bridge.device.device,
                &bridge.device.queue,
                m,
                default_mat,
            )
            .expect("resolve chunk submesh material");
        resolved.push((m.clone(), mat));
    }

    // Terrain uses default_material directly; wall_a and wall_b share the exact same MaterialId.
    assert_eq!(resolved[0].1, default_mat);
    assert_eq!(resolved[1].1, resolved[2].1);
    assert_ne!(resolved[1].1, resolved[3].1);

    // Direct batching check: 4 submeshes collapse into 3 ModelMeshes (wall_a + wall_b merged).
    let direct_prep = prepare_chunk_visual_meshes(
        ChunkCoord::ZERO,
        1,
        &resolved,
        PreparedModelOptions {
            ray_data: bridge.scene.ray_data(),
        },
    )
    .expect("prepare_chunk_visual_meshes");
    assert_eq!(
        direct_prep.mesh_count, 3,
        "expected 2 identical-material wall submeshes to merge into 1 ModelMesh"
    );
    assert_eq!(direct_prep.triangle_count, 8);

    // Submit all 4 submeshes through the background worker pool and flush under budget.
    let ray_data = bridge.scene.ray_data();
    bridge
        .chunks
        .submit_chunk_meshes(ChunkCoord::ZERO, 1, resolved, ray_data);
    bridge.chunks.flush_workers_blocking();
    let stats = bridge
        .chunks
        .flush(
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            ChunkCoord::ZERO,
            ChunkCoord::ZERO,
            32.0,
            ChunkUploadBudget::default(),
        )
        .expect("flush chunk");
    assert_eq!(stats.admitted_chunks, 1);
    assert_eq!(stats.admitted_triangles, 8);

    let pixels = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render multi-submesh chunk");
    let blue_wall_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[2] > px[0].saturating_add(40) && px[2] > px[1].saturating_add(25))
        .count();
    let green_foliage_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[1] > px[0].saturating_add(35) && px[1] > px[2].saturating_add(35))
        .count();
    assert!(
        blue_wall_pixels > 200,
        "expected stone wall submeshes to render blue pixels (not truncated to meshes.first()), got {blue_wall_pixels}"
    );
    assert!(
        green_foliage_pixels > 50,
        "expected foliage submesh to render green pixels, got {green_foliage_pixels}"
    );
}

#[test]
fn pbr_registry_wires_orm_uv_transform_directx_normal_flip_and_fallbacks() {
    let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
        eprintln!("skipping GPU test: no wgpu adapter available");
        return;
    };

    // 1. DirectX normal flip + double-flip guard + RG-only +Z reconstruction unit verification.
    let mut diags = Vec::new();
    let mut dx_img =
        sgl_3d::asset::Image::Rgba8(RgbaImage::from_pixel(4, 4, Rgba([128, 40, 255, 255])));
    assert!(validate_and_fix_normal_map(
        &mut dx_img,
        "assets/textures/brick_directx_normal.png",
        AssetOrigin::LooseDisk,
        false,
        false,
        &mut diags,
    ));
    let sgl_3d::asset::Image::Rgba8(ref rgba) = dx_img else {
        panic!("expected Rgba8");
    };
    assert_eq!(
        rgba.get_pixel(0, 0).0[1],
        215,
        "loose PNG DirectX green channel must flip 40 -> 215"
    );

    // Compiled KTX2 from cache/bundle must NOT be double-flipped unless `flip_normal_green == true`.
    assert!(!validate_and_fix_normal_map(
        &mut dx_img,
        "assets/textures/brick_directx_normal.ktx2",
        AssetOrigin::CompiledCache,
        true,
        false,
        &mut diags,
    ));
    let sgl_3d::asset::Image::Rgba8(ref rgba_after) = dx_img else {
        panic!("expected Rgba8");
    };
    assert_eq!(rgba_after.get_pixel(0, 0).0[1], 215);

    // RG-only normal map (B == 0) reconstructs +Z = 255 at flat (128, 128).
    let mut rg_only =
        sgl_3d::asset::Image::Rgba8(RgbaImage::from_pixel(2, 2, Rgba([128, 128, 0, 255])));
    validate_and_fix_normal_map(
        &mut rg_only,
        "assets/textures/rg_normal.png",
        AssetOrigin::LooseDisk,
        false,
        false,
        &mut diags,
    );
    let sgl_3d::asset::Image::Rgba8(ref rg_rgba) = rg_only else {
        panic!("expected Rgba8");
    };
    assert!(
        rg_rgba.get_pixel(0, 0).0[2] >= 254,
        "expected reconstructed +Z≈255, got {}",
        rg_rgba.get_pixel(0, 0).0[2]
    );

    // 2. Full loose-disk `.mat.ron` kit with ORM, DirectX normal, emissive, UV transform, mask, double-sided, GI opt-out.
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("assets/materials")).unwrap();
    std::fs::create_dir_all(tmp.path().join("assets/textures")).unwrap();
    std::fs::write(
        tmp.path().join("assets/textures/brick_albedo.png"),
        encode_solid_png(4, 4, [200, 120, 90, 255]),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("assets/textures/brick_directx_normal.png"),
        encode_solid_png(4, 4, [128, 30, 255, 255]),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("assets/textures/brick_orm.png"),
        encode_solid_png(4, 4, [255, 180, 20, 255]),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("assets/textures/brick_emissive.png"),
        encode_solid_png(4, 4, [50, 10, 0, 255]),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("assets/materials/brick.mat.ron"),
        r#"(
            name: "brick",
            albedo_texture: Some("assets/textures/brick_albedo.png"),
            normal_texture: Some("assets/textures/brick_directx_normal.png"),
            orm_texture: Some("assets/textures/brick_orm.png"),
            emissive_texture: Some("assets/textures/brick_emissive.png"),
            uv_scale: (2.0, 3.0),
            double_sided: true,
            alpha_masked: true,
            alpha_cutoff: 0.35,
            emits_into_gi: false,
        )"#,
    )
    .unwrap();

    // Also attach a `BundleReader` with compiled KTX2 textures to verify bundle + double-flip guard.
    let bundled_mat_ron = br#"(
        name: "bundled_stone",
        albedo_texture: Some("assets/textures/bundled_albedo.png"),
        normal_texture: Some("assets/textures/bundled_directx_normal.png"),
        orm_texture: Some("assets/textures/bundled_orm.png"),
    )"#;
    let ktx_albedo = encode_rgba8_ktx2(4, 4, true, [180, 180, 180, 255]);
    let ktx_normal = encode_rgba8_ktx2(4, 4, false, [128, 215, 255, 255]);
    let ktx_orm = encode_rgba8_ktx2(4, 4, false, [255, 200, 0, 255]);
    let bundle = build_test_bundle(&[
        ("assets/materials/bundled_stone.mat.ron", bundled_mat_ron),
        ("assets/textures/bundled_albedo.ktx2", &ktx_albedo),
        ("assets/textures/bundled_directx_normal.ktx2", &ktx_normal),
        ("assets/textures/bundled_orm.ktx2", &ktx_orm),
    ]);

    let mut assets = AssetSource::with_project_root(tmp.path());
    assets.set_bundle(bundle);
    let mut registry = PbrMaterialRegistry::new();
    let default_mat = bridge.chunks.default_material();

    // Resolve loose disk kit via slug alias `"brick"` with mesh uv_scale [2.0, 2.0].
    let mut brick_mesh = make_xz_quad(
        ChunkCoord::ZERO,
        0.0,
        4.0,
        0.0,
        4.0,
        0.0,
        AssetId::from_path("brick"),
    );
    brick_mesh.uv_scale = [2.0, 2.0];
    let brick_id = registry
        .resolve_for_chunk_mesh(
            &mut assets,
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            &brick_mesh,
            default_mat,
        )
        .expect("resolve brick kit");
    let brick_info = registry.material_info(brick_id).expect("brick info");
    assert!(
        brick_info.has_albedo
            && brick_info.has_normal
            && brick_info.has_orm
            && brick_info.has_emissive
    );
    assert!(
        brick_info.packed_occlusion,
        "ORM must share identical mr + occlusion texture"
    );
    assert!(
        brick_info.normal_green_flipped,
        "loose PNG DirectX normal must flip once"
    );
    assert!(!brick_info.used_procedural_fallback);
    assert_eq!(brick_info.uv_transform.scale, [4.0, 6.0]);
    assert!(brick_info.double_sided);
    assert!(brick_info.alpha_masked);
    assert!((brick_info.alpha_cutoff - 0.35).abs() < 1e-5);
    assert!(!brick_info.emits_into_gi);

    let sgl_brick = bridge.scene.material(brick_id).expect("scene material");
    assert!(sgl_brick.double_sided);
    assert!(!sgl_brick.emits_into_gi);
    assert!(matches!(sgl_brick.alpha, AlphaMode::Mask { cutoff } if (cutoff - 0.35).abs() < 1e-5));

    // Resolve bundled KTX2 kit via `.mat.ron` path -> stem aliases `.png` -> `.ktx2`, no double-flip!
    let bundled_mesh = make_xz_quad(
        ChunkCoord::ZERO,
        0.0,
        4.0,
        0.0,
        4.0,
        0.0,
        AssetId::from_path("assets/materials/bundled_stone.mat.ron"),
    );
    let bundled_id = registry
        .resolve_for_chunk_mesh(
            &mut assets,
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            &bundled_mesh,
            default_mat,
        )
        .expect("resolve bundled KTX2 kit");
    let bundled_info = registry.material_info(bundled_id).expect("bundled info");
    assert!(bundled_info.has_albedo && bundled_info.has_normal && bundled_info.has_orm);
    assert!(bundled_info.packed_occlusion);
    assert!(
        !bundled_info.normal_green_flipped,
        "compiled bundle KTX2 must NOT be double-flipped"
    );
    assert!(!bundled_info.used_procedural_fallback);

    // 3. Missing kit synthesizes deterministic procedural fallback + warning (never errors).
    let missing_mesh = make_xz_quad(
        ChunkCoord::ZERO,
        0.0,
        4.0,
        0.0,
        4.0,
        0.0,
        AssetId::from_path("assets/materials/does_not_exist.mat.ron"),
    );
    let fallback_id = registry
        .resolve_for_chunk_mesh(
            &mut assets,
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            &missing_mesh,
            default_mat,
        )
        .expect("missing kit should fall back cleanly");
    let fallback_info = registry.material_info(fallback_id).expect("fallback info");
    assert!(fallback_info.used_procedural_fallback);
    assert!(fallback_info.has_albedo && fallback_info.has_normal && fallback_info.has_orm);
    assert!(fallback_info.packed_occlusion);
    assert!(
        registry
            .diagnostics()
            .iter()
            .any(|d| d.contains("procedural fallback")),
        "expected diagnostic warning for missing material kit"
    );
}

#[test]
fn material_hot_reload_rebuilds_resident_chunks_via_set_model() {
    let Ok(mut bridge) = RenderBridge::new_headless(128, 128, 32.0) else {
        eprintln!("skipping GPU test: no wgpu adapter available");
        return;
    };
    let world = make_lit_topdown_world();

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("assets/materials")).unwrap();
    std::fs::create_dir_all(tmp.path().join("assets/textures")).unwrap();
    let tex_disk = tmp.path().join("assets/textures/wall_albedo.png");
    std::fs::write(&tex_disk, encode_solid_png(8, 8, [220, 15, 15, 255])).unwrap();
    std::fs::write(
        tmp.path().join("assets/materials/wall.mat.ron"),
        r#"(
            name: "wall",
            albedo_texture: Some("assets/textures/wall_albedo.png"),
            roughness_factor: 0.7,
        )"#,
    )
    .unwrap();

    bridge.assets.set_project_root(tmp.path());
    let wall_key = AssetId::from_path("assets/materials/wall.mat.ron");
    let quad = make_xz_quad(ChunkCoord::ZERO, -6.0, 6.0, -6.0, 6.0, 0.0, wall_key);

    let default_mat = bridge.chunks.default_material();
    let mat_before = bridge
        .materials
        .resolve_for_chunk_mesh(
            &mut bridge.assets,
            &mut bridge.scene,
            &bridge.device.device,
            &bridge.device.queue,
            &quad,
            default_mat,
        )
        .expect("resolve initial red wall material");

    let ray_data = bridge.scene.ray_data();
    bridge
        .chunks
        .submit_chunk_meshes(ChunkCoord::ZERO, 1, vec![(quad, mat_before)], ray_data);
    bridge.chunks.flush_workers_blocking();

    let frame_red = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render initial red frame");
    let model_id_before = bridge
        .chunks
        .resident_model(ChunkCoord::ZERO)
        .expect("chunk must be resident");

    let red_pixels = frame_red
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > px[1].saturating_add(40) && px[0] > px[2].saturating_add(40))
        .count();
    assert!(
        red_pixels > 2000,
        "expected red-dominant rendered quad before hot-reload, got {red_pixels}"
    );

    // Overwrite texture with bright cyan, notify `AssetSource`, rebuild & flush in-place via `Scene::set_model`.
    std::fs::write(&tex_disk, encode_solid_png(8, 8, [10, 230, 240, 255])).unwrap();
    bridge
        .assets
        .notify_paths_changed(&["assets/textures/wall_albedo.png".to_string()]);
    bridge.sync_assets_and_dirty(&world);
    bridge.chunks.flush_workers_blocking();

    let frame_cyan = bridge
        .render_offscreen_rgba8(&world, 128, 128, 1.0)
        .expect("render hot-reloaded cyan frame");
    let model_id_after = bridge
        .chunks
        .resident_model(ChunkCoord::ZERO)
        .expect("chunk must remain resident");

    assert_eq!(
        model_id_after, model_id_before,
        "hot-reload must replace resident chunk geometry in-place via Scene::set_model"
    );
    assert_eq!(
        bridge.materials.retired_count(),
        0,
        "retired MaterialId must be freed via Scene::remove_material after set_model"
    );

    let cyan_pixels = frame_cyan
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[1] > px[0].saturating_add(40) && px[2] > px[0].saturating_add(40))
        .count();
    assert!(
        cyan_pixels > 2000,
        "expected cyan-dominant rendered quad after hot-reload, got {cyan_pixels}"
    );
}
