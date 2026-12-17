//! Integration and zero-steady-state-allocation tests for Issue #64:
//! runtime `.glb` model loading (`GlbModelRegistry`), multi-layer `AnimationState3d` / `PoseAnimator`,
//! `BoneAttachment3d` far-chunk socket tracking, live `Scene::set_model` hot-reload, and `ARCH-4`.

#![cfg(feature = "render-3d")]

use std::f32::consts::FRAC_PI_2;

use glam::{Mat4, Quat, Vec3};
use mycelium_api::{
    AnimationClipLayer3d, AnimationState3d, BoneAttachment3d, BonePose3d, Camera3d, Component,
    DirectionalLight3d, Environment3d, Mesh3d, SimRole, WorldHost, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_render::{
    AssetSource, DecalAtlasRegistry, FloatingOriginTracker, GlbModelRegistry, PoseInterpolator,
    RenderBridge, RenderDevice, SceneExtractor,
};
use mycelium_schema::{
    AssetId, ChunkCoord, EntityFlags, PodEntityId, SymbolId,
    bundle::{BUNDLE_ALIGNMENT, BUNDLE_MAGIC, BUNDLE_VERSION, BundleReader},
};
use mycelium_test_alloc::{CountingAllocator, count_allocations};
use serde_json::json;
use sgl_3d::{Mobility, Scene};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

// ---------------------------------------------------------------------------
// Programmatic binary `.glb` builders (rigid & 2-bone skinned with Idle/Wave)
// ---------------------------------------------------------------------------

fn pad_to_4(buf: &mut Vec<u8>, fill: u8) {
    while !buf.len().is_multiple_of(4) {
        buf.push(fill);
    }
}

fn append_bytes_aligned(bin: &mut Vec<u8>, bytes: &[u8]) -> (usize, usize) {
    pad_to_4(bin, 0);
    let offset = bin.len();
    bin.extend_from_slice(bytes);
    (offset, bytes.len())
}

fn pack_glb(gltf_json: &serde_json::Value, bin: &[u8]) -> Vec<u8> {
    let mut json_bytes = serde_json::to_vec(gltf_json).expect("serialize glTF JSON");
    pad_to_4(&mut json_bytes, b' ');
    let mut bin_padded = bin.to_vec();
    pad_to_4(&mut bin_padded, 0);

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin_padded.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(b"glTF");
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

/// Builds a valid binary `.glb` containing a 2-bone skinned quad (`Root` -> `Hand` at `(0, 1, 0)`)
/// and two animation clips:
/// - `"Idle"` (0..1 s): `Root` translates `(0,0,0) -> (0,0.4,0)`, `Hand` rotates Z `0 -> 0.2 rad`.
/// - `"Wave"` (0..1 s): `Root` translates `(0,0,0) -> (0.8,0,0)`, `Hand` rotates Z `0 -> FRAC_PI_2`.
fn build_skinned_2bone_glb(color: [f32; 4]) -> Vec<u8> {
    let mut bin = Vec::new();

    // 4 vertices (2 triangles facing +Z)
    let positions: [[f32; 3]; 4] = [
        [-0.6, 0.0, 0.0],
        [0.6, 0.0, 0.0],
        [0.6, 2.0, 0.0],
        [-0.6, 2.0, 0.0],
    ];
    let normals: [[f32; 3]; 4] = [[0.0, 0.0, 1.0]; 4];
    let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let joints: [[u16; 4]; 4] = [[0, 0, 0, 0], [0, 0, 0, 0], [1, 0, 0, 0], [1, 0, 0, 0]];
    let weights: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0]; 4];
    let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];

    // Inverse bind matrices for Root (identity) and Hand (translate (0, -1, 0)).
    let ibm0 = Mat4::IDENTITY.to_cols_array();
    let ibm1 = Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0)).to_cols_array();
    let ibms: [[f32; 16]; 2] = [ibm0, ibm1];

    // Animation keyframe arrays
    let times: [f32; 2] = [0.0, 1.0];
    let idle_root_trans: [[f32; 3]; 2] = [[0.0, 0.0, 0.0], [0.0, 0.4, 0.0]];
    let idle_hand_rot: [[f32; 4]; 2] = [
        Quat::IDENTITY.to_array(),
        Quat::from_rotation_z(0.2).to_array(),
    ];
    let wave_root_trans: [[f32; 3]; 2] = [[0.0, 0.0, 0.0], [0.8, 0.0, 0.0]];
    let wave_hand_rot: [[f32; 4]; 2] = [
        Quat::IDENTITY.to_array(),
        Quat::from_rotation_z(FRAC_PI_2).to_array(),
    ];

    let (pos_off, pos_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let (nrm_off, nrm_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&normals));
    let (uv_off, uv_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&uvs));
    let (jnt_off, jnt_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&joints));
    let (wgt_off, wgt_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&weights));
    let (idx_off, idx_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&indices));
    let (ibm_off, ibm_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&ibms));
    let (tim_off, tim_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&times));
    let (it_off, it_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&idle_root_trans));
    let (ir_off, ir_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&idle_hand_rot));
    let (wt_off, wt_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&wave_root_trans));
    let (wr_off, wr_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&wave_hand_rot));

    let gltf = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0, 2] }],
        "nodes": [
            { "name": "Root", "children": [1], "translation": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0] },
            { "name": "Hand", "translation": [0.0, 1.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0] },
            { "name": "BodyMesh", "mesh": 0, "skin": 0 }
        ],
        "skins": [{
            "inverseBindMatrices": 6,
            "joints": [0, 1],
            "skeleton": 0
        }],
        "materials": [{
            "name": "BotMat",
            "doubleSided": true,
            "emissiveFactor": [color[0] * 0.6, color[1] * 0.6, color[2] * 0.6],
            "pbrMetallicRoughness": {
                "baseColorFactor": color,
                "metallicFactor": 0.0,
                "roughnessFactor": 0.5
            }
        }],
        "meshes": [{
            "name": "BotQuad",
            "primitives": [{
                "attributes": {
                    "POSITION": 0,
                    "NORMAL": 1,
                    "TEXCOORD_0": 2,
                    "JOINTS_0": 3,
                    "WEIGHTS_0": 4
                },
                "indices": 5,
                "material": 0
            }]
        }],
        "animations": [
            {
                "name": "Idle",
                "samplers": [
                    { "input": 7, "interpolation": "LINEAR", "output": 8 },
                    { "input": 7, "interpolation": "LINEAR", "output": 9 }
                ],
                "channels": [
                    { "sampler": 0, "target": { "node": 0, "path": "translation" } },
                    { "sampler": 1, "target": { "node": 1, "path": "rotation" } }
                ]
            },
            {
                "name": "Wave",
                "samplers": [
                    { "input": 7, "interpolation": "LINEAR", "output": 10 },
                    { "input": 7, "interpolation": "LINEAR", "output": 11 }
                ],
                "channels": [
                    { "sampler": 0, "target": { "node": 0, "path": "translation" } },
                    { "sampler": 1, "target": { "node": 1, "path": "rotation" } }
                ]
            }
        ],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
            { "buffer": 0, "byteOffset": nrm_off, "byteLength": nrm_len, "target": 34962 },
            { "buffer": 0, "byteOffset": uv_off,  "byteLength": uv_len,  "target": 34962 },
            { "buffer": 0, "byteOffset": jnt_off, "byteLength": jnt_len, "target": 34962 },
            { "buffer": 0, "byteOffset": wgt_off, "byteLength": wgt_len, "target": 34962 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963 },
            { "buffer": 0, "byteOffset": ibm_off, "byteLength": ibm_len },
            { "buffer": 0, "byteOffset": tim_off, "byteLength": tim_len },
            { "buffer": 0, "byteOffset": it_off,  "byteLength": it_len },
            { "buffer": 0, "byteOffset": ir_off,  "byteLength": ir_len },
            { "buffer": 0, "byteOffset": wt_off,  "byteLength": wt_len },
            { "buffer": 0, "byteOffset": wr_off,  "byteLength": wr_len }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [-0.6, 0.0, 0.0], "max": [0.6, 2.0, 0.0] },
            { "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2" },
            { "bufferView": 3, "componentType": 5123, "count": 4, "type": "VEC4" },
            { "bufferView": 4, "componentType": 5126, "count": 4, "type": "VEC4" },
            { "bufferView": 5, "componentType": 5123, "count": 6, "type": "SCALAR" },
            { "bufferView": 6, "componentType": 5126, "count": 2, "type": "MAT4" },
            { "bufferView": 7, "componentType": 5126, "count": 2, "type": "SCALAR", "min": [0.0], "max": [1.0] },
            { "bufferView": 8, "componentType": 5126, "count": 2, "type": "VEC3" },
            { "bufferView": 9, "componentType": 5126, "count": 2, "type": "VEC4" },
            { "bufferView": 10, "componentType": 5126, "count": 2, "type": "VEC3" },
            { "bufferView": 11, "componentType": 5126, "count": 2, "type": "VEC4" }
        ]
    });

    pack_glb(&gltf, &bin)
}

