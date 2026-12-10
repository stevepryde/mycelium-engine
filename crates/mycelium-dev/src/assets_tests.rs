//! Tests for `AssetCompiler` (`PROJ-3`..`PROJ-5`, `D-28`).

use std::io::Cursor;

use image::codecs::hdr::HdrEncoder;
use image::{ImageFormat, Rgb, Rgba, RgbaImage};
use mycelium_protocol::Severity;
use serde_json::json;

use crate::assets::{ASSET_CACHE_DIR, AssetCompiler, MAX_MESH_LODS};
use crate::assets_glb::CompiledMeshManifest;
use crate::bundle::{BUNDLE_FILENAME, BundleReader, pack_bundle};
use crate::compiler::Compiler;

fn pad_to_4(buf: &mut Vec<u8>, byte: u8) {
    while !buf.len().is_multiple_of(4) {
        buf.push(byte);
    }
}

fn build_glb(json_val: &serde_json::Value, bin_data: &[u8]) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(json_val).unwrap();
    pad_to_4(&mut json_bytes, b' ');
    let mut bin_padded = bin_data.to_vec();
    pad_to_4(&mut bin_padded, 0);

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());

    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes()); // "JSON"
    out.extend_from_slice(&json_bytes);

    out.extend_from_slice(&(bin_padded.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x004E_4942u32.to_le_bytes()); // "BIN\0"
    out.extend_from_slice(&bin_padded);
    out
}

fn build_quad_glb(normal_uri: &str, embedded_normal_png: Option<&[u8]>) -> Vec<u8> {
    let positions: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
    ];
    let normals: [[f32; 3]; 4] = [[0.0, 0.0, 1.0]; 4];
    let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];

    let mut bin = Vec::new();
    let pos_off = bin.len();
    for p in positions {
        for f in p {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let norm_off = bin.len();
    for n in normals {
        for f in n {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let uv_off = bin.len();
    for uv in uvs {
        for f in uv {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let idx_off = bin.len();
    for idx in indices {
        bin.extend_from_slice(&idx.to_le_bytes());
    }
    pad_to_4(&mut bin, 0);

    let mut buffer_views = vec![
        json!({ "buffer": 0, "byteOffset": pos_off, "byteLength": 4 * 12 }),
        json!({ "buffer": 0, "byteOffset": norm_off, "byteLength": 4 * 12 }),
        json!({ "buffer": 0, "byteOffset": uv_off, "byteLength": 4 * 8 }),
        json!({ "buffer": 0, "byteOffset": idx_off, "byteLength": 6 * 2 }),
    ];

    let image_entry = if let Some(png_bytes) = embedded_normal_png {
        let img_off = bin.len();
        bin.extend_from_slice(png_bytes);
        pad_to_4(&mut bin, 0);
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": img_off,
            "byteLength": png_bytes.len()
        }));
        json!({
            "name": normal_uri,
            "mimeType": "image/png",
            "bufferView": 4
        })
    } else {
        json!({
            "name": normal_uri,
            "uri": normal_uri
        })
    };

    let gltf_json = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": {
                    "POSITION": 0,
                    "NORMAL": 1,
                    "TEXCOORD_0": 2
                },
                "indices": 3,
                "material": 0
            }]
        }],
        "materials": [{
            "name": "brick_mat",
            "normalTexture": { "index": 0 }
        }],
        "textures": [{ "source": 0, "name": normal_uri }],
        "images": [image_entry],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": buffer_views,
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0] },
            { "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2" },
            { "bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR" }
        ]
    });

    build_glb(&gltf_json, &bin)
}

