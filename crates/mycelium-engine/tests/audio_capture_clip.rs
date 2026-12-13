//! Headless `capture_clip` integration test verifying `PlaySoundEvent` + `AudioEmitter3d`
//! auto-loading from project disk, right-panned `stereo_balance`, `voice_events` logging, and
//! machine-gun `spam_warning` detection (`CAP-4`, `CAP-5`, `CAP-6`).
#![cfg(all(feature = "dev", feature = "client"))]

use std::sync::atomic::{AtomicBool, Ordering};

use glam::{Quat, Vec3};
use mycelium_api::WorldHost;
use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::{ToolContent, ToolOutcome};
use mycelium_render::ClipCaptureReport;
use serde_json::json;

const CLIP_HUM: AssetId = AssetId::from_path("sfx/engine_hum.wav");
const CLIP_STEP: AssetId = AssetId::from_path("sfx/step.wav");

static SPAM_MODE: AtomicBool = AtomicBool::new(false);

fn gameplay_audio_system(ctx: &mut SystemCtx<'_>) {
    let tick = ctx.tick();
    if SPAM_MODE.load(Ordering::Relaxed) {
        // Trigger every tick at 60 Hz -> 12 triggers within 200 ms (> 8) -> spam_warning!
        ctx.emit(PlaySoundEvent::spatial(
            CLIP_STEP,
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(5.0, 0.0, 0.0)),
            20.0,
            0.8,
        ));
    } else if tick % 15 == 1 {
        ctx.emit(PlaySoundEvent::spatial(
            CLIP_STEP,
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(6.0, 0.0, 0.0)),
            25.0,
            0.9,
        ));
    }
}

export_game!(
    components: [],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("gameplay_audio", gameplay_audio_system)],
    procgen: [],
    probes: [],
);

fn build_pcm16_wav(sample_rate: u32, freq_hz: f32, num_frames: usize) -> Vec<u8> {
    let data_bytes = (num_frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36_u32 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..num_frames {
        let t = (i as f32) / (sample_rate as f32);
        let s = (t * freq_hz * std::f32::consts::TAU).sin() * 0.65;
        out.extend_from_slice(&((s * 32767.0).round() as i16).to_le_bytes());
    }
    out
}

fn decode_report(outcome: ToolOutcome) -> ClipCaptureReport {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(ToolContent::Text { text }) => serde_json::from_str(&text).expect("parse report"),
            other => panic!("expected Text content, got {other:?}"),
        },
        other => panic!("expected ToolOutcome::Ok, got {other:?}"),
    }
}

#[test]
fn capture_clip_on_fork_bounces_play_sound_events_and_emitters_with_telemetry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("assets/sfx")).unwrap();
    std::fs::write(
        tmp.path().join("assets/sfx/engine_hum.wav"),
        build_pcm16_wav(48_000, 260.0, 12_000),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("assets/sfx/step.wav"),
        build_pcm16_wav(48_000, 520.0, 6_000),
    )
    .unwrap();

    let manifest = RuntimeManifest {
        title: "AudioCaptureTest".into(),
        chunk_size: 32,
        tick_hz: 60,
        sim_radius: 1,
        render_radius: 1,
        world_seed: 123,
        ..RuntimeManifest::default()
    };
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        manifest,
    )
    .expect("init runtime");

    // Spawn Camera3d at origin facing -Z and right-side AudioEmitter3d at +X.
    let cam = rt.world.reserve_entity();
    rt.world
        .queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let emitter = rt.world.reserve_entity();
    rt.world
        .queue_spawn(emitter, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    rt.world.flush_commands();

    rt.world
        .insert_component(
            cam,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::ZERO,
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    rt.world.insert_component(cam, Camera3d::default()).unwrap();

    rt.world
        .insert_component(
            emitter,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 0.0, 0.0),
                ..Default::default()
            },
        )
        .unwrap();
    rt.world
        .insert_component(
            emitter,
            AudioEmitter3d {
                clip: CLIP_HUM,
                volume: 0.75,
                range: 25.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    // Create two headless forks: one clean, one spamming identical PlaySoundEvents.
    for name in ["clean_fork", "spam_fork"] {
        let _ = rt.handle_tool("fork_world", &json!({ "name": name }));
    }

    SPAM_MODE.store(false, Ordering::Relaxed);
    let clean_outcome = rt.handle_tool(
        "capture_clip",
        &json!({
            "target": "clean_fork",
            "duration_ticks": 30,
            "fps": 30,
            "include_audio": true,
        }),
    );
    let clean = decode_report(clean_outcome);
    assert!(clean.wav_path.is_file());
    assert!(clean.contact_sheet_png_path.is_file());
    assert!(
        clean
            .audio_telemetry
            .voice_events
            .iter()
            .any(|v| v.entity == Some(emitter.raw()) && v.clip_id == CLIP_HUM.0),
        "clean capture must log AudioEmitter3d entity voice event"
    );
    assert!(
        clean
            .audio_telemetry
            .voice_events
            .iter()
            .any(|v| v.entity.is_none() && v.clip_id == CLIP_STEP.0),
        "clean capture must log PlaySoundEvent one-shot voice event"
    );
    assert!(
        clean.audio_telemetry.peak_dbfs > -40.0,
        "expected audible peak_dbfs > -40.0, got {}",
        clean.audio_telemetry.peak_dbfs
    );
    assert!(
        clean.audio_telemetry.stereo_balance > 0.5,
        "expected right-panned stereo_balance > 0.5, got {}",
        clean.audio_telemetry.stereo_balance
    );
    assert!(!clean.audio_telemetry.spam_warning);

    let original_audio = std::fs::read(&clean.wav_path).unwrap();
    SPAM_MODE.store(true, Ordering::Relaxed);
    let spam_outcome = rt.handle_tool(
        "capture_clip",
        &json!({
            "target": "spam_fork",
            "duration_ticks": 20,
            "fps": 30,
            "include_audio": true,
        }),
    );
    SPAM_MODE.store(false, Ordering::Relaxed);
    let spam = decode_report(spam_outcome);
    assert_eq!(
        std::fs::read(&clean.wav_path).unwrap(),
        original_audio,
        "capturing another fork overwrote the original clip"
    );
    assert_eq!(
        rt.world.tick(),
        0,
        "recording a fork advanced the live world"
    );
    assert!(
        spam.audio_telemetry.spam_warning,
        "60 Hz identical PlaySoundEvent burst must raise spam_warning in capture_clip"
    );
    assert!(!spam.audio_telemetry.spam_details.is_empty());
}
