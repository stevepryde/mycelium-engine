//! Deterministic offline stereo PCM audio bouncer and telemetry analyzer (`CAP-5`, `D-24`).

use std::collections::VecDeque;
use std::f32::consts::TAU;

use glam::Vec3;
use mycelium_api::{AudioEmitter3d, Camera3d, Component, WorldHost, WorldPos3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ChunkCoord, EntityId};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sgl_audio::{Listener3d, SpatialMix, spatialize};

use crate::asset_source::{AssetRevision, AssetSource};
use crate::clip_recorder::{
    decode_encoded_audio_mono_48k, decode_wav_mono_f32, detect_silent_stretches,
};
use crate::origin::normalize_quat_or_identity;

/// Fixed offline bounce sample rate (`48 kHz`, `CAP-5`).
pub const SAMPLE_RATE_HZ: u32 = 48_000;

/// Public alias for [`OfflineAudioBouncer`] (`CAP-5`).
pub type OfflineAudioMixer = OfflineAudioBouncer;

const MANUAL_WAVEFORM_REV: AssetRevision = AssetRevision(u64::MAX);
/// Sliding window duration (`200 ms`) for machine-gun audio spam detection (`CAP-5`).
const SPAM_WINDOW_SEC: f64 = 0.200;
/// Trigger count threshold (`> 8` triggers in `200 ms`) that raises `spam_warning`.
const SPAM_MAX_TRIGGERS_IN_WINDOW: usize = 8;

/// Timestamped voice start event recorded during offline PCM bounce (`CAP-5`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceEventLog {
    pub tick: u64,
    pub time_sec: f32,
    pub clip_id: u64,
    pub entity: Option<u64>,
    pub left_gain: f32,
    pub right_gain: f32,
}

/// Contiguous interval exceeding `0.25 s` below `-60 dBFS` (`CAP-5`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SilentStretch {
    pub start_sec: f32,
    pub duration_sec: f32,
}

/// Quantitative audio quality and spatial balance report (`CAP-5`, `D-24`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioTelemetry {
    pub sample_rate_hz: u32,
    pub total_frames: usize,
    pub duration_sec: f32,
    pub peak_dbfs: f32,
    pub integrated_rms_dbfs: f32,
    pub stereo_balance: f32,
    pub clipping_samples: usize,
    pub silent_stretches: Vec<SilentStretch>,
    pub voice_events: Vec<VoiceEventLog>,
    pub spam_warning: bool,
    pub spam_details: Vec<String>,
}

#[derive(Clone, Debug)]
struct ActiveOneshot {
    asset: AssetId,
    cursor: usize,
    left_gain: f32,
    right_gain: f32,
}

#[derive(Clone, Copy, Debug)]
struct ActiveEmitterState {
    clip: AssetId,
    cursor: usize,
}

/// Deterministic fixed-rate (`48 kHz`) stereo PCM mixer and telemetry collector (`CAP-5`).
#[derive(Default)]
pub struct OfflineAudioBouncer {
    waveforms: FxHashMap<AssetId, Vec<f32>>,
    synthetic_cache: FxHashMap<AssetId, Vec<f32>>,
    loaded_revisions: FxHashMap<AssetId, AssetRevision>,
    missing_revisions: FxHashMap<AssetId, AssetRevision>,
    active_emitters: FxHashMap<u64, ActiveEmitterState>,
    active_oneshots: Vec<ActiveOneshot>,
    samples: Vec<f32>,
    voice_events: Vec<VoiceEventLog>,
    recent_triggers: FxHashMap<AssetId, VecDeque<f64>>,
    spam_assets_reported: FxHashMap<AssetId, usize>,
    spam_warning: bool,
    spam_details: Vec<String>,
    last_sound_seq: u64,
    oneshot_scratch: Vec<(AssetId, Option<WorldPos3d>, f32, f32)>,
    emitter_clip_scratch: Vec<AssetId>,
}

impl OfflineAudioBouncer {
    /// Create a new offline bouncer initialized at `48 kHz` stereo.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronize the internal `PlaySoundEvent` cursor to `world`'s current head so events
    /// emitted before the capture window began are skipped.
    pub fn sync_cursor_to_world(&mut self, world: &World) {
        self.last_sound_seq = world.sound_head_seq();
    }