fn build_grid_glb(divs: u32) -> Vec<u8> {
    let side = divs + 1;
    let mut bin = Vec::new();
    let mut pos_count = 0usize;
    for y in 0..side {
        for x in 0..side {
            for f in [x as f32 / divs as f32, y as f32 / divs as f32, 0.0f32] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
            pos_count += 1;
        }
    }
    let norm_off = bin.len();
    for _ in 0..pos_count {
        for f in [0.0f32, 0.0, 1.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let uv_off = bin.len();
    for y in 0..side {
        for x in 0..side {
            for f in [x as f32 / divs as f32, y as f32 / divs as f32] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
    }
    let idx_off = bin.len();
    let mut idx_count = 0usize;
    for y in 0..divs {
        for x in 0..divs {
            let i0 = (y * side + x) as u16;
            let i1 = i0 + 1;
            let i2 = ((y + 1) * side + x) as u16;
            let i3 = i2 + 1;
            for idx in [i0, i1, i3, i0, i3, i2] {
                bin.extend_from_slice(&idx.to_le_bytes());
                idx_count += 1;
            }
        }
    }

    let gltf_json = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3
            }]
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": pos_count * 12 },
            { "buffer": 0, "byteOffset": norm_off, "byteLength": pos_count * 12 },
            { "buffer": 0, "byteOffset": uv_off, "byteLength": pos_count * 8 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_count * 2 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": pos_count, "type": "VEC3", "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0] },
            { "bufferView": 1, "componentType": 5126, "count": pos_count, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": pos_count, "type": "VEC2" },
            { "bufferView": 3, "componentType": 5123, "count": idx_count, "type": "SCALAR" }
        ]
    });
    build_glb(&gltf_json, &bin)
}

fn encode_png_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, Rgba(px));
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn encode_wav_pcm16(sample_rate: u32, channels: u16, samples: usize) -> Vec<u8> {
    let data_bytes = (samples * usize::from(channels) * 2) as u32;
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out.resize(out.len() + data_bytes as usize, 0);
    out
}

fn encode_hdr_sky(w: usize, h: usize) -> Vec<u8> {
    let pixels = vec![Rgb([0.8f32, 0.9, 1.2]); w * h];
    let mut out = Vec::new();
    let enc = HdrEncoder::new(&mut out);
    enc.encode(&pixels, w, h).unwrap();
    out
}

fn encode_minimal_ttf(num_glyphs: u16, units_per_em: u16) -> Vec<u8> {
    let mut head = [0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&units_per_em.to_be_bytes());

    let mut hhea = [0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());

    let mut maxp = [0u8; 6];
    maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

    let tables: [(&[u8; 4], &[u8]); 3] = [(b"head", &head), (b"hhea", &hhea), (b"maxp", &maxp)];
    let header_len = 12 + tables.len() * 16;
    let mut offset = header_len;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);

    for (tag, data) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        pad_to_4(&mut out, 0);
    }
    out
}

