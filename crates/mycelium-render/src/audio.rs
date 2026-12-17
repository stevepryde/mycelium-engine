//! Live/headless spatial audio bridge wrapping `sgl_audio::AudioEngine` (`CAP-4`, `ARCH-4`).

use glam::{Quat, Vec3};
use mycelium_api::{
    AudioEmitter3d, AudioSettings, Camera3d, Component, PlaySoundEvent, WorldHost, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ComponentId, EntityId};
use rustc_hash::FxHashMap;
use sgl_audio::{AudioEngine, AudioError, ClipId, EmitterState, Listener3d, SpatialMix};

use crate::asset_source::{AssetRevision, AssetSource};
use crate::origin::{FloatingOriginTracker, normalize_quat_or_identity};

#[cfg(not(target_arch = "wasm32"))]
mod output;

const MANUAL_CLIP_REVISION: u64 = u64::MAX;

#[derive(Clone, Debug)]
struct LoadedClipEntry {
    name: String,
    clip_id: ClipId,
    /// `MANUAL_CLIP_REVISION` (`u64::MAX`) pins clips registered explicitly via [`AudioBridge::load_clip`]
    /// so `AssetSource` never clobbers programmatic/test clips.
    revision: u64,
    /// Monotonic counter incremented every time [`AudioEngine::load_clip`] runs for this asset,
    /// ensuring hot-reloaded clips re-sync stationary emitters even when position/volume are unchanged.
    load_count: u64,
    dirty: bool,
    // Only manual clips lack an AssetSource to reload after a device swap.
    #[cfg(not(target_arch = "wasm32"))]
    manual_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CachedEmitterKey {
    clip: AssetId,
    clip_load_count: u64,
    position: Option<Vec3>,
    range: f32,
    volume: f32,
    playing: bool,
    looping: bool,
}

#[derive(Clone, Copy, Debug)]
struct TrackedEmitterEntry {
    key: CachedEmitterKey,
    seen_mark: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct AudioCompIds {
    emitter: Option<ComponentId>,
    settings: Option<ComponentId>,
    camera: Option<ComponentId>,
    transform: Option<ComponentId>,
}

/// Bridges ECS `Camera3d`, `AudioEmitter3d`, and `PlaySoundEvent` cues into `sgl_audio::AudioEngine`
/// with lazy clip loading / hot-reload from [`AssetSource`], chunk-relative coordinates, `wasm32`
/// Web Audio unlock, and zero steady-state heap allocations (`CAP-4`, `ARCH-4`).
pub struct AudioBridge {
    engine: AudioEngine,
    #[cfg(not(target_arch = "wasm32"))]
    output: Option<output::WindowOutput>,
    clips: FxHashMap<AssetId, LoadedClipEntry>,
    missing_clips: FxHashMap<AssetId, AssetRevision>,
    tracked_emitters: FxHashMap<u64, TrackedEmitterEntry>,
    last_listener: Option<Listener3d>,
    comp_ids: AudioCompIds,
    seen_mark: u64,
    last_sound_seq: u64,
    sound_drain_scratch: Vec<PlaySoundEvent>,
    user_gesture_unlocked: bool,
    oneshots_played: u64,
    muted: bool,
}

impl AudioBridge {
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn for_window() -> Self {
        Self::new_live().unwrap_or_else(|_| Self::new_headless())
    }

    /// Open a live spatial audio engine (`rodio` on native, Web Audio on `wasm32`).
    pub fn new_live() -> Result<Self, AudioError> {
        Ok(Self::from_engine(AudioEngine::open()?))
    }

    /// Create a deterministic headless audio engine that computes spatial mixes without hardware.
    #[must_use]
    pub fn new_headless() -> Self {
        Self::from_engine(AudioEngine::headless())
    }

    #[must_use]
    pub fn from_engine(engine: AudioEngine) -> Self {
        Self {
            engine,
            #[cfg(not(target_arch = "wasm32"))]
            output: None,
            clips: FxHashMap::default(),
            missing_clips: FxHashMap::default(),
            tracked_emitters: FxHashMap::default(),
            last_listener: None,
            comp_ids: AudioCompIds::default(),
            seen_mark: 0,
            last_sound_seq: 0,
            sound_drain_scratch: Vec::with_capacity(64),
            user_gesture_unlocked: false,
            oneshots_played: 0,
            muted: false,
        }
    }

    #[must_use]
    pub fn engine(&self) -> &AudioEngine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut AudioEngine {
        &mut self.engine
    }

    /// Number of one-shot cues successfully submitted to [`AudioEngine::play_oneshot`].
    #[must_use]
    pub fn oneshots_played(&self) -> u64 {
        self.oneshots_played
    }

