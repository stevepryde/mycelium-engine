//! Tests for `OfflineAudioBouncer` (`CAP-5`, `D-24`) and `encode_clip_artifacts` (`CAP-6`):
//! spatial stereo balance, 60 Hz duplicate-footstep spam detection, `4×N` PNG contact sheet,
//! and 48 kHz RIFF/WAVE PCM16 output.

use glam::Vec3;
use mycelium_api::{AudioEmitter3d, SimRole, WorldHost, WorldPos3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_render::{OfflineAudioBouncer, SAMPLE_RATE_HZ, encode_clip_artifacts};
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};
use sgl_audio::Listener3d;

#[test]
fn offline_audio_bouncer_spatial_right_pan_and_spam_detection() {
    let mut world = World::new(1, 60, SimRole::Standalone);
    let emitter_e = world.reserve_entity();
    world.queue_spawn(emitter_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    let ambient_clip = AssetId(101);
    world
        .insert_component(
            emitter_e,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 0.0, 0.0), // +X = right of default listener
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter_e,
            AudioEmitter3d {
                clip: ambient_clip,
                volume: 0.9,
                range: 20.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let listener = Listener3d::default();
    let mut bouncer = OfflineAudioBouncer::new();

    // 1. Mix 60 ticks (1.0 s @ 60 Hz = 48,000 stereo frames) with right-side emitter.
    for tick in 0..60_u64 {
        bouncer.mix_tick(tick, 60, &listener, ChunkCoord::ZERO, 32.0, &world, &[]);
    }

    let telemetry = bouncer.finalize();
    assert_eq!(telemetry.sample_rate_hz, SAMPLE_RATE_HZ);
    assert_eq!(telemetry.total_frames, 48_000);
    assert!((telemetry.duration_sec - 1.0).abs() < 1e-4);
    assert!(
        telemetry.stereo_balance > 0.5,
        "emitter at +X must pan strongly right, got stereo_balance={}",
        telemetry.stereo_balance
    );
    assert!(telemetry.integrated_rms_dbfs.is_finite());
    assert!(telemetry.peak_dbfs.is_finite());
    assert!(telemetry.integrated_rms_dbfs > -60.0);
    assert!(!telemetry.spam_warning);
    assert!(!telemetry.voice_events.is_empty());

    // 2. Inject a 60 Hz duplicate footstep one-shot bug (12 triggers in 200 ms > 8!).
    let footstep_clip = AssetId(202);
    let mut spam_bouncer = OfflineAudioBouncer::new();
    for tick in 0..60_u64 {
        let foot_pos = Some(WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 0.0, -2.0)));
        spam_bouncer.mix_tick(
            tick,
            60,
            &listener,
            ChunkCoord::ZERO,
            32.0,
            &world,
            &[(footstep_clip, foot_pos, 15.0, 0.7)],
        );
    }
    let spam_report = spam_bouncer.finalize();
    assert!(
        spam_report.spam_warning,
        "triggering footstep every tick at 60 Hz (>8 in 200ms) must set spam_warning"
    );
    assert!(!spam_report.spam_details.is_empty());
}

#[test]
fn offline_audio_detects_silent_stretches_and_encodes_clip_artifacts() {
    let world = World::new(2, 60, SimRole::Standalone);
    let listener = Listener3d::default();
    let mut bouncer = OfflineAudioBouncer::new();
    let cue = AssetId(303);

    // 15 ticks (~0.25 s) active one-shot, then 45 ticks (0.75 s) pure silence -> 1.0 s total.
    for tick in 0..60_u64 {
        if tick == 0 {
            bouncer.mix_tick(
                tick,
                60,
                &listener,
                ChunkCoord::ZERO,
                32.0,
                &world,
                &[(cue, None, 0.0, 0.8)],
            );
        } else {
            bouncer.mix_tick(tick, 60, &listener, ChunkCoord::ZERO, 32.0, &world, &[]);
        }
    }

    let telemetry = bouncer.finalize();
    assert_eq!(telemetry.total_frames, 48_000);
    assert!(
        !telemetry.silent_stretches.is_empty(),
        "expected trailing 0.75 s silence to be recorded in silent_stretches"
    );

    // Build 24 synthetic 64x64 RGBA8 frames -> sampling 12 evenly spaced keyframes -> 4x3 PNG sheet!
    let (w, h) = (64_u32, 64_u32);
    let mut frames = Vec::with_capacity(24);
    for f in 0..24_u8 {
        let mut rgba = vec![0_u8; (w * h * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            *px = [f.saturating_mul(10), 120, 220u8.saturating_sub(f * 8), 255];
        }
        frames.push(rgba);
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let report = encode_clip_artifacts(dir.path(), "smoke_clip", w, h, 30, 60, &frames, &bouncer)
        .expect("encode_clip_artifacts");

    assert_eq!(report.frames_captured, 24);
    assert_eq!(report.fps, 30);
    assert_eq!(report.duration_ticks, 60);
    assert!(report.contact_sheet_png_path.is_file());
    assert!(report.wav_path.is_file());

    // Verify 4xN contact sheet PNG dimensions (4 cols x 3 rows = 256 x 192).
    let png_bytes = std::fs::read(&report.contact_sheet_png_path).expect("read png");
    let sheet_img = image::load_from_memory(&png_bytes).expect("decode contact sheet png");
    assert_eq!(sheet_img.width(), w * 4);
    assert_eq!(sheet_img.height(), h * 3);

    // Verify RIFF/WAVE PCM16 header and exact payload size.
    let wav = std::fs::read(&report.wav_path).expect("read wav");
    assert!(wav.len() == 44 + 48_000 * 4);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1); // PCM
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 2); // Stereo
    assert_eq!(
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
        48_000
    );
    assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16); // 16-bit
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize,
        48_000 * 4
    );

    if let Some(mp4) = &report.mp4_path {
        assert!(mp4.is_file());
        assert!(std::fs::metadata(mp4).unwrap().len() > 0);
    }
}