#[test]
fn glb_generates_mikktspace_tangents_lods_collision_and_directx_normal_warning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("assets")).unwrap();

    // 1. Minimal binary GLB quad lacking TANGENT and referencing "brick_directx_normal.png"
    let embedded_png = encode_png_rgba(2, 2, [128, 40, 255, 255]);
    let quad_glb = build_quad_glb("brick_directx_normal.png", Some(&embedded_png));
    std::fs::write(root.join("assets/quad.glb"), &quad_glb).unwrap();

    // Also include an external-URI-only DirectX normal reference to cover non-embedded GLBs
    let ext_glb = build_quad_glb("brick_directx_normal.png", None);
    std::fs::write(root.join("assets/quad_ext.glb"), &ext_glb).unwrap();

    // Multi-triangle grid mesh to verify spatial grid decimation produces multiple LODs (<= 8)
    let grid_glb = build_grid_glb(8);
    std::fs::write(root.join("assets/grid.glb"), &grid_glb).unwrap();

    let summary = AssetCompiler::ingest_all(root).expect("ingest glb assets");
    assert_eq!(summary.total_assets, 3);
    assert_eq!(summary.rebuilt, 3);
    assert_eq!(summary.failed, 0);
    assert!(
        summary
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning
                && d.file.as_deref() == Some("assets/quad.glb")
                && d.message.contains("DirectX")),
        "expected DirectX green-down warning, got {:?}",
        summary.diagnostics
    );

    let cache = root.join(ASSET_CACHE_DIR);
    let manifest_bytes = std::fs::read(cache.join("quad.mesh.json")).unwrap();
    let manifest: CompiledMeshManifest = serde_json::from_slice(&manifest_bytes).unwrap();
    assert!(manifest.generated_tangents);
    assert!(manifest.flipped_green_channel);
    assert_eq!(manifest.collision_vertex_count, 4);
    assert_eq!(manifest.collision_triangle_count, 2);
    assert!(!manifest.lods.is_empty());
    assert!(cache.join("quad.mesh.bin").is_file());

    // Verify embedded DirectX normal image had its green channel flipped (40 -> 215)
    let bin_bytes = std::fs::read(cache.join("quad.mesh.bin")).unwrap();
    assert!(bin_bytes.starts_with(b"MYCEMESH"));
    assert!(bin_bytes.windows(4).any(|w| w == [128, 215, 255, 255]));

    // Verify multi-triangle grid generated >= 2 LOD levels up to MAX_MESH_LODS
    let grid_manifest: CompiledMeshManifest =
        serde_json::from_slice(&std::fs::read(cache.join("grid.mesh.json")).unwrap()).unwrap();
    assert!(grid_manifest.generated_tangents);
    assert!(grid_manifest.lods.len() >= 2 && grid_manifest.lods.len() <= MAX_MESH_LODS);
    assert!(grid_manifest.lods[0].triangle_count > grid_manifest.lods[1].triangle_count);
}

#[test]
fn png_builds_valid_mipmapped_ktx2_and_bundle_includes_compiled_assets() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("assets/textures")).unwrap();
    std::fs::write(
        root.join("assets/textures/albedo.png"),
        encode_png_rgba(8, 8, [200, 100, 50, 255]),
    )
    .unwrap();
    std::fs::write(
        root.join("assets/textures/stone_normal.png"),
        encode_png_rgba(4, 4, [128, 128, 255, 255]),
    )
    .unwrap();

    let summary = AssetCompiler::ingest_all(root).expect("ingest png assets");
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.rebuilt, 2);

    let albedo_ktx2 =
        std::fs::read(root.join(ASSET_CACHE_DIR).join("textures/albedo.ktx2")).unwrap();
    let reader = ktx2::Reader::new(&albedo_ktx2).expect("valid KTX2");
    assert_eq!(reader.header().pixel_width, 8);
    assert_eq!(reader.header().pixel_height, 8);
    assert_eq!(reader.header().level_count, 4);
    assert_eq!(reader.header().format, Some(ktx2::Format::R8G8B8A8_SRGB));
    assert_eq!(reader.levels().count(), 4);

    let normal_ktx2 = std::fs::read(
        root.join(ASSET_CACHE_DIR)
            .join("textures/stone_normal.ktx2"),
    )
    .unwrap();
    let n_reader = ktx2::Reader::new(&normal_ktx2).expect("valid normal KTX2");
    assert_eq!(n_reader.header().format, Some(ktx2::Format::R8G8B8A8_UNORM));
    assert_eq!(n_reader.levels().count(), 3);

    // Bundle packs compiled .ktx2 artifacts and skips raw .png sources
    let bundle_path = root.join(BUNDLE_FILENAME);
    pack_bundle(root, &bundle_path, false).unwrap();
    let bundle_bytes = std::fs::read(&bundle_path).unwrap();
    let bundle = BundleReader::from_slice(&bundle_bytes).unwrap();
    assert!(bundle.get("assets/textures/albedo.ktx2").is_some());
    assert!(bundle.get("assets/textures/albedo.png").is_none());
}

