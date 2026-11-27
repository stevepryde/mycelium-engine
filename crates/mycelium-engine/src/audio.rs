//! Client-side audio driver bridging [`mycelium_core::World`] audio components
//! and one-shot cues to [`sgl_audio::AudioEngine`].

use std::collections::HashSet;

use mycelium_core::{ContentSource, EntityId, Value, World};
use sgl_audio::{AudioEngine, EmitterState, Listener3d};

/// Drives live or headless spatial audio from a [`World`] each fixed step.
pub(crate) struct AudioPlayer {
    engine: AudioEngine,
    /// Clip paths whose last read from `ContentSource` failed, so we do not
    /// re-read missing files every tick until hot-reload reports a change.
    missing_clips: HashSet<String>,
    #[cfg(test)]
    played_cues: Vec<mycelium_core::SoundCue>,
}

impl AudioPlayer {
    /// Open the default native audio output device, falling back cleanly to
    /// [`Self::headless`] when no audio device is available.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn open() -> Self {
        let engine = AudioEngine::open().unwrap_or_else(|_| AudioEngine::headless());
        Self {
            engine,
            missing_clips: HashSet::new(),
            #[cfg(test)]
            played_cues: Vec::new(),
        }
    }

    /// Create a deterministic headless audio driver that never touches audio
    /// hardware.
    pub(crate) fn headless() -> Self {
        Self {
            engine: AudioEngine::headless(),
            missing_clips: HashSet::new(),
            #[cfg(test)]
            played_cues: Vec::new(),
        }
    }

    /// Unlock a suspended browser Web Audio context after user interaction.
    /// No-op on native targets and headless mode.
    pub(crate) fn resume(&mut self) {
        self.engine.resume();
    }

    /// Synchronize listener pose, active `audio_source3d` emitters, and queued
    /// one-shot sound cues from `world`, then update spatial gains.
    pub(crate) fn sync(&mut self, world: &mut World, source: &dyn ContentSource) {
        self.sync_listener(world);
        self.sync_emitters(world, source);
        self.drain_cues(world, source);
        self.engine.update();
    }

    /// Reload or drop cached clip bytes for any files reported as changed by
    /// hot-reload, and clear missing-clip caches so newly added clips load on
    /// the next sync.
    #[cfg_attr(not(any(feature = "editor", test)), allow(dead_code))]
    pub(crate) fn reload_clips(&mut self, changed: &[String], source: &dyn ContentSource) {
        for path in changed {
            self.missing_clips.remove(path);
            if self.engine.has_clip(path) {
                match source.read(path) {
                    Ok(bytes) => self.engine.load_clip(path, bytes),
                    Err(_) => self.engine.remove_clip(path),
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn emitter_mix(&self, id: EntityId) -> Option<sgl_audio::SpatialMix> {
        self.engine.emitter_mix(id.0)
    }

    #[cfg(test)]
    pub(crate) fn engine(&self) -> &AudioEngine {
        &self.engine
    }

    #[cfg(test)]
    pub(crate) fn played_cues(&self) -> &[mycelium_core::SoundCue] {
        &self.played_cues
    }

    fn sync_listener(&mut self, world: &World) {
        let Some(id) = world.active_audio_listener() else {
            self.engine.set_listener(Listener3d::default());
            self.engine.set_master_volume(1.0);
            self.engine.set_muted(false);
            self.engine.set_paused(false);
            return;
        };

        let mat = world.world_transform3d(id);
        let (px, py, pz) = world.world_position(id);
        let forward = (-mat.z_axis.truncate())
            .try_normalize()
            .unwrap_or_else(|| [0.0, 0.0, -1.0].into());
        let up = mat
            .y_axis
            .truncate()
            .try_normalize()
            .unwrap_or_else(|| [0.0, 1.0, 0.0].into());
        self.engine.set_listener(Listener3d {
            position: [px as f32, py as f32, pz as f32].into(),
            forward,
            up,
        });

        if let Some(listener) = world.component(id, "audio_listener") {
            let raw_volume = listener
                .get("volume")
                .and_then(Value::as_f64)
                .unwrap_or(1.0);
            let volume = if raw_volume.is_finite() {
                raw_volume.clamp(0.0, 2.0) as f32
            } else {
                0.0
            };
            let muted = listener
                .get("muted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let paused = listener
                .get("paused")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.engine.set_master_volume(volume);
            self.engine.set_muted(muted);
            self.engine.set_paused(paused);
        } else {
            self.engine.set_master_volume(1.0);
            self.engine.set_muted(false);
            self.engine.set_paused(false);
        }
    }

    fn sync_emitters(&mut self, world: &World, source: &dyn ContentSource) {
        let emitter_ids: Vec<EntityId> = world
            .entities_with(&["audio_source3d"])
            .filter(|&id| world.effective_enabled(id))
            .collect();
        let mut live_ids = HashSet::with_capacity(emitter_ids.len());
        for id in emitter_ids {
            let Some(src) = world.component(id, "audio_source3d") else {
                continue;
            };
            let clip = src
                .get("clip")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let volume = src.get("volume").and_then(Value::as_f64).unwrap_or(1.0) as f32;
            let range = src.get("range").and_then(Value::as_f64).unwrap_or(16.0);
            let looping = src.get("looping").and_then(Value::as_bool).unwrap_or(true);
            let playing = src.get("playing").and_then(Value::as_bool).unwrap_or(true);

            self.ensure_clip(&clip, source);
            let position = if range > 0.0 {
                let (x, y, z) = world.world_position(id);
                Some([x as f32, y as f32, z as f32].into())
            } else {
                None
            };
            live_ids.insert(id.0);
            self.engine.sync_emitter(
                id.0,
                EmitterState {
                    clip,
                    position,
                    range: range as f32,
                    volume,
                    playing,
                    looping,
                },
            );
        }
        self.engine.retain_emitters(&live_ids);
    }

    fn drain_cues(&mut self, world: &mut World, source: &dyn ContentSource) {
        for cue in world.drain_sound_cues() {
            if cue.clip.is_empty() {
                continue;
            }
            self.ensure_clip(&cue.clip, source);
            let spatial = cue.position.and_then(|(x, y, z)| {
                (cue.range > 0.0).then(|| ([x as f32, y as f32, z as f32].into(), cue.range as f32))
            });
            if self
                .engine
                .play_oneshot(&cue.clip, cue.volume as f32, spatial)
            {
                #[cfg(test)]
                self.played_cues.push(cue);
            }
        }
    }

    fn ensure_clip(&mut self, clip: &str, source: &dyn ContentSource) {
        if clip.is_empty() || self.engine.has_clip(clip) || self.missing_clips.contains(clip) {
            return;
        }
        match source.read(clip) {
            Ok(bytes) => {
                self.engine.load_clip(clip, bytes);
            }
            Err(_) => {
                self.missing_clips.insert(clip.to_string());
            }
        }
    }
}
