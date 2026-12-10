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

fn build_test_wav_pcm16(sample_rate: u32, freq_hz: f32, frames: usize) -> Vec<u8> {
    let data_bytes = (frames * 2) as u32;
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
    for i in 0..frames {
        let t = (i as f32) / (sample_rate as f32);
        let s = (t * freq_hz * std::f32::consts::TAU).sin() * 0.6;
        out.extend_from_slice(&((s * 32767.0).round() as i16).to_le_bytes());
    }
    out
}

fn build_test_wav_f32(sample_rate: u32, freq_hz: f32, frames: usize) -> Vec<u8> {
    let data_bytes = (frames * 4) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36_u32 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&3_u16.to_le_bytes()); // IEEE float
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&32_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let t = (i as f32) / (sample_rate as f32);
        let s = (t * freq_hz * std::f32::consts::TAU).sin() * 0.6;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[test]
fn offline_audio_mixer_mix_world_tick_drains_play_sound_events_loads_wavs_and_detects_spam() {
    use glam::Quat;
    use mycelium_api::{Camera3d, PlaySoundEvent, SystemCtx};
    use mycelium_render::{AssetSource, OfflineAudioMixer};

    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("assets/sfx")).unwrap();
    // 22.05 kHz PCM16 WAV (tests resampling to 48 kHz) and 48 kHz IEEE float32 WAV.
    let loop_wav = build_test_wav_pcm16(22_050, 330.0, 5_512);
    let shot_wav = build_test_wav_f32(48_000, 660.0, 4_800);
    std::fs::write(tmp.path().join("assets/sfx/loop_hum.wav"), &loop_wav).unwrap();
    std::fs::write(tmp.path().join("assets/sfx/shot.wav"), &shot_wav).unwrap();

    let mut assets = AssetSource::with_project_root(tmp.path());
    assets.register_path("assets/sfx/loop_hum.wav");
    assets.register_path("assets/sfx/shot.wav");

    let loop_id = AssetId::from_path("sfx/loop_hum.wav");
    let shot_id = AssetId::from_path("sfx/shot.wav");

    let mut world = World::new(77, 60, SimRole::Standalone);
    let cam = world.reserve_entity();
    world.queue_spawn(cam, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    let emitter = world.reserve_entity();
    world.queue_spawn(emitter, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();

    world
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
    world.insert_component(cam, Camera3d::default()).unwrap();

    world
        .insert_component(
            emitter,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(5.0, 0.0, 0.0), // right side (+X)
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter,
            AudioEmitter3d {
                clip: loop_id,
                volume: 0.7,
                range: 25.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    // Emit one pre-capture sound that `sync_cursor_to_world` must skip.
    {
        let mut ctx = SystemCtx::new(&mut world);
        ctx.emit(PlaySoundEvent::global_2d(AssetId(999), 1.0));
    }

    let mut mixer = OfflineAudioMixer::new();
    mixer.sync_cursor_to_world(&world);

    for tick in 1..=30_u64 {
        if tick == 5 {
            let mut ctx = SystemCtx::new(&mut world);
            ctx.emit(PlaySoundEvent::spatial(
                shot_id,
                WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(6.0, 0.0, 0.0)),
                25.0,
                0.9,
            ));
        }
        mixer.mix_world_tick(tick, 60, &world, 32.0, Some(&mut assets));
    }

    let report = mixer.finalize();
    assert!(
        report
            .voice_events
            .iter()
            .any(|v| v.entity == Some(emitter.raw())),
        "voice_events must log active AudioEmitter3d entity"
    );
    assert!(
        report
            .voice_events
            .iter()
            .any(|v| v.entity.is_none() && v.clip_id == shot_id.0),
        "voice_events must log PlaySoundEvent one-shot with entity: None"
    );
    assert!(
        report.voice_events.iter().all(|v| v.clip_id != 999),
        "pre-capture sound must be skipped after sync_cursor_to_world"
    );
    assert!(
        report.peak_dbfs > -40.0,
        "got peak_dbfs={}",
        report.peak_dbfs
    );
    assert!(
        report.stereo_balance > 0.5,
        "right-side emitter + one-shot must pan right, got {}",
        report.stereo_balance
    );
    assert!(!report.spam_warning);

    // Spam test via PlaySoundEvent: >8 identical cues within 200 ms triggers spam_warning.
    let mut spam_mixer = OfflineAudioMixer::new();
    spam_mixer.sync_cursor_to_world(&world);
    for tick in 1..=12_u64 {
        {
            let mut ctx = SystemCtx::new(&mut world);
            ctx.emit(PlaySoundEvent::spatial(
                shot_id,
                WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(4.0, 0.0, 0.0)),
                20.0,
                0.7,
            ));
        }
        spam_mixer.mix_world_tick(tick, 60, &world, 32.0, Some(&mut assets));
    }
    let spam_report = spam_mixer.finalize();
    assert!(
        spam_report.spam_warning,
        "12 identical PlaySoundEvents in 200 ms must trigger spam_warning"
    );
}