#[test]
fn wav_hdr_ttf_validation_resilience_and_blake3_cache_hits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("assets/audio")).unwrap();
    std::fs::create_dir_all(root.join("assets/fonts")).unwrap();
    std::fs::create_dir_all(root.join("assets/skies")).unwrap();
    std::fs::create_dir_all(root.join("assets/models")).unwrap();

    let valid_wav = encode_wav_pcm16(44_100, 1, 64);
    let valid_hdr = encode_hdr_sky(8, 4);
    let valid_ttf = encode_minimal_ttf(4, 1000);
    let valid_glb = build_quad_glb("brick_normal.png", None);

    std::fs::write(root.join("assets/audio/hit.wav"), &valid_wav).unwrap();
    std::fs::write(root.join("assets/skies/noon.hdr"), &valid_hdr).unwrap();
    std::fs::write(root.join("assets/fonts/ui.ttf"), &valid_ttf).unwrap();
    std::fs::write(root.join("assets/models/crate.glb"), &valid_glb).unwrap();

    // First pass: rebuilds all 4 assets
    let first = AssetCompiler::ingest_all(root).expect("first ingest");
    assert_eq!(first.total_assets, 4);
    assert_eq!(first.rebuilt, 4);
    assert_eq!(first.cached_hits, 0);
    assert_eq!(first.failed, 0);

    let cache = root.join(ASSET_CACHE_DIR);
    let pmrem_bytes = std::fs::read(cache.join("skies/noon.pmrem")).unwrap();
    assert!(pmrem_bytes.starts_with(b"MYCEENV1"));
    assert_eq!(pmrem_bytes.len(), 20 + 6 * 16 * 16 * 3 * 4);
    let cached_ttf_before = std::fs::read(cache.join("fonts/ui.ttf")).unwrap();
    let cached_mesh_before = std::fs::read(cache.join("models/crate.mesh.bin")).unwrap();

    // Second pass with unchanged files hits BLAKE3 cache
    let second = AssetCompiler::ingest_all(root).expect("second ingest");
    assert_eq!(second.total_assets, 4);
    assert_eq!(second.rebuilt, 0);
    assert!(second.cached_hits >= 3);
    assert_eq!(second.cached_hits, 4);
    assert_eq!(second.failed, 0);

    // Corrupt .glb and .ttf; also corrupt .wav sample rate -> errors emitted & cached artifacts preserved!
    std::fs::write(root.join("assets/models/crate.glb"), b"not-a-glb").unwrap();
    std::fs::write(root.join("assets/fonts/ui.ttf"), b"not-a-ttf").unwrap();
    std::fs::write(
        root.join("assets/audio/bad.wav"),
        encode_wav_pcm16(4_000, 1, 32),
    )
    .unwrap();

    let third = AssetCompiler::ingest_all(root).expect("third ingest");
    assert!(third.has_errors());
    assert_eq!(third.failed, 3);
    assert_eq!(third.cached_hits, 2); // noon.hdr and hit.wav still cached
    assert!(third.diagnostics.iter().any(|d| {
        d.severity == Severity::Error && d.file.as_deref() == Some("assets/models/crate.glb")
    }));
    assert!(third.diagnostics.iter().any(|d| {
        d.severity == Severity::Error && d.file.as_deref() == Some("assets/fonts/ui.ttf")
    }));
    assert!(third.diagnostics.iter().any(|d| {
        d.severity == Severity::Error && d.file.as_deref() == Some("assets/audio/bad.wav")
    }));

    // Previous valid cached artifacts must remain intact
    assert_eq!(
        std::fs::read(cache.join("fonts/ui.ttf")).unwrap(),
        cached_ttf_before
    );
    assert_eq!(
        std::fs::read(cache.join("models/crate.mesh.bin")).unwrap(),
        cached_mesh_before
    );

    // Compiler::status exposes AssetIngestSummary
    let compiler = Compiler::new(root.to_path_buf());
    assert_eq!(compiler.status().assets.total_assets, 5);
    assert_eq!(compiler.status().assets.failed, 3);
}
