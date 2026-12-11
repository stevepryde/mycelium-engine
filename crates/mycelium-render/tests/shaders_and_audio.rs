//! Tests for chunk-relative `AudioBridge` spatial attenuation (`CAP-4`) and
//! `ShaderRegistry` loop-budget / WGSL validation with hot-swap rollback (`REN-9`).

use glam::{Quat, Vec3};
use mycelium_api::{AudioEmitter3d, AudioSettings, Camera3d, SimRole, WorldHost, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_render::{AudioBridge, FloatingOriginTracker};
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};

#[test]
fn audio_bridge_computes_chunk_relative_attenuation_at_large_coordinates() {
    let mut world = World::new(1, 60, SimRole::Standalone);
    let far_chunk = ChunkCoord::new(25_000, 0, -25_000);

    let cam_e = world.reserve_entity();
    world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            cam_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(1.0, 2.0, 3.0),
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam_e, Camera3d::default()).unwrap();

    let clip_asset = AssetId(42);
    let emitter_e = world.reserve_entity();
    world.queue_spawn(emitter_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            emitter_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(6.0, 2.0, 3.0), // 5 m to the right (+X)
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter_e,
            AudioEmitter3d {
                clip: clip_asset,
                volume: 1.0,
                range: 20.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let mut audio = AudioBridge::new_headless();
    audio.load_clip(clip_asset, "torch", vec![1, 2, 3, 4]);
    let origin = FloatingOriginTracker::new(far_chunk, 32.0);
    audio.sync_from_world(&world, &origin);

    let mix = audio
        .emitter_mix(emitter_e)
        .expect("emitter must be tracked and mixed");
    assert!(
        mix.gain > 0.0 && mix.gain < 1.0,
        "expected distance attenuation at 5 m / 20 m range, got {}",
        mix.gain
    );
    assert!(
        mix.pan > 0.9,
        "expected emitter +5 m along +X to pan right, got {}",
        mix.pan
    );
    assert!(mix.right_gain > mix.left_gain);

    world.insert_component(cam_e, AudioSettings { muted: true }).unwrap();
    audio.sync_from_world(&world, &origin);
    assert_eq!(audio.emitter_mix(emitter_e).unwrap().gain, 0.0);

    world.insert_component(cam_e, AudioSettings { muted: false }).unwrap();
    audio.sync_from_world(&world, &origin);
    assert_eq!(audio.emitter_mix(emitter_e).unwrap().gain, mix.gain);
}

fn build_pcm16_wav(sample_rate: u32, freq_hz: f32, num_frames: usize) -> Vec<u8> {
    let data_bytes = (num_frames * 2) as u32;
    let riff_size = 36_u32 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1_u16.to_le_bytes()); // Mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes()); // Block align
    out.extend_from_slice(&16_u16.to_le_bytes()); // 16-bit
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_frames {
        let t = (i as f32) / (sample_rate as f32);
        let s = (t * freq_hz * std::f32::consts::TAU).sin() * 0.5;
        let pcm = (s * 32767.0).round() as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

fn build_test_bundle(entries: &[(&str, &[u8])]) -> mycelium_schema::BundleReader {
    use mycelium_schema::{BUNDLE_ALIGNMENT, BUNDLE_MAGIC, BUNDLE_VERSION, BundleReader};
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

#[test]
fn audio_bridge_auto_loads_disk_and_bundle_clips_hot_reloads_and_plays_sound_events() {
    use mycelium_api::{PlaySoundEvent, SystemCtx, WorldPos3d};
    use mycelium_render::AssetSource;

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("assets/sfx")).unwrap();
    let wav_v1 = build_pcm16_wav(48_000, 440.0, 2_400);
    let wav_v2 = build_pcm16_wav(48_000, 880.0, 2_400);
    let bundle_wav = build_pcm16_wav(48_000, 660.0, 2_400);
    std::fs::write(tmp.path().join("assets/sfx/boom.wav"), &wav_v1).unwrap();

    let bundle = build_test_bundle(&[("assets/sfx/bundled_chime.wav", &bundle_wav)]);

    let mut assets = AssetSource::with_project_root(tmp.path());
    assets.set_bundle(bundle);

    let mut world = World::new(10, 60, SimRole::Standalone);
    let far_chunk = ChunkCoord::new(50_000, 0, -50_000);

    let cam_e = world.reserve_entity();
    world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let em_e = world.reserve_entity();
    world.queue_spawn(em_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    world
        .insert_component(
            cam_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(0.0, 1.5, 0.0),
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam_e, Camera3d::default()).unwrap();

    let boom_id = AssetId::from_path("sfx/boom.wav");
    let chime_id = AssetId::from_path("assets/sfx/bundled_chime.wav");

    world
        .insert_component(
            em_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(10.0, 1.5, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            em_e,
            AudioEmitter3d {
                clip: boom_id,
                volume: 0.9,
                range: 30.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    // Emit both a chunk-far spatial cue (loose disk) and a global 2D cue (from game.bundle).
    {
        let mut ctx = SystemCtx::new(&mut world);
        ctx.emit(PlaySoundEvent::spatial(
            boom_id,
            WorldPos3d::new(far_chunk, Vec3::new(10.0, 0.0, 0.0)),
            30.0,
            0.9,
        ));
        ctx.emit(PlaySoundEvent::global_2d(chime_id, 0.7));
    }

    let mut audio = AudioBridge::new_headless();
    assert!(!audio.is_web_audio_unlocked());
    audio.unlock_web_audio();
    assert!(audio.is_web_audio_unlocked());
    audio.unlock_web_audio(); // idempotent

    let origin = FloatingOriginTracker::new(far_chunk, 32.0);
    audio.sync_from_world_with_assets(&world, &origin, Some(&mut assets));

    assert!(
        audio.engine().has_clip("assets/sfx/boom.wav"),
        "loose disk clip must auto-load under canonical assets/ path"
    );
    assert!(
        audio.engine().has_clip("assets/sfx/bundled_chime.wav"),
        "bundled clip must auto-load from game.bundle"
    );
    assert_eq!(audio.clip_load_count(boom_id), 1);
    assert_eq!(audio.clip_load_count(chime_id), 1);
    assert_eq!(audio.oneshots_played(), 2);

    let mix = audio
        .emitter_mix(em_e)
        .expect("auto-loaded emitter must be tracked");
    assert!(
        mix.pan > 0.9,
        "expected right pan at +10m X, got {}",
        mix.pan
    );
    assert!(mix.right_gain > mix.left_gain);

    // Hot-reload `assets/sfx/boom.wav` on disk and notify AssetSource.
    std::fs::write(tmp.path().join("assets/sfx/boom.wav"), &wav_v2).unwrap();
    assets.notify_paths_changed(&["assets/sfx/boom.wav".to_string()]);
    audio.sync_from_world_with_assets(&world, &origin, Some(&mut assets));

    assert_eq!(
        audio.clip_load_count(boom_id),
        2,
        "hot-reload must re-decode clip into AudioEngine"
    );
    // Subsequent steady-state frame does not reload again.
    audio.sync_from_world_with_assets(&world, &origin, Some(&mut assets));
    assert_eq!(audio.clip_load_count(boom_id), 2);
}

#[cfg(feature = "render-3d")]
#[test]
fn shader_registry_accepts_valid_wgsl_and_rejects_loop_budget_while_preserving_active() {
    use mycelium_render::{RenderDevice, ShaderRegistry};
    use sgl_3d::{MaterialShader, Scene, asset::Material};

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping ShaderRegistry GPU test: no wgpu adapter available");
        return;
    };

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut registry = ShaderRegistry::new();
    let shader_asset = AssetId(7);

    let valid_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}

fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}

fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 4u; i += 1u) {
        out.base_color *= vec4<f32>(params.tint.rgb, 1.0);
    }
    return out;
}
"#;

    let first_id = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "valid_tint",
            valid_wgsl,
        )
        .expect("valid shader must compile");
    assert_eq!(registry.surface_shader_id(shader_asset), Some(first_id));

    // Attach to a material so we also verify bound materials stay valid on rejected reload.
    let mat_id = scene
        .add_materials(
            &gpu.device,
            &gpu.queue,
            &[Material {
                name: "shaded".into(),
                ..Default::default()
            }],
            &[],
        )
        .unwrap()[0];
    let mut mat_vals = scene.material(mat_id).unwrap();
    mat_vals.shader = Some(MaterialShader {
        shader: first_id,
        displacement_bound: 0.0,
    });
    scene.set_material(&gpu.queue, mat_id, mat_vals).unwrap();
    registry.bind_material_shader(shader_asset, mat_id);

    // Shader exceeding SGL3D's `SHADER_LOOP_BUDGET = 256`.
    let over_budget_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}

fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}

fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 300u; i += 1u) {
        out.base_color *= vec4<f32>(0.999, 0.999, 0.999, 1.0);
    }
    return out;
}
"#;

    let err = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "over_budget",
            over_budget_wgsl,
        )
        .expect_err("loop exceeding SHADER_LOOP_BUDGET must be rejected");
    assert_eq!(err.kind, "LoopBudget");
    assert_eq!(
        registry.surface_shader_id(shader_asset),
        Some(first_id),
        "failed reload must preserve previous active shader"
    );
    assert_eq!(
        scene.material(mat_id).unwrap().shader.map(|s| s.shader),
        Some(first_id)
    );

    // Syntax/type error returns Parse diagnostic with line/column while preserving active shader.
    let broken_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    out.nonexistent_field = 1.0;
    return out;
}
"#;
    let parse_err = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "broken",
            broken_wgsl,
        )
        .expect_err("invalid field must fail");
    assert_eq!(parse_err.kind, "Parse");
    assert!(parse_err.line.is_some());
    assert_eq!(registry.surface_shader_id(shader_asset), Some(first_id));
}