    /// Register a mono `f32` PCM waveform (at `48 kHz`) for `asset`.
    pub fn register_waveform(&mut self, asset: AssetId, mono_samples: Vec<f32>) {
        self.waveforms.insert(asset, mono_samples);
        self.synthetic_cache.remove(&asset);
        self.missing_revisions.remove(&asset);
        self.loaded_revisions.insert(asset, MANUAL_WAVEFORM_REV);
    }

    /// Decode a RIFF/WAVE buffer (mono or stereo, resampled to 48 kHz) into mono `f32` samples for `asset`.
    pub fn register_wav_bytes(&mut self, asset: AssetId, wav_bytes: &[u8]) -> Result<(), String> {
        let mono = decode_wav_mono_f32(wav_bytes)?;
        self.register_waveform(asset, mono);
        Ok(())
    }

    /// Decode encoded audio bytes (WAV on all targets; MP3/compressed WAV via `rodio` on native)
    /// into 48 kHz mono `f32` samples for `asset`.
    pub fn register_clip_bytes(&mut self, asset: AssetId, bytes: &[u8]) -> Result<(), String> {
        let mono = decode_encoded_audio_mono_48k(bytes)?;
        self.register_waveform(asset, mono);
        Ok(())
    }

    /// Lazily load or hot-reload `asset` from `assets`, falling back to deterministic synthetic
    /// waveforms when the asset is missing or undecodable (`CAP-5`).
    pub fn ensure_asset_loaded(&mut self, asset: AssetId, assets: Option<&mut AssetSource>) {
        if asset.is_none() {
            return;
        }
        let Some(src) = assets else {
            return;
        };
        self.drain_dirty_assets(src);
        let current_rev = src.revision(asset);
        if let Some(&loaded_rev) = self.loaded_revisions.get(&asset)
            && (loaded_rev == MANUAL_WAVEFORM_REV || loaded_rev == current_rev)
        {
            return;
        }
        if src.resolve_path(asset).is_none() {
            return;
        }
        if self.missing_revisions.get(&asset).copied() == Some(current_rev) {
            return;
        }
        match src.load_bytes(asset) {
            Ok(bytes) => {
                let decoded = decode_encoded_audio_mono_48k(bytes.as_slice());
                let loaded_rev = src.revision(asset);
                match decoded {
                    Ok(mono) => {
                        self.waveforms.insert(asset, mono);
                        self.synthetic_cache.remove(&asset);
                        self.missing_revisions.remove(&asset);
                        self.loaded_revisions.insert(asset, loaded_rev);
                    }
                    Err(err) => {
                        log::warn!(
                            "OfflineAudioBouncer: failed decoding audio clip {asset:?}: {err}"
                        );
                        self.missing_revisions.insert(asset, loaded_rev);
                    }
                }
            }
            Err(_) => {
                self.missing_revisions.insert(asset, current_rev);
            }
        }
    }