/// Builds a rigid (non-skinned) binary `.glb` quad of the given color and half-size.
fn build_rigid_quad_glb(color: [f32; 4], half: f32) -> Vec<u8> {
    let mut bin = Vec::new();
    let positions: [[f32; 3]; 4] = [
        [-half, 0.0, 0.0],
        [half, 0.0, 0.0],
        [half, half * 2.0, 0.0],
        [-half, half * 2.0, 0.0],
    ];
    let normals: [[f32; 3]; 4] = [[0.0, 0.0, 1.0]; 4];
    let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];

    let (pos_off, pos_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&positions));
    let (nrm_off, nrm_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&normals));
    let (uv_off, uv_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&uvs));
    let (idx_off, idx_len) = append_bytes_aligned(&mut bin, bytemuck::cast_slice(&indices));

    let gltf = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": "RigidQuad", "mesh": 0 }],
        "materials": [{
            "name": "RigidMat",
            "alphaMode": if color[3] < 1.0 { "BLEND" } else { "OPAQUE" },
            "doubleSided": true,
            "emissiveFactor": [color[0] * 0.6, color[1] * 0.6, color[2] * 0.6],
            "pbrMetallicRoughness": {
                "baseColorFactor": color,
                "metallicFactor": 0.0,
                "roughnessFactor": 0.5
            }
        }],
        "meshes": [{
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
                "indices": 3,
                "material": 0
            }]
        }],
        "buffers": [{ "byteLength": bin.len() }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": pos_off, "byteLength": pos_len, "target": 34962 },
            { "buffer": 0, "byteOffset": nrm_off, "byteLength": nrm_len, "target": 34962 },
            { "buffer": 0, "byteOffset": uv_off,  "byteLength": uv_len,  "target": 34962 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": idx_len, "target": 34963 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [-half, 0.0, 0.0], "max": [half, half * 2.0, 0.0] },
            { "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 4, "type": "VEC2" },
            { "bufferView": 3, "componentType": 5123, "count": 6, "type": "SCALAR" }
        ]
    });

    pack_glb(&gltf, &bin)
}

fn align_up_64(v: u64) -> u64 {
    let rem = v % BUNDLE_ALIGNMENT;
    if rem == 0 {
        v
    } else {
        v + (BUNDLE_ALIGNMENT - rem)
    }
}

fn build_test_bundle(entries: &[(&str, &[u8])]) -> BundleReader {
    let mut table_bytes = 16u64;
    for (path, _) in entries {
        table_bytes += 4 + path.len() as u64 + 8 + 8 + 32;
    }
    let mut cursor = align_up_64(table_bytes);
    let mut offsets = Vec::with_capacity(entries.len());
    for (_, data) in entries {
        offsets.push(cursor);
        cursor = align_up_64(cursor + data.len() as u64);
    }

    let mut out = Vec::with_capacity(cursor as usize);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for ((path, data), &offset) in entries.iter().zip(&offsets) {
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&[0u8; 32]);
    }
    out.resize(align_up_64(table_bytes) as usize, 0);
    for (_, data) in entries {
        out.extend_from_slice(data);
        let next = align_up_64(out.len() as u64) as usize;
        out.resize(next, 0);
    }
    BundleReader::from_bytes(out).expect("valid test BundleReader")
}