    /// Number of times `asset` has been loaded/reloaded into [`AudioEngine`] (`0` if not loaded).
    #[must_use]
    pub fn clip_load_count(&self, asset: AssetId) -> u64 {
        self.clips.get(&asset).map_or(0, |e| e.load_count)
    }

    /// Whether [`Self::unlock_web_audio`] has already fired on a browser user gesture.
    #[must_use]
    pub fn is_web_audio_unlocked(&self) -> bool {
        self.user_gesture_unlocked
    }

    /// Attempt to unlock and resume the browser Web Audio `AudioContext` on qualifying user
    /// gestures (`CAP-4`, `ARCH-10`). Forwards `AudioEngine::resume()` on every qualifying gesture
    /// (a fast no-op once running) so rejected first attempts or background suspensions recover.
    pub fn unlock_web_audio(&mut self) {
        self.user_gesture_unlocked = true;
        self.engine.resume();
    }

    /// Eagerly read and decode `asset` into the audio engine so first playback never stalls (`ARCH-4`).
    /// Returns `true` when the clip is loaded and ready.
    pub fn preload_clip(&mut self, asset: AssetId, assets: &mut AssetSource) -> bool {
        ensure_clip_inner(
            &mut self.engine,
            &mut self.clips,
            &mut self.missing_clips,
            asset,
            Some(assets),
        )
        .is_some()
    }

    /// Register and decode an audio clip manually under both `asset` and `clip_name`.
    /// Manually registered clips are pinned (`revision = u64::MAX`) so `AssetSource` does not
    /// clobber explicit programmatic or test clips.
    pub fn load_clip(
        &mut self,
        asset: AssetId,
        clip_name: impl AsRef<str>,
        bytes: Vec<u8>,
    ) -> ClipId {
        let name = clip_name.as_ref().to_owned();
        #[cfg(not(target_arch = "wasm32"))]
        let manual_bytes = self.output.as_ref().map(|_| bytes.clone());
        let clip_id = self.engine.load_clip(&name, bytes);
        let load_count = self
            .clips
            .get(&asset)
            .map_or(1, |e| e.load_count.saturating_add(1));
        self.clips.insert(
            asset,
            LoadedClipEntry {
                name,
                clip_id,
                revision: MANUAL_CLIP_REVISION,
                #[cfg(not(target_arch = "wasm32"))]
                manual_bytes,
                load_count,
                dirty: false,
            },
        );
        self.missing_clips.remove(&asset);
        clip_id
    }

    /// Mark any cached clips matching `dirty` for hot-reload on the next sync pass.
    pub fn invalidate_dirty(&mut self, dirty: &[AssetId]) {
        for &asset in dirty {
            self.invalidate_single_dirty(asset);
        }
    }

    fn invalidate_single_dirty(&mut self, asset: AssetId) {
        self.missing_clips.remove(&asset);
        if let Some(entry) = self.clips.get_mut(&asset)
            && entry.revision != MANUAL_CLIP_REVISION
        {
            entry.dirty = true;
        }
    }

    /// Update the 3D listener directly from a render-origin-relative camera pose.
    pub fn set_listener_pose(&mut self, position: Vec3, rotation: Quat) {
        let rot = normalize_quat_or_identity(rotation);
        let listener = Listener3d {
            position,
            forward: rot * Vec3::NEG_Z,
            up: rot * Vec3::Y,
        };
        if self.last_listener != Some(listener) {
            self.last_listener = Some(listener);
            self.engine.set_listener(listener);
        }
    }

    /// Play a one-shot spatialized or 2D sound cue relative to `origin.render_origin_chunk`.
    pub fn play_oneshot(
        &mut self,
        clip: AssetId,
        volume: f32,
        spatial: Option<(WorldPos3d, f32)>,
        origin: &FloatingOriginTracker,
    ) -> bool {
        let Some(entry) = self.clips.get(&clip) else {
            return false;
        };
        let rel = spatial.map(|(pos, range)| (origin.relative_pos(pos), range));
        let played = self.engine.play_oneshot(entry.clip_id, volume, rel);
        if played {
            self.oneshots_played = self.oneshots_played.saturating_add(1);
        }
        played
    }

    /// Return the latest spatial mix for emitter `entity`, if tracked.
    #[must_use]
    pub fn emitter_mix(&self, entity: EntityId) -> Option<SpatialMix> {
        self.engine.emitter_mix(entity.raw())
    }

    /// Sync listener, `AudioEmitter3d` entities, and `PlaySoundEvent` cues from `world` relative
    /// to `origin` without lazy asset loading.
    /// Warmed steady-state ticks allocate zero heap bytes (`ARCH-4`).
    pub fn sync_from_world(&mut self, world: &World, origin: &FloatingOriginTracker) {
        self.sync_from_world_with_assets(world, origin, None);
    }