    /// Resolve the active `Camera3d` listener, drain new `PlaySoundEvent`s from `world`, lazily
    /// load/hot-reload clips from `assets`, and mix one fixed simulation tick (`CAP-5`).
    pub fn mix_world_tick(
        &mut self,
        tick: u64,
        tick_hz: u32,
        world: &World,
        chunk_size: f32,
        mut assets: Option<&mut AssetSource>,
    ) {
        if let Some(src) = assets.as_deref_mut() {
            src.sync_arena_symbols(world.arena());
            self.drain_dirty_assets(src);
        }

        let (listener, listener_chunk) = resolve_world_listener(world);

        // 1. Drain newly emitted `PlaySoundEvent` one-shots from `world`'s non-destructive ring.
        self.oneshot_scratch.clear();
        self.last_sound_seq = world.read_sounds_since(self.last_sound_seq, |ev| {
            if !ev.clip.is_none() {
                self.oneshot_scratch
                    .push((ev.clip, ev.world_pos(), ev.range, ev.volume));
            }
        });
        if assets.is_some() {
            for idx in 0..self.oneshot_scratch.len() {
                let clip = self.oneshot_scratch[idx].0;
                self.ensure_asset_loaded(clip, assets.as_deref_mut());
            }

            // 2. Pre-load any active `AudioEmitter3d` clip assets before mixing.
            self.emitter_clip_scratch.clear();
            if let Some(em_cid) = world.component_id_by_slug(AudioEmitter3d::SCHEMA.slug) {
                world.for_each_read_pages(&[em_cid], &[], &mut |entities, cols| {
                    let em_sz = AudioEmitter3d::SCHEMA.size;
                    for row in 0..entities.len() {
                        let em = AudioEmitter3d::read_component_bytes(
                            &cols[0][row * em_sz..(row + 1) * em_sz],
                        );
                        if em.playing && !em.clip.is_none() {
                            self.emitter_clip_scratch.push(em.clip);
                        }
                    }
                });
            }
            for idx in 0..self.emitter_clip_scratch.len() {
                let clip = self.emitter_clip_scratch[idx];
                self.ensure_asset_loaded(clip, assets.as_deref_mut());
            }
        }

        let oneshots = std::mem::take(&mut self.oneshot_scratch);
        self.mix_tick(
            tick,
            tick_hz,
            &listener,
            listener_chunk,
            chunk_size,
            world,
            &oneshots,
        );
        self.oneshot_scratch = oneshots;
    }

    fn drain_dirty_assets(&mut self, src: &mut AssetSource) {
        if !src.has_dirty() {
            return;
        }
        for id in src.drain_dirty() {
            self.missing_revisions.remove(&id);
            if self.loaded_revisions.get(&id).copied() != Some(MANUAL_WAVEFORM_REV) {
                self.loaded_revisions.remove(&id);
            }
        }
    }

    /// Interleaved stereo `f32` samples accumulated so far (`[L0, R0, L1, R1, ...]`).
    #[must_use]
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    /// Total stereo sample frames mixed so far.
    #[must_use]
    pub fn total_frames(&self) -> usize {
        self.samples.len() / 2
    }