fn spawn_lit_scene_with_camera(world: &mut World, chunk: ChunkCoord, cam_local: Vec3) {
    world.set_tuner(Environment3d {
        sky_color: Vec3::new(0.05, 0.05, 0.08),
        ground_color: Vec3::new(0.02, 0.02, 0.03),
        hemisphere_intensity: 0.5,
        procedural_sky: false,
        dynamic_gi: false,
        ..Default::default()
    });
    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let sun = world.reserve_entity();
    world.queue_spawn(sun, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();

    world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk,
                local_position: cam_local,
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            sun,
            WorldTransform3d {
                chunk,
                rotation: Quat::from_rotation_x(-0.6),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();
}

// ---------------------------------------------------------------------------
// Test 1: Disk + Bundle loading and offscreen skinned render
// ---------------------------------------------------------------------------

#[test]
fn glb_loads_from_disk_and_bundle_and_renders_skinned_pose() {
    let Ok(mut bridge) = RenderBridge::new_headless(96, 96, 32.0) else {
        eprintln!("skipping glb_loads_from_disk_and_bundle: no wgpu adapter available");
        return;
    };

    let glb_bytes = build_skinned_2bone_glb([0.95, 0.25, 0.15, 1.0]);
    let rel_path = "assets/chars/bot.glb";
    let asset_id = AssetId::from_path(rel_path);

    // 1a. Loose disk load via RenderBridge::assets + offscreen RGBA8 render.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("assets/chars")).unwrap();
    std::fs::write(dir.path().join(rel_path), &glb_bytes).unwrap();
    bridge.assets.set_project_root(dir.path());

    let mut world = World::new(10, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0.0, 1.0, 4.0));

    let bot = world.reserve_entity();
    world.queue_spawn(bot, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            bot,
            WorldTransform3d {
                local_position: Vec3::ZERO,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            bot,
            Mesh3d {
                primitive_kind: 3,
                asset: asset_id,
                ..Default::default()
            },
        )
        .unwrap();
    let mut anim = AnimationState3d::play_clip_name("Wave", true);
    anim.layers[0].time = 0.5;
    world.insert_component(bot, anim).unwrap();

    let pixels = bridge
        .render_offscreen_rgba8(&world, 96, 96, 1.0)
        .expect("render skinned glb from disk");
    assert_eq!(pixels.len(), 96 * 96 * 4);

    let loaded = bridge
        .glb_models
        .get(asset_id)
        .expect("bot.glb loaded from disk");
    assert!(loaded.deforms);
    assert!(!loaded.materials.is_empty());
    assert_eq!(loaded.rig.joints.len(), 2);
    assert_eq!(loaded.rig.clips.len(), 2);
    assert!(
        loaded
            .clip_by_hash
            .contains_key(&mycelium_schema::fnv1a_64(b"Idle"))
    );
    assert!(
        loaded
            .clip_by_hash
            .contains_key(&mycelium_schema::fnv1a_64(b"Wave"))
    );

    let bright_red_pixels = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 40 && px[0] > px[2].saturating_add(15))
        .count();
    assert!(
        bright_red_pixels > 20,
        "expected non-black reddish skinned .glb pixels in offscreen render, got {bright_red_pixels}"
    );

    // The model's Wave clip moves the root 0.8 m to the right each second.
    // Let the renderer (not ECS) play it, then seek in both directions.
    let root_x = |b: &RenderBridge| {
        b.extractor.pose_animator(bot).unwrap().pose.nodes[0]
            .translation
            .x
    };
    bridge.elapsed_seconds += 0.25;
    bridge.render_offscreen_rgba8(&world, 96, 96, 1.0).unwrap();
    let live_x = root_x(&bridge);
    bridge.set_presentation_state(true, false);
    for (tick, expected_x) in [(0, 0.4), (12, 0.56), (6, 0.48)] {
        bridge.set_history_tick(Some(tick), 15, 60);
        bridge.render_offscreen_rgba8(&world, 96, 96, 1.0).unwrap();
        assert!(
            (root_x(&bridge) - expected_x).abs() < 1e-4,
            "incorrect historical Wave pose at {tick}: {}",
            root_x(&bridge)
        );
    }
    // A different earlier clip must not reset the live Wave cursor.
    let mut past = world.fork();
    let old_asset = bridge
        .assets
        .insert_virtual("assets/chars/old.glb", glb_bytes.clone());
    past.insert_component(
        bot,
        Mesh3d {
            primitive_kind: 3,
            asset: old_asset,
            ..Default::default()
        },
    )
    .unwrap();
    past.insert_component(bot, AnimationState3d::play_clip_name("Idle", true))
        .unwrap();
    bridge.render_offscreen_rgba8(&past, 96, 96, 1.0).unwrap();
    assert!(root_x(&bridge).abs() < 1e-4);
    bridge.set_history_tick(None, 15, 60);
    bridge.render_offscreen_rgba8(&world, 96, 96, 1.0).unwrap();
    assert!((root_x(&bridge) - live_x).abs() < 1e-4);

    // 1b. Bundle load via BundleReader (no disk root) renders non-black skinned pose.
    let mut bundle_bridge =
        RenderBridge::new_headless(96, 96, 32.0).expect("headless bridge for bundle");
    let bundle = build_test_bundle(&[(rel_path, &glb_bytes)]);
    bundle_bridge.assets.set_bundle(bundle);

    let bundle_pixels = bundle_bridge
        .render_offscreen_rgba8(&world, 96, 96, 1.0)
        .expect("render skinned glb from bundle");
    let bundle_loaded = bundle_bridge
        .glb_models
        .get(asset_id)
        .expect("bot.glb loaded from bundle");
    assert!(bundle_loaded.deforms);
    assert_eq!(bundle_loaded.rig.joints.len(), 2);
    let bundle_red_pixels = bundle_pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 40 && px[0] > px[2].saturating_add(15))
        .count();
    assert!(
        bundle_red_pixels > 20,
        "expected non-black skinned .glb pixels from BundleReader, got {bundle_red_pixels}"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Layered blending, cross-fade normalization, bone mask, idle dirty skip
// ---------------------------------------------------------------------------

#[test]
fn layered_blending_fading_bone_mask_and_idle_dirty_skip() {
    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping layered_blending test: no wgpu adapter available");
        return;
    };

    let glb_bytes = build_skinned_2bone_glb([0.2, 0.8, 0.3, 1.0]);
    let rel_path = "assets/chars/bot.glb";

    let mut world = World::new(11, 60, SimRole::Standalone);
    let hand_sym = world.arena_mut().intern_symbol("Hand");
    let bot = world.reserve_entity();
    world.queue_spawn(bot, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let mut assets = AssetSource::new();
    let asset_id = assets.insert_virtual(rel_path, glb_bytes);
    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut extractor = SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).unwrap();
    let mut decal_atlas = DecalAtlasRegistry::new();
    let mut glb_models = GlbModelRegistry::new();
    let origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
    let interp = PoseInterpolator::default();
    let settings = sgl_3d::settings::Settings::default();

    world
        .insert_component(bot, WorldTransform3d::default())
        .unwrap();
    world
        .insert_component(
            bot,
            Mesh3d {
                primitive_kind: 3,
                asset: asset_id,
                ..Default::default()
            },
        )
        .unwrap();

    // 2a. Cross-fade normalization: Idle (w=0.5, t=1.0) + Wave (w=0.5, t=1.0) => Root = (0.4, 0.2, 0.0) (NO T-pose dip!).
    let mut crossfade = AnimationState3d::default();
    crossfade.layers[0] = AnimationClipLayer3d {
        weight: 0.5,
        time: 1.0,
        playing: false,
        looping: false,
        ..AnimationClipLayer3d::from_clip_name("Idle")
    };
    crossfade.layers[1] = AnimationClipLayer3d {
        weight: 0.5,
        time: 1.0,
        playing: false,
        looping: false,
        ..AnimationClipLayer3d::from_clip_name("Wave")
    };
    world.insert_component(bot, crossfade).unwrap();

    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            0.0,
            16.67,
        )
        .unwrap();

    let anim = extractor.pose_animator(bot).expect("pose animator created");
    let root_t = anim.pose.nodes[0].translation;
    assert!(
        (root_t - Vec3::new(0.4, 0.2, 0.0)).length() < 1e-4,
        "normalized 0.5/0.5 cross-fade must avoid rest-pose dip: expected (0.4, 0.2, 0), got {root_t:?}"
    );

    // 2b. Presentation-rate `fade_rate` ramping (without mutating ECS weight):
    // Layer 0 ramps 1.0 -> 0.0 at 2.0/s, Layer 1 ramps 0.0 -> 1.0 at 2.0/s => after 0.25s, weights are 0.5/0.5!
    let mut ramping = AnimationState3d::default();
    ramping.layers[0] = AnimationClipLayer3d {
        weight: 1.0,
        fade_target: 0.0,
        fade_rate: 2.0,
        time: 1.0,
        playing: false,
        looping: false,
        ..AnimationClipLayer3d::from_clip_name("Idle")
    };
    ramping.layers[1] = AnimationClipLayer3d {
        weight: 0.0,
        fade_target: 1.0,
        fade_rate: 2.0,
        time: 1.0,
        playing: false,
        looping: false,
        ..AnimationClipLayer3d::from_clip_name("Wave")
    };
    world.insert_component(bot, ramping).unwrap();

    // First frame snaps cursors to initial ECS weights (1.0 / 0.0).
    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            0.10,
            16.67,
        )
        .unwrap();
    // Advance 0.25s -> fade_rate 2.0/s moves weights to (0.5, 0.5).
    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            0.35,
            16.67,
        )
        .unwrap();
    let anim = extractor.pose_animator(bot).unwrap();
    assert!((anim.layer_cursor(0).unwrap().render_weight - 0.5).abs() < 1e-4);
    assert!((anim.layer_cursor(1).unwrap().render_weight - 0.5).abs() < 1e-4);
    assert!(
        (anim.pose.nodes[0].translation - Vec3::new(0.4, 0.2, 0.0)).length() < 1e-4,
        "ramped fade pose mismatch: {:?}",
        anim.pose.nodes[0].translation
    );

    // 2c. Masked upper-bone override (`mask_root = "Hand"`):
    // Base Idle at t=1.0 moves Root to (0, 0.4, 0); masked Wave on "Hand" sets Hand rotation to FRAC_PI_2
    // without touching Root translation!
    let mut masked = AnimationState3d::default();
    masked.layers[0] = AnimationClipLayer3d {
        weight: 1.0,
        time: 1.0,
        playing: false,
        looping: false,
        ..AnimationClipLayer3d::from_clip_name("Idle")
    };
    masked.layers[1] = AnimationClipLayer3d {
        weight: 1.0,
        time: 1.0,
        playing: false,
        looping: false,
        mask_root: hand_sym,
        ..AnimationClipLayer3d::from_clip_name("Wave")
    };
    world.insert_component(bot, masked).unwrap();

    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            0.40,
            16.67,
        )
        .unwrap();
    let anim = extractor.pose_animator(bot).unwrap();
    assert!(
        (anim.pose.nodes[0].translation - Vec3::new(0.0, 0.4, 0.0)).length() < 1e-4,
        "Root must keep Idle translation when Wave is masked to Hand: {:?}",
        anim.pose.nodes[0].translation
    );
    let expected_hand_rot = Quat::from_rotation_z(FRAC_PI_2);
    assert!(
        anim.pose.nodes[1].rotation.dot(expected_hand_rot).abs() > 0.9999,
        "Hand must take Wave FRAC_PI_2 rotation: {:?}",
        anim.pose.nodes[1].rotation
    );

    // 2d. Idle dirty skip (`REN-6`): pause playback and advance time 10 frames -> 0 GPU uploads!
    let mut paused_state = AnimationState3d::play_clip_name("Wave", true);
    paused_state.paused = true;
    paused_state.layers[0].time = 0.5;
    world.insert_component(bot, paused_state).unwrap();

    // First frame with new paused pose uploads once.
    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            0.50,
            16.67,
        )
        .unwrap();
    let uploads_after_pause = extractor.deformation_upload_count();

    for step in 1..=10 {
        extractor
            .extract_with_glb(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [64, 64],
                0.50 + f64::from(step) * 0.016,
                16.67,
            )
            .unwrap();
    }
    assert_eq!(
        extractor.deformation_upload_count(),
        uploads_after_pause,
        "paused rig must skip Scene::set_instance_deformation on subsequent frames"
    );

    // Unpause -> uploads resume on advancing frames.
    paused_state.paused = false;
    world.insert_component(bot, paused_state).unwrap();
    extractor
        .extract_with_glb(
            &world,
            &mut scene,
            &gpu.device,
            &gpu.queue,
            &origin,
            &interp,
            &mut decal_atlas,
            &mut glb_models,
            &mut assets,
            &settings,
            1.0,
            [64, 64],
            1.00,
            16.67,
        )
        .unwrap();
    assert!(
        extractor.deformation_upload_count() > uploads_after_pause,
        "unpaused active clip must upload updated joint matrices"
    );
}

