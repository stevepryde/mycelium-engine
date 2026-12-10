//! Unit tests for the shared `AssetSource` contract (§5.3.2):
//! - Virtual override -> loose disk -> `game.bundle` fallback priority
//! - `.ktx2` (`R8G8B8A8_SRGB` & `R8G8B8A8_UNORM`) stem-aliased under `.png` inside `game.bundle`
//! - `sync_arena_symbols` incremental cursor and `notify_paths_changed` revision bump + `drain_dirty`

use mycelium_ecs::Arena;
use mycelium_render::AssetSource;
use mycelium_schema::{AssetId, BUNDLE_ALIGNMENT, BUNDLE_MAGIC, BUNDLE_VERSION, BundleReader};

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
        // Note: `BundleReader::from_bytes` doesn't require verify_hashes unless explicitly called,
        // so we can populate zero hashes or exact hashes; let's compute real BLAKE3 via `sgl_core`?
        // Actually `BundleReader` only checks hashes in `verify_hashes`. Here we store zeros.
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

#[test]
fn lookup_priority_virtual_then_disk_then_bundle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("assets/data")).unwrap();

    let rel = "assets/data/config.txt";
    let id = AssetId::from_path(rel);

    let bundle = build_test_bundle(&[(rel, b"from_bundle")]);
    let mut src = AssetSource::with_project_root(root);
    src.set_bundle(bundle);

    // 1. Only in bundle -> returns bundle payload.
    assert_eq!(src.load_utf8(id).unwrap(), "from_bundle");

    // 2. Write loose file on disk -> loose disk beats bundle.
    std::fs::write(root.join(rel), b"from_disk").unwrap();
    assert_eq!(src.load_utf8(id).unwrap(), "from_disk");

    // 3. Insert virtual override -> virtual beats disk and bundle.
    let vid = src.insert_virtual(rel, b"from_virtual".to_vec());
    assert_eq!(vid, id);
    assert_eq!(src.load_utf8(id).unwrap(), "from_virtual");

    // 4. Remove virtual -> falls back to disk.
    assert!(src.remove_virtual(rel));
    assert_eq!(src.load_utf8(id).unwrap(), "from_disk");
}

#[test]
fn bundle_ktx2_stem_aliasing_decodes_srgb_and_unorm_for_2d_and_3d() {
    let rgba_srgb: Vec<u8> = [220u8, 40, 80, 255].repeat(4 * 4);
    let rgba_unorm: Vec<u8> = [128u8, 128, 255, 255].repeat(4 * 4);

    let ktx_srgb = encode_uncompressed_ktx2(4, 4, ktx2::Format::R8G8B8A8_SRGB, &rgba_srgb);
    let ktx_unorm = encode_uncompressed_ktx2(4, 4, ktx2::Format::R8G8B8A8_UNORM, &rgba_unorm);

    let bundle = build_test_bundle(&[
        ("assets/textures/test.ktx2", &ktx_srgb),
        ("assets/textures/test_normal.ktx2", &ktx_unorm),
    ]);

    let mut src = AssetSource::new();
    src.set_bundle(bundle);

    // Query via raw `.png` path (and stripped `"textures/test.png"` path) -> aliases to `.ktx2`!
    let png_id = AssetId::from_path("assets/textures/test.png");
    let stripped_png_id = AssetId::from_path("textures/test.png");
    let normal_png_id = AssetId::from_path("assets/textures/test_normal.png");

    let img_srgb = src
        .load_rgba8_image(png_id)
        .expect("decode srgb ktx2 via .png alias");
    assert_eq!(img_srgb.dimensions(), (4, 4));
    assert_eq!(img_srgb.get_pixel(0, 0).0, [220, 40, 80, 255]);

    let img_stripped = src
        .load_rgba8_image(stripped_png_id)
        .expect("decode via stripped textures/ alias");
    assert_eq!(img_stripped.get_pixel(1, 1).0, [220, 40, 80, 255]);

    let img_unorm = src
        .load_rgba8_image(normal_png_id)
        .expect("decode unorm ktx2 via .png alias");
    assert_eq!(img_unorm.get_pixel(0, 0).0, [128, 128, 255, 255]);

    #[cfg(feature = "render-3d")]
    {
        let sgl_img = src
            .load_sgl3d_image(png_id)
            .expect("decode sgl_3d::asset::Image from ktx2 alias");
        match sgl_img {
            sgl_3d::asset::Image::Rgba8(raw) => {
                assert_eq!(raw.dimensions(), (4, 4));
                assert_eq!(raw.get_pixel(0, 0).0, [220, 40, 80, 255]);
            }
            other => panic!("expected Image::Rgba8 for uncompressed KTX2, got {other:?}"),
        }
    }
}

#[test]
fn sync_arena_symbols_and_notify_paths_changed_track_revisions_and_dirty() {
    let mut arena = Arena::default();
    let _ = arena.intern_symbol("plain_tag");
    let _ = arena.intern_symbol("./assets\\decals\\burn.png");

    let mut src = AssetSource::new();
    src.sync_arena_symbols(&arena);

    let burn_id = AssetId::from_path("assets/decals/burn.png");
    assert_eq!(src.resolve_path(burn_id), Some("assets/decals/burn.png"));

    // Incremental sync picks up only newly interned symbols.
    let _ = arena.intern_symbol("shaders/water.wgsl");
    src.sync_arena_symbols(&arena);
    let wgsl_id = AssetId::from_path("shaders/water.wgsl");
    assert_eq!(src.resolve_path(wgsl_id), Some("shaders/water.wgsl"));

    let rev_before = src.revision(burn_id);
    src.notify_paths_changed(&["assets/decals/burn.png".to_string()]);
    let rev_after = src.revision(burn_id);
    assert!(rev_after > rev_before);
    assert!(src.has_dirty());

    let drained: Vec<AssetId> = src.drain_dirty().collect();
    assert!(drained.contains(&burn_id));
    assert!(!src.has_dirty());
}