    /// Sync listener, `AudioEmitter3d` entities, and `PlaySoundEvent` cues from `world` relative
    /// to `origin`, lazily loading and hot-reloading audio clips via `assets` when provided.
    /// Warmed steady-state frames allocate zero heap bytes (`CAP-4`, `ARCH-4`).
    pub fn sync_from_world_with_assets(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        mut assets: Option<&mut AssetSource>,
    ) {
        if let Some(src) = assets.as_deref_mut() {
            src.sync_arena_symbols(world.arena());
        }

        self.resolve_component_ids(world);
        let mut settings = None;
        if let Some(cid) = self.comp_ids.settings {
            world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
                let size = AudioSettings::SCHEMA.size;
                for (row, &eid) in entities.iter().enumerate() {
                    if settings.is_none_or(|(previous, _)| eid < previous) {
                        let value = AudioSettings::read_component_bytes(
                            &cols[0][row * size..(row + 1) * size],
                        );
                        settings = Some((eid, value.muted));
                    }
                }
            });
        }
        let muted = settings.is_some_and(|(_, muted)| muted);
        if muted != self.muted {
            self.engine.set_muted(muted);
            self.muted = muted;
        }
        self.seen_mark = self.seen_mark.wrapping_add(1).max(1);
        let mark = self.seen_mark;

        if let Some(transform_cid) = self.comp_ids.transform {
            // 1. Update Listener3d from the highest-priority active Camera3d.
            if let Some(camera_cid) = self.comp_ids.camera {
                let mut best_priority = i32::MIN;
                let mut best_entity: Option<EntityId> = None;
                let mut best_listener: Option<(Vec3, Quat)> = None;
                let required = [camera_cid, transform_cid];
                world.for_each_read_pages(&required, &[], &mut |entities, cols| {
                    let cam_sz = Camera3d::SCHEMA.size;
                    let wt_sz = WorldTransform3d::SCHEMA.size;
                    for (row, &entity) in entities.iter().enumerate() {
                        let cam = Camera3d::read_component_bytes(
                            &cols[0][row * cam_sz..(row + 1) * cam_sz],
                        );
                        if !cam.active {
                            continue;
                        }
                        let better = match best_entity {
                            None => true,
                            Some(prev) => {
                                cam.priority > best_priority
                                    || (cam.priority == best_priority && entity < prev)
                            }
                        };
                        if better {
                            let wt = WorldTransform3d::read_component_bytes(
                                &cols[1][row * wt_sz..(row + 1) * wt_sz],
                            );
                            best_priority = cam.priority;
                            best_entity = Some(entity);
                            best_listener = Some((origin.relative_transform(&wt), wt.rotation));
                        }
                    }
                });
                if let Some((pos, rot)) = best_listener {
                    self.set_listener_pose(pos, rot);
                }
            }

            // 2. Sync AudioEmitter3d entities using chunk-relative positions and lazy clip loading.
            if let Some(emitter_cid) = self.comp_ids.emitter {
                let required = [emitter_cid, transform_cid];
                let clips = &mut self.clips;
                let missing_clips = &mut self.missing_clips;
                let tracked_emitters = &mut self.tracked_emitters;
                let engine = &mut self.engine;

                world.for_each_read_pages(&required, &[], &mut |entities, cols| {
                    let em_sz = AudioEmitter3d::SCHEMA.size;
                    let wt_sz = WorldTransform3d::SCHEMA.size;
                    for (row, &entity) in entities.iter().enumerate() {
                        let em = AudioEmitter3d::read_component_bytes(
                            &cols[0][row * em_sz..(row + 1) * em_sz],
                        );
                        let wt = WorldTransform3d::read_component_bytes(
                            &cols[1][row * wt_sz..(row + 1) * wt_sz],
                        );
                        let Some((clip_id, clip_load_count)) = ensure_clip_inner(
                            engine,
                            clips,
                            missing_clips,
                            em.clip,
                            assets.as_deref_mut(),
                        ) else {
                            continue;
                        };
                        let id = entity.raw();
                        let position = if em.range <= 0.0 || !em.range.is_finite() {
                            None
                        } else {
                            Some(origin.relative_transform(&wt))
                        };
                        let key = CachedEmitterKey {
                            clip: em.clip,
                            clip_load_count,
                            position,
                            range: em.range,
                            volume: em.volume,
                            playing: em.playing,
                            looping: em.looping,
                        };
                        if let Some(existing) = tracked_emitters.get_mut(&id) {
                            existing.seen_mark = mark;
                            if existing.key == key {
                                continue;
                            }
                            existing.key = key;
                        } else {
                            tracked_emitters.insert(
                                id,
                                TrackedEmitterEntry {
                                    key,
                                    seen_mark: mark,
                                },
                            );
                        }
                        engine.sync_emitter(
                            id,
                            EmitterState {
                                clip: clip_id,
                                position,
                                range: em.range,
                                volume: em.volume,
                                playing: em.playing,
                                looping: em.looping,
                                ..EmitterState::default()
                            },
                        );
                    }
                });
            }
        }