    /// Mix one fixed simulation tick (`48_000 / tick_hz` stereo frames) using `sgl_audio::spatialize` (`CAP-5`).
    #[allow(clippy::too_many_arguments)]
    pub fn mix_tick(
        &mut self,
        tick: u64,
        tick_hz: u32,
        listener: &Listener3d,
        listener_chunk: ChunkCoord,
        chunk_size: f32,
        world: &World,
        oneshots: &[(AssetId, Option<WorldPos3d>, f32, f32)],
    ) {
        let hz = tick_hz.max(1);
        let samples_per_tick = (SAMPLE_RATE_HZ / hz).max(1) as usize;
        let tick_time_sec = (self.total_frames() as f64) / f64::from(SAMPLE_RATE_HZ);
        let tick_time_f32 = tick_time_sec as f32;

        // 1. Register one-shot triggers, check for machine-gun spam, and spawn voices.
        for &(asset, pos_opt, range, volume) in oneshots {
            self.record_trigger_and_check_spam(asset, tick_time_sec);
            let mix = compute_mix(listener, listener_chunk, chunk_size, pos_opt, range, volume);
            self.voice_events.push(VoiceEventLog {
                tick,
                time_sec: tick_time_f32,
                clip_id: asset.0,
                entity: None,
                left_gain: mix.left_gain,
                right_gain: mix.right_gain,
            });
            self.ensure_waveform(asset);
            self.active_oneshots.push(ActiveOneshot {
                asset,
                cursor: 0,
                left_gain: mix.left_gain,
                right_gain: mix.right_gain,
            });
        }

        // Prepare tick mix buffer.
        let start_sample = self.samples.len();
        self.samples
            .resize(start_sample + samples_per_tick * 2, 0.0);

        // 2. Mix active ECS `AudioEmitter3d` entities.
        self.mix_world_emitters(
            tick,
            tick_time_f32,
            samples_per_tick,
            start_sample,
            listener,
            listener_chunk,
            chunk_size,
            world,
        );

        // 3. Mix active one-shots and retire finished voices.
        let mut idx = 0;
        while idx < self.active_oneshots.len() {
            let voice = &mut self.active_oneshots[idx];
            let wf = self
                .waveforms
                .get(&voice.asset)
                .or_else(|| self.synthetic_cache.get(&voice.asset));
            let Some(wf) = wf.filter(|w| !w.is_empty()) else {
                self.active_oneshots.swap_remove(idx);
                continue;
            };
            let count = wf.len().saturating_sub(voice.cursor).min(samples_per_tick);
            for frame in 0..count {
                let s = wf[voice.cursor + frame];
                let out_idx = start_sample + frame * 2;
                self.samples[out_idx] += s * voice.left_gain;
                self.samples[out_idx + 1] += s * voice.right_gain;
            }
            voice.cursor += count;
            if voice.cursor >= wf.len() {
                self.active_oneshots.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mix_world_emitters(
        &mut self,
        tick: u64,
        tick_time_f32: f32,
        samples_per_tick: usize,
        start_sample: usize,
        listener: &Listener3d,
        listener_chunk: ChunkCoord,
        chunk_size: f32,
        world: &World,
    ) {
        let (Some(em_cid), Some(wt_cid)) = (
            world.component_id_by_slug(AudioEmitter3d::SCHEMA.slug),
            world.component_id_by_slug(WorldTransform3d::SCHEMA.slug),
        ) else {
            self.active_emitters.clear();
            return;
        };

        let mut seen_ids = Vec::new();
        let mut pending_emitters = Vec::new();
        world.for_each_read_pages(&[em_cid, wt_cid], &[], &mut |entities, cols| {
            let (em_sz, wt_sz) = (AudioEmitter3d::SCHEMA.size, WorldTransform3d::SCHEMA.size);
            for (row, &entity) in entities.iter().enumerate() {
                let em =
                    AudioEmitter3d::read_component_bytes(&cols[0][row * em_sz..(row + 1) * em_sz]);
                if !em.playing {
                    continue;
                }
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );
                let pos_opt = (em.range > 0.0 && em.range.is_finite())
                    .then(|| WorldPos3d::new(wt.chunk, wt.local_position));
                pending_emitters.push((entity.raw(), em, pos_opt));
            }
        });

        for (eid, em, pos_opt) in pending_emitters {
            seen_ids.push(eid);
            self.ensure_waveform(em.clip);
            let mix = compute_mix(
                listener,
                listener_chunk,
                chunk_size,
                pos_opt,
                em.range,
                em.volume,
            );
            if self
                .active_emitters
                .get(&eid)
                .is_none_or(|prev| prev.clip != em.clip)
            {
                self.voice_events.push(VoiceEventLog {
                    tick,
                    time_sec: tick_time_f32,
                    clip_id: em.clip.0,
                    entity: Some(eid),
                    left_gain: mix.left_gain,
                    right_gain: mix.right_gain,
                });
                self.active_emitters.insert(
                    eid,
                    ActiveEmitterState {
                        clip: em.clip,
                        cursor: 0,
                    },
                );
            }

            let state = self.active_emitters.get_mut(&eid).expect("inserted above");
            let wf = self
                .waveforms
                .get(&em.clip)
                .or_else(|| self.synthetic_cache.get(&em.clip));
            if let Some(wf) = wf.filter(|w| !w.is_empty()) {
                for frame in 0..samples_per_tick {
                    if state.cursor >= wf.len() {
                        if em.looping {
                            state.cursor %= wf.len();
                        } else {
                            break;
                        }
                    }
                    let s = wf[state.cursor];
                    let out_idx = start_sample + frame * 2;
                    self.samples[out_idx] += s * mix.left_gain;
                    self.samples[out_idx + 1] += s * mix.right_gain;
                    state.cursor += 1;
                }
            }
        }
        self.active_emitters.retain(|id, _| seen_ids.contains(id));
    }

    fn record_trigger_and_check_spam(&mut self, asset: AssetId, time_sec: f64) {
        let queue = self.recent_triggers.entry(asset).or_default();
        queue.push_back(time_sec);
        let cutoff = time_sec - SPAM_WINDOW_SEC - 1e-6;
        while queue.front().is_some_and(|&front| front < cutoff) {
            queue.pop_front();
        }
        if queue.len() > SPAM_MAX_TRIGGERS_IN_WINDOW {
            self.spam_warning = true;
            let prev_max = self.spam_assets_reported.get(&asset).copied().unwrap_or(0);
            if queue.len() > prev_max {
                self.spam_assets_reported.insert(asset, queue.len());
                let msg = format!(
                    "clip {} triggered {} times within 200 ms (> {SPAM_MAX_TRIGGERS_IN_WINDOW}) at t={time_sec:.3}s",
                    asset.0,
                    queue.len()
                );
                if prev_max == 0 {
                    self.spam_details.push(msg);
                } else if let Some(last) = self
                    .spam_details
                    .iter_mut()
                    .find(|s| s.starts_with(&format!("clip {} ", asset.0)))
                {
                    *last = msg;
                }
            }
        }
    }

    fn ensure_waveform(&mut self, asset: AssetId) {
        if self.waveforms.contains_key(&asset) || self.synthetic_cache.contains_key(&asset) {
            return;
        }
        // Deterministic pitched tone derived from AssetId so headless/procedural audio
        // produces non-zero waveforms with smooth attack/decay envelopes.
        let freq_hz = 220.0 + ((asset.0.wrapping_mul(73) % 440) as f32);
        let len = (SAMPLE_RATE_HZ / 4) as usize; // 0.25 s = 12,000 samples
        let mut buf = Vec::with_capacity(len);
        let fade = 240.0_f32;
        for i in 0..len {
            let t = (i as f32) / (SAMPLE_RATE_HZ as f32);
            let env_in = ((i as f32) / fade).min(1.0);
            let env_out = (((len - 1 - i) as f32) / fade).min(1.0);
            let sample = (t * freq_hz * TAU).sin() * 0.5 * env_in * env_out;
            buf.push(sample);
        }
        self.synthetic_cache.insert(asset, buf);
    }

    /// Compute [`AudioTelemetry`] across the bounced stereo PCM stream (`CAP-5`).
    #[must_use]
    pub fn finalize(&self) -> AudioTelemetry {
        let total_frames = self.total_frames();
        let duration_sec = (total_frames as f32) / (SAMPLE_RATE_HZ as f32);
        if total_frames == 0 {
            return AudioTelemetry {
                sample_rate_hz: SAMPLE_RATE_HZ,
                total_frames: 0,
                duration_sec: 0.0,
                peak_dbfs: -120.0,
                integrated_rms_dbfs: -120.0,
                stereo_balance: 0.0,
                clipping_samples: 0,
                silent_stretches: Vec::new(),
                voice_events: self.voice_events.clone(),
                spam_warning: self.spam_warning,
                spam_details: self.spam_details.clone(),
            };
        }

        let mut peak = 0.0_f32;
        let mut sum_sq_l = 0.0_f64;
        let mut sum_sq_r = 0.0_f64;
        let mut clipping_samples = 0usize;

        for &[l, r] in self.samples.as_chunks::<2>().0 {
            let al = l.abs();
            let ar = r.abs();
            if al > peak {
                peak = al;
            }
            if ar > peak {
                peak = ar;
            }
            if al > 1.0 {
                clipping_samples += 1;
            }
            if ar > 1.0 {
                clipping_samples += 1;
            }
            sum_sq_l += f64::from(l) * f64::from(l);
            sum_sq_r += f64::from(r) * f64::from(r);
        }

        let total_samples = (total_frames * 2) as f64;
        let rms = ((sum_sq_l + sum_sq_r) / total_samples).sqrt() as f32;
        let rms_l = (sum_sq_l / (total_frames as f64)).sqrt() as f32;
        let rms_r = (sum_sq_r / (total_frames as f64)).sqrt() as f32;
        let stereo_balance = if rms_l + rms_r > 1e-12 {
            ((rms_r - rms_l) / (rms_r + rms_l)).clamp(-1.0, 1.0)
        } else {
            0.0
        };

        let silent_stretches =
            detect_silent_stretches(&self.samples, total_frames, SAMPLE_RATE_HZ, 480, 1e-3, 0.25);

        AudioTelemetry {
            sample_rate_hz: SAMPLE_RATE_HZ,
            total_frames,
            duration_sec,
            peak_dbfs: linear_to_dbfs(peak),
            integrated_rms_dbfs: linear_to_dbfs(rms),
            stereo_balance,
            clipping_samples,
            silent_stretches,
            voice_events: self.voice_events.clone(),
            spam_warning: self.spam_warning,
            spam_details: self.spam_details.clone(),
        }
    }

    /// Encode the bounced stereo stream into a standard 44-byte RIFF/WAVE PCM16 container (`CAP-5`).
    #[must_use]
    pub fn encode_wav_pcm16(&self) -> Vec<u8> {
        let num_samples = self.samples.len();
        let data_bytes = (num_samples * 2) as u32;
        let riff_size = 36_u32.saturating_add(data_bytes);
        let byte_rate = SAMPLE_RATE_HZ * 2 * 2;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);

        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16_u32.to_le_bytes()); // PCM fmt chunk size
        out.extend_from_slice(&1_u16.to_le_bytes()); // PCM format tag
        out.extend_from_slice(&2_u16.to_le_bytes()); // Stereo channels
        out.extend_from_slice(&SAMPLE_RATE_HZ.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&4_u16.to_le_bytes()); // Block align
        out.extend_from_slice(&16_u16.to_le_bytes()); // Bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());

        for &sample in &self.samples {
            let clamped = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            let pcm = (clamped * 32767.0).round() as i16;
            out.extend_from_slice(&pcm.to_le_bytes());
        }
        out
    }
}