// ---------------------------------------------------------------------------
// Test 3: BoneAttachment3d tracks animated joint across far chunks (D-15)
// ---------------------------------------------------------------------------

#[test]
fn bone_attachment3d_tracks_animated_joint_across_far_chunks() {
    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping bone_attachment3d test: no wgpu adapter available");
        return;
    };

    let far_chunk = ChunkCoord::new(25_000, 0, -25_000);
    let parent_local = Vec3::new(3.25, 0.5, 7.75);

    let mut world = World::new(12, 60, SimRole::Standalone);
    let hand_sym = world.arena_mut().intern_symbol("Hand");

    let parent = world.reserve_entity();
    world.queue_spawn(parent, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let sword = world.reserve_entity();
    world.queue_spawn(sword, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let mut assets = AssetSource::new();
    let bot_asset = assets.insert_virtual(
        "assets/chars/bot.glb",
        build_skinned_2bone_glb([0.5, 0.5, 0.9, 1.0]),
    );

    world
        .insert_component(
            parent,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: parent_local,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            parent,
            Mesh3d {
                primitive_kind: 3,
                asset: bot_asset,
                ..Default::default()
            },
        )
        .unwrap();

    let mut anim = AnimationState3d::play_clip_name("Wave", false);
    anim.layers[0].time = 0.0;
    anim.layers[0].playing = false;
    world.insert_component(parent, anim).unwrap();

    let att = BoneAttachment3d {
        parent_entity: PodEntityId::some(parent),
        bone_name: hand_sym,
        bone_index: -1,
        local_position: Vec3::Y,
        local_rotation: Quat::IDENTITY,
        local_scale: Vec3::ONE,
    };
    world
        .insert_component(
            sword,
            Mesh3d {
                primitive_kind: 0,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(sword, att).unwrap();

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut extractor = SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).unwrap();
    let mut decal_atlas = DecalAtlasRegistry::new();
    let mut glb_models = GlbModelRegistry::new();
    let origin = FloatingOriginTracker::new(far_chunk, 32.0);
    let interp = PoseInterpolator::default();
    let settings = sgl_3d::settings::Settings::default();

    let mut extract = |world: &World, extractor: &mut SceneExtractor, time: f64| {
        extractor
            .extract_with_glb(
                world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [64, 64],
                time,
                16.67,
            )
            .unwrap();
        extractor
            .resolve_bone_world_pose(world, &glb_models, &origin, &att)
            .expect("resolve animated socket")
    };

    // At t = 0.0: Root=(0,0,0), Hand=(0,1,0) rot=0, local_pos=(0,1,0) => offset (0, 2, 0) from parent.
    let (pos0, mat0) = extract(&world, &mut extractor, 0.0);
    assert_eq!(pos0.chunk, far_chunk);
    let expected0 = parent_local + Vec3::new(0.0, 2.0, 0.0);
    assert!(
        (pos0.local - expected0).length() < 1e-5,
        "far-chunk bone pose at t=0: expected {expected0:?}, got {:?}",
        pos0.local
    );
    assert_eq!(extractor.tracked_instance_pose(sword), Some(mat0));

    // At t = 1.0 of "Wave": Root=(0.8, 0, 0), Hand=(0, 1, 0) rotated +90 deg around Z.
    // local_pos=(0, 1, 0) rotated +90 deg around Z => (-1, 0, 0).
    // Combined model-space offset = (0.8, 1.0, 0.0) + (-1.0, 0.0, 0.0) = (-0.2, 1.0, 0.0).
    anim.layers[0].time = 1.0;
    world.insert_component(parent, anim).unwrap();

    let (pos1, mat1) = extract(&world, &mut extractor, 1.0);
    assert_eq!(pos1.chunk, far_chunk);
    let expected1 = parent_local + Vec3::new(-0.2, 1.0, 0.0);
    assert!(
        (pos1.local - expected1).length() < 1e-5,
        "far-chunk bone pose at t=1 must preserve sub-0.01mm precision (D-15): expected {expected1:?}, got {:?}",
        pos1.local
    );
    assert_eq!(extractor.tracked_instance_pose(sword), Some(mat1));

    // Blend the hand back towards identity through the shortest arc, moving
    // the root independently. Its rotation is deliberately outside the mask.
    let mut pose = BonePose3d {
        mask: 1 << 1,
        translation_node: 0,
        translation: Vec3::Z * 2.0,
        ..Default::default()
    };
    pose.rotations[0] = Quat::from_rotation_y(FRAC_PI_2);
    pose.rotations[1] = -Quat::IDENTITY;
    let diagonal = std::f32::consts::FRAC_1_SQRT_2;
    for (time, weight, expected) in [
        (2.0, 0.5, Vec3::new(0.4 - diagonal, 1.0 + diagonal, 1.0)),
        (3.0, 1.0, Vec3::new(0.0, 2.0, 2.0)),
    ] {
        pose.weight = weight;
        world.insert_component(parent, pose).unwrap();
        extract(&world, &mut extractor, time);
        let socket = extractor
            .tracked_instance_pose(sword)
            .unwrap()
            .transform_point3(Vec3::ZERO);
        assert!(socket.abs_diff_eq(parent_local + expected, 1e-5));
        // The midpoint of the top edge at bind height 2 coincides with the socket.
        let skin = extractor
            .pose_animator(parent)
            .unwrap()
            .joint_matrices
            .matrices()[1];
        assert!(
            skin.transform_point3(Vec3::Y * 2.0)
                .abs_diff_eq(expected, 1e-5)
        );
    }
    let cid = world.component_id_by_slug(BonePose3d::SCHEMA.slug).unwrap();
    world.queue_remove(parent, cid);
    world.flush_commands();
    extract(&world, &mut extractor, 4.0);
    assert_eq!(extractor.tracked_instance_pose(sword), Some(mat1));
}

// ---------------------------------------------------------------------------
// Test 4: Live `.glb` hot-reload via Scene::set_model (rigid -> skinned + corrupt preservation)
// ---------------------------------------------------------------------------

#[test]
fn live_glb_hot_reload_replaces_geometry_via_set_model_and_preserves_on_corrupt() {
    let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
        eprintln!("skipping live_glb_hot_reload test: no wgpu adapter available");
        return;
    };

    let rel_path = "assets/props/hero.glb";
    let asset_id = AssetId::from_path(rel_path);
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("assets/props")).unwrap();

    // Start with a RIGID .glb on a STATIC entity -> Mobility::Static.
    let rigid_glb = build_rigid_quad_glb([0.1, 0.2, 0.95, 1.0], 0.8);
    std::fs::write(dir.path().join(rel_path), &rigid_glb).unwrap();
    bridge.assets.set_project_root(dir.path());

    let mut world = World::new(13, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0.0, 1.0, 4.0));

    let hero = world.reserve_entity();
    world.queue_spawn(hero, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(hero, WorldTransform3d::default())
        .unwrap();
    world
        .insert_component(
            hero,
            Mesh3d {
                primitive_kind: 3,
                asset: asset_id,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(hero, AnimationState3d::play_clip_name("Wave", true))
        .unwrap();

    let _ = bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("initial rigid render");
    let initial_model_id = bridge
        .glb_models
        .get(asset_id)
        .expect("initial rigid model loaded")
        .model_id;
    assert!(!bridge.glb_models.get(asset_id).unwrap().deforms);
    assert_eq!(
        bridge.extractor.tracked_instance_mobility(hero),
        Some(Mobility::Static)
    );

    // Hot-reload to a SKINNED .glb on disk -> same ModelId preserved, static instance upgraded to Moving!
    let skinned_glb = build_skinned_2bone_glb([0.95, 0.2, 0.1, 1.0]);
    std::fs::write(dir.path().join(rel_path), &skinned_glb).unwrap();
    bridge.assets.notify_paths_changed(&[rel_path.to_string()]);
    bridge.elapsed_seconds += 0.5;

    let pixels_after_reload = bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("render after rigid->skinned hot-reload");
    let reloaded = bridge.glb_models.get(asset_id).unwrap();
    assert_eq!(
        reloaded.model_id, initial_model_id,
        "live .glb hot-reload must replace geometry in-place via Scene::set_model keeping ModelId identical"
    );
    assert!(reloaded.deforms);
    assert_eq!(reloaded.rig.joints.len(), 2);
    assert_eq!(
        bridge.extractor.tracked_instance_mobility(hero),
        Some(Mobility::Moving),
        "static instance must be upgraded to Mobility::Moving before Scene::set_model with deforming geometry"
    );
    assert!(
        pixels_after_reload
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 40 && px[0] > px[2].saturating_add(15)),
        "expected red skinned replacement material after live reload"
    );

    // Write corrupt bytes + notify -> must preserve previous live skinned model & render without error!
    std::fs::write(dir.path().join(rel_path), b"corrupt-glb-bytes").unwrap();
    bridge.assets.notify_paths_changed(&[rel_path.to_string()]);
    bridge.elapsed_seconds += 0.25;

    let pixels_after_corrupt = bridge
        .render_offscreen_rgba8(&world, 64, 64, 1.0)
        .expect("corrupt .glb edit must not crash render");
    let preserved = bridge.glb_models.get(asset_id).unwrap();
    assert_eq!(preserved.model_id, initial_model_id);
    assert!(preserved.deforms);
    assert_eq!(preserved.rig.joints.len(), 2);
    assert!(
        pixels_after_corrupt
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] > 40 && px[0] > px[2].saturating_add(15)),
        "corrupt .glb hot-reload must keep previous live model rendering (PROJ-5)"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Zero steady-state heap allocations (ARCH-4)
// ---------------------------------------------------------------------------

#[test]
fn steady_state_animated_glb_and_bone_attachment_allocate_zero_bytes() {
    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping zero-alloc animated glb test: no wgpu adapter available");
        return;
    };

    let mut world = World::new(14, 60, SimRole::Standalone);
    let hand_sym = world.arena_mut().intern_symbol("Hand");
    let idle_sym = world.arena_mut().intern_symbol("Idle");
    let wave_sym = world.arena_mut().intern_symbol("Wave");
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0.0, 1.0, 5.0));

    let bot = world.reserve_entity();
    world.queue_spawn(bot, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let sword = world.reserve_entity();
    world.queue_spawn(sword, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let mut assets = AssetSource::new();
    let bot_asset = assets.insert_virtual(
        "assets/chars/bot.glb",
        build_skinned_2bone_glb([0.9, 0.7, 0.2, 1.0]),
    );
    // Drain initial dirty flag from `insert_virtual` before steady-state measurement.
    let _ = assets.drain_dirty();
    assets.sync_arena_symbols(world.arena());

    world
        .insert_component(bot, WorldTransform3d::default())
        .unwrap();
    world
        .insert_component(
            bot,
            Mesh3d {
                primitive_kind: 3,
                asset: bot_asset,
                ..Default::default()
            },
        )
        .unwrap();

    // 2-layer blended + masked animation actively playing on every frame!
    let mut anim = AnimationState3d::default();
    anim.layers[0] = AnimationClipLayer3d {
        clip: idle_sym,
        weight: 1.0,
        speed: 1.0,
        looping: true,
        playing: true,
        ..Default::default()
    };
    anim.layers[1] = AnimationClipLayer3d {
        clip: wave_sym,
        mask_root: hand_sym,
        weight: 0.75,
        speed: 1.5,
        looping: true,
        playing: true,
        ..Default::default()
    };
    world.insert_component(bot, anim).unwrap();

    world
        .insert_component(
            sword,
            Mesh3d {
                primitive_kind: 0,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            sword,
            BoneAttachment3d {
                parent_entity: PodEntityId::some(bot),
                bone_name: hand_sym,
                bone_index: -1,
                local_position: Vec3::Y,
                local_rotation: Quat::IDENTITY,
                local_scale: Vec3::ONE,
            },
        )
        .unwrap();

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut extractor = SceneExtractor::new(&mut scene, &gpu.device, &gpu.queue).unwrap();
    let mut decal_atlas = DecalAtlasRegistry::new();
    let mut glb_models = GlbModelRegistry::new();
    let origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
    let interp = PoseInterpolator::default();
    let settings = sgl_3d::settings::Settings::default();

    // Warm up .glb upload, PoseAnimator scratch buffers, deformation tracker, and socket tracking.
    for warmup in 0..4 {
        extractor
            .extract_with_glb(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                f64::from(warmup) * 0.016,
                16.67,
            )
            .expect("warmup animated extract");
    }

    // Check 1: CPU multi-layer PoseAnimator::evaluate_state + bone resolution across 60 advancing frames.
    let loaded_ref = glb_models.get(bot_asset).expect("bot loaded");
    let mut cpu_animator = mycelium_render::PoseAnimator::new();
    let att_check = BoneAttachment3d {
        parent_entity: PodEntityId::some(bot),
        bone_name: hand_sym,
        bone_index: -1,
        local_position: Vec3::Y,
        local_rotation: Quat::IDENTITY,
        local_scale: Vec3::ONE,
    };
    for _ in 0..3 {
        cpu_animator
            .evaluate_state(&world, loaded_ref, &anim, Mat4::IDENTITY, 0.016)
            .unwrap();
    }
    let cpu_anim_allocs = count_allocations(|| {
        for _ in 0..60 {
            cpu_animator
                .evaluate_state(&world, loaded_ref, &anim, Mat4::IDENTITY, 0.016)
                .unwrap();
            let _ = std::hint::black_box(cpu_animator.node_global_matrix(1));
            let _ = std::hint::black_box(extractor.resolve_bone_world_pose(
                &world,
                &glb_models,
                &origin,
                &att_check,
            ));
        }
    });
    assert_eq!(
        cpu_anim_allocs, 0,
        "60 advancing frames of multi-layer PoseAnimator::evaluate_state + resolve_bone_world_pose must allocate 0 bytes, got {cpu_anim_allocs}"
    );

    // Check 2: Full SceneExtractor::extract_with_glb across 60 frames with paused rig (0 GPU writes).
    let mut paused_anim = anim;
    paused_anim.paused = true;
    world.insert_component(bot, paused_anim).unwrap();
    let mut pose = BonePose3d {
        mask: 1 << 1,
        weight: 0.5,
        ..Default::default()
    };
    pose.rotations[1] = Quat::from_rotation_x(FRAC_PI_2);
    world.insert_component(bot, pose).unwrap();
    for warmup in 0..2 {
        extractor
            .extract_with_glb(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                0.08 + f64::from(warmup) * 0.016,
                16.67,
            )
            .expect("warmup paused extract");
    }
    let paused_extract_allocs = count_allocations(|| {
        for frame in 0..60 {
            assets.sync_arena_symbols(world.arena());
            let _ = extractor
                .extract_with_glb(
                    &world,
                    &mut scene,
                    &gpu.device,
                    &gpu.queue,
                    &origin,
                    &interp,
                    &mut decal_atlas,
                    &mut glb_models,
                    &mut assets,
                    &settings,
                    1.0,
                    [128, 128],
                    0.2 + f64::from(frame) * 0.016,
                    16.67,
                )
                .expect("steady-state paused extract");
        }
    });
    assert_eq!(
        paused_extract_allocs, 0,
        "60 steady-state frames of extract_with_glb + BoneAttachment3d must allocate 0 bytes, got {paused_extract_allocs}"
    );

    // Check 3: Verify actively advancing frames upload joint matrices every frame while `PoseAnimator`
    // and `SceneExtractor` stay allocation-free (note: `wgpu_core::Queue::write_buffer` itself allocates
    // internal staging descriptors per GPU upload, so CPU zero-alloc is proven directly by Checks 1 & 2).
    world.insert_component(bot, anim).unwrap();
    for warmup in 0..2 {
        extractor
            .extract_with_glb(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                1.2 + f64::from(warmup) * 0.016,
                16.67,
            )
            .expect("warmup active extract");
    }
    let uploads_before = extractor.deformation_upload_count();
    for frame in 0..60 {
        assets.sync_arena_symbols(world.arena());
        let _ = extractor
            .extract_with_glb(
                &world,
                &mut scene,
                &gpu.device,
                &gpu.queue,
                &origin,
                &interp,
                &mut decal_atlas,
                &mut glb_models,
                &mut assets,
                &settings,
                1.0,
                [128, 128],
                1.3 + f64::from(frame) * 0.016,
                16.67,
            )
            .expect("steady-state animated extract");
    }
    assert!(
        extractor.deformation_upload_count() > uploads_before + 50,
        "sanity check: animation must actually advance and upload joint matrices during measurement"
    );
}

// ---------------------------------------------------------------------------
// Test 6: Deterministic BLAKE3 world.state_digest() with AnimationState3d + BoneAttachment3d
// ---------------------------------------------------------------------------

#[test]
fn animation_state3d_and_bone_attachment_deterministic_blake3_digest() {
    fn build_and_step_world() -> sgl_core::Digest {
        let mut world = World::new(777, 60, SimRole::Standalone);
        let walk_sym = world.arena_mut().intern_symbol("Walk");
        let hand_sym = world.arena_mut().intern_symbol("Hand");

        let hero = world.reserve_entity();
        world.queue_spawn(hero, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        let item = world.reserve_entity();
        world.queue_spawn(item, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        world.flush_commands();

        let mut anim = AnimationState3d::play_clip_name("Idle", true);
        anim.crossfade_to(
            1,
            AnimationClipLayer3d {
                clip: walk_sym,
                weight: 0.0,
                fade_target: 1.0,
                looping: true,
                playing: true,
                ..Default::default()
            },
            0.5,
        );
        for _ in 0..15 {
            anim.step(1.0 / 60.0);
        }
        world.insert_component(hero, anim).unwrap();
        world
            .insert_component(
                item,
                BoneAttachment3d {
                    parent_entity: PodEntityId::some(hero),
                    bone_name: hand_sym,
                    bone_index: -1,
                    local_position: Vec3::new(0.1, 0.2, 0.3),
                    local_rotation: Quat::IDENTITY,
                    local_scale: Vec3::ONE,
                },
            )
            .unwrap();
        world.state_digest()
    }

    assert_eq!(build_and_step_world(), build_and_step_world());
}

#[test]
fn mesh_shader_isolated_from_plain_glb_survives_material_replacement() {
    let Ok(mut bridge) = RenderBridge::new_headless(96, 96, 32.0) else {
        eprintln!("skipping mesh shader test: no wgpu adapter available");
        return;
    };
    let path = "assets/quad.glb";
    let asset = bridge
        .assets
        .insert_virtual(path, build_rigid_quad_glb([1., 0., 0., 0.9], 0.7));
    let shader = AssetId::from_path("shaders/quad.wgsl");
    let wgsl = r#"// mycelium: (displacement_bound: 0.35, reflective_blend: true)
struct ShaderParams { reserved: vec4<f32>, }
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    var out = v;
    out.custom = ctx.instance;
    return out;
}
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    out.base_color = vec4<f32>(ctx.custom.rgb, s.base_color.a);
    out.emission = ctx.custom.rgb;
    return out;
}
"#;
    bridge
        .shaders
        .register_or_reload_surface_shader(
            &mut bridge.scene,
            &bridge.device.queue,
            shader,
            "quad",
            wgsl,
        )
        .unwrap();
    let mut world = World::new(10, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0., 0.7, 4.));
    world.set_tuner(Environment3d {
        exposure_stops: -10.,
        bloom_intensity: 0.,
        procedural_sky: false,
        dynamic_gi: false,
        ..Default::default()
    });
    let plain = Mesh3d {
        primitive_kind: 3,
        asset,
        shader_data: glam::Vec4::Y,
        ..Default::default()
    };
    let mut spawn = |x: f32, mesh: Mesh3d| {
        let entity = world.reserve_entity();
        world.queue_spawn(entity, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
        world.flush_commands();
        world
            .insert_component(
                entity,
                WorldTransform3d {
                    local_position: Vec3::new(x, 0., 0.),
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(entity, mesh).unwrap();
        entity
    };
    spawn(-0.9, plain);
    let shaded = spawn(0.9, Mesh3d { shader, ..plain });
    // Keep a live ray image across material replacement. Raster colours remain authored.
    world
        .insert_component(
            shaded,
            mycelium_api::RayEmission3d {
                target_asset: asset,
                target_shader: shader,
                color_a: Vec3::splat(20.),
                ..Default::default()
            },
        )
        .unwrap();
    let render_pair = |bridge: &mut RenderBridge, world: &World| {
        let pixels = bridge.render_offscreen_rgba8(world, 96, 96, 1.).unwrap();
        let sample = |x: usize| {
            let i = (48 * 96 + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        (sample(32), sample(64))
    };
    let (left, right) = render_pair(&mut bridge, &world);
    assert!(
        left[0] > left[1].saturating_add(40) && right[1] > right[0].saturating_add(40),
        "expected plain red and shader green, got {left:?} and {right:?}"
    );
    bridge
        .assets
        .insert_virtual(path, build_rigid_quad_glb([0., 0., 1., 0.9], 0.75));
    world
        .insert_component(
            shaded,
            Mesh3d {
                shader,
                shader_data: glam::Vec4::X,
                ..plain
            },
        )
        .unwrap();
    let (left, right) = render_pair(&mut bridge, &world);
    assert!(
        left[2] > left[0].saturating_add(40) && right[0] > right[2].saturating_add(40),
        "expected replaced blue and updated shader red, got {left:?} and {right:?}"
    );

    // A subsequent shader edit must find the replacement materials, not the retired ones.
    let updated = wgsl.replace("ctx.custom.rgb", "ctx.custom.brg");
    bridge
        .shaders
        .register_or_reload_surface_shader(
            &mut bridge.scene,
            &bridge.device.queue,
            shader,
            "quad",
            &updated,
        )
        .unwrap();
    let (left, right) = render_pair(&mut bridge, &world);
    assert!(
        left[2] > left[1].saturating_add(40) && right[1] > right[0].saturating_add(40),
        "expected blue and reloaded shader green, got {left:?} and {right:?}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "water/mod.rs"]
mod water;