        // 3. Prune despawned or component-removed emitters only if any disappeared.
        let mut any_stale = false;
        for entry in self.tracked_emitters.values() {
            if entry.seen_mark != mark {
                any_stale = true;
                break;
            }
        }
        if any_stale {
            self.tracked_emitters
                .retain(|_, entry| entry.seen_mark == mark);
            let tracked = &self.tracked_emitters;
            self.engine
                .retain_emitters_by(|id| tracked.contains_key(&id));
        }

        // 4. Drain built-in `PlaySoundEvent` cues from `world`'s non-destructive ring buffer.
        self.sound_drain_scratch.clear();
        self.last_sound_seq = world.read_sounds_since(self.last_sound_seq, |ev| {
            self.sound_drain_scratch.push(ev);
        });
        for idx in 0..self.sound_drain_scratch.len() {
            let ev = self.sound_drain_scratch[idx];
            if ev.spatial && ev.range.is_nan() {
                continue;
            }
            if ensure_clip_inner(
                &mut self.engine,
                &mut self.clips,
                &mut self.missing_clips,
                ev.clip,
                assets.as_deref_mut(),
            )
            .is_some()
            {
                let spatial = ev.world_pos().map(|p| (p, ev.range));
                self.play_oneshot(ev.clip, ev.volume, spatial, origin);
            }
        }

        self.engine.update();
    }

    fn resolve_component_ids(&mut self, world: &World) {
        if self.comp_ids.emitter.is_none() {
            self.comp_ids.emitter = world.component_id_by_slug(AudioEmitter3d::SCHEMA.slug);
        }
        if self.comp_ids.settings.is_none() {
            self.comp_ids.settings = world.component_id_by_slug(AudioSettings::SCHEMA.slug);
        }
        if self.comp_ids.camera.is_none() {
            self.comp_ids.camera = world.component_id_by_slug(Camera3d::SCHEMA.slug);
        }
        if self.comp_ids.transform.is_none() {
            self.comp_ids.transform = world.component_id_by_slug(WorldTransform3d::SCHEMA.slug);
        }
    }
}

fn ensure_clip_inner(
    engine: &mut AudioEngine,
    clips: &mut FxHashMap<AssetId, LoadedClipEntry>,
    missing_clips: &mut FxHashMap<AssetId, AssetRevision>,
    asset: AssetId,
    assets: Option<&mut AssetSource>,
) -> Option<(ClipId, u64)> {
    if asset.is_none() {
        return None;
    }
    let Some(src) = assets else {
        return clips.get(&asset).map(|e| (e.clip_id, e.load_count));
    };

    let current_rev = src.revision(asset);
    if let Some(existing) = clips.get(&asset)
        && !existing.dirty
        && (existing.revision == MANUAL_CLIP_REVISION || existing.revision == current_rev.0)
    {
        return Some((existing.clip_id, existing.load_count));
    }

    if src.resolve_path(asset).is_none() {
        return clips.get(&asset).map(|e| (e.clip_id, e.load_count));
    }
    if missing_clips.get(&asset).copied() == Some(current_rev) {
        return clips.get(&asset).map(|e| (e.clip_id, e.load_count));
    }

    // Cold load or hot-reload path (executes once per asset revision).
    let clip_name = if let Some(existing) = clips.get(&asset) {
        existing.name.clone()
    } else {
        src.resolve_path(asset)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("asset:{}", asset.0))
    };

    match src.load_bytes(asset) {
        Ok(bytes) => {
            let owned = bytes.into_owned();
            let loaded_rev = src.revision(asset).0;
            let clip_id = engine.load_clip(&clip_name, owned);
            let load_count = clips
                .get(&asset)
                .map_or(1, |e| e.load_count.saturating_add(1));
            missing_clips.remove(&asset);
            clips.insert(
                asset,
                LoadedClipEntry {
                    name: clip_name,
                    clip_id,
                    revision: loaded_rev,
                    #[cfg(not(target_arch = "wasm32"))]
                    manual_bytes: None,
                    load_count,
                    dirty: false,
                },
            );
            Some((clip_id, load_count))
        }
        Err(err) => {
            log::warn!("AudioBridge: failed loading audio clip {asset:?} ({clip_name}): {err}");
            missing_clips.insert(asset, current_rev);
            if let Some(existing) = clips.get_mut(&asset) {
                existing.dirty = false;
                Some((existing.clip_id, existing.load_count))
            } else {
                None
            }
        }
    }
}