fn resolve_world_listener(world: &World) -> (Listener3d, ChunkCoord) {
    let (Some(cam_cid), Some(wt_cid)) = (
        world.component_id_by_slug(Camera3d::SCHEMA.slug),
        world.component_id_by_slug(WorldTransform3d::SCHEMA.slug),
    ) else {
        return (Listener3d::default(), ChunkCoord::ZERO);
    };

    let mut best_priority = i32::MIN;
    let mut best_entity: Option<EntityId> = None;
    let mut best_wt: Option<WorldTransform3d> = None;

    world.for_each_read_pages(&[cam_cid, wt_cid], &[], &mut |entities, cols| {
        let cam_sz = Camera3d::SCHEMA.size;
        let wt_sz = WorldTransform3d::SCHEMA.size;
        for (row, &entity) in entities.iter().enumerate() {
            let cam = Camera3d::read_component_bytes(&cols[0][row * cam_sz..(row + 1) * cam_sz]);
            if !cam.active {
                continue;
            }
            let better = match best_entity {
                None => true,
                Some(prev) => {
                    cam.priority > best_priority || (cam.priority == best_priority && entity < prev)
                }
            };
            if better {
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );
                best_priority = cam.priority;
                best_entity = Some(entity);
                best_wt = Some(wt);
            }
        }
    });

    if let Some(wt) = best_wt {
        let rot = normalize_quat_or_identity(wt.rotation);
        (
            Listener3d {
                position: wt.local_position,
                forward: rot * Vec3::NEG_Z,
                up: rot * Vec3::Y,
            },
            wt.chunk,
        )
    } else {
        (Listener3d::default(), ChunkCoord::ZERO)
    }
}

fn compute_mix(
    listener: &Listener3d,
    listener_chunk: ChunkCoord,
    chunk_size: f32,
    pos_opt: Option<WorldPos3d>,
    range: f32,
    volume: f32,
) -> SpatialMix {
    match pos_opt {
        Some(pos) => {
            let rel = pos.relative_to(listener_chunk, chunk_size);
            spatialize(listener, rel, range, volume)
        }
        None => SpatialMix::centered(volume),
    }
}

#[inline]
fn linear_to_dbfs(amp: f32) -> f32 {
    if amp > 1e-6 {
        (20.0 * amp.log10()).max(-120.0)
    } else {
        -120.0
    }
}
