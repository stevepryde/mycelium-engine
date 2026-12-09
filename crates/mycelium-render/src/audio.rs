//! Live/headless spatial audio bridge wrapping `sgl_audio::AudioEngine` (`CAP-4`, `ARCH-4`).

use std::collections::HashSet;

use glam::{Quat, Vec3};
use mycelium_api::{AudioEmitter3d, Camera3d, Component, WorldHost, WorldPos3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ComponentId, EntityId};
use rustc_hash::FxHashMap;
use sgl_audio::{AudioEngine, AudioError, EmitterState, Listener3d, SpatialMix};

use crate::origin::{FloatingOriginTracker, normalize_quat_or_identity};

#[derive(Clone, Copy, Debug, PartialEq)]
struct CachedEmitterKey {
    clip: AssetId,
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
    camera: Option<ComponentId>,
    transform: Option<ComponentId>,
}

/// Bridges ECS `Camera3d` + `AudioEmitter3d` entities into `sgl_audio::AudioEngine` using
/// chunk-relative coordinates and zero steady-state heap allocations (`CAP-4`, `ARCH-4`).
pub struct AudioBridge {
    engine: AudioEngine,
    clip_names: FxHashMap<AssetId, String>,
    tracked_emitters: FxHashMap<u64, TrackedEmitterEntry>,
    keep_scratch: HashSet<u64>,
    stale_scratch: Vec<u64>,
    last_listener: Option<Listener3d>,
    comp_ids: AudioCompIds,
    seen_mark: u64,
}

impl AudioBridge {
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
            clip_names: FxHashMap::default(),
            tracked_emitters: FxHashMap::default(),
            keep_scratch: HashSet::new(),
            stale_scratch: Vec::new(),
            last_listener: None,
            comp_ids: AudioCompIds::default(),
            seen_mark: 0,
        }
    }

    #[must_use]
    pub fn engine(&self) -> &AudioEngine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut AudioEngine {
        &mut self.engine
    }

    /// Register and decode an audio clip once under both `asset` and `clip_name`.
    pub fn load_clip(&mut self, asset: AssetId, clip_name: impl Into<String>, bytes: Vec<u8>) {
        let name = clip_name.into();
        self.engine.load_clip(name.clone(), bytes);
        self.clip_names.insert(asset, name);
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
        let Some(name) = self.clip_names.get(&clip) else {
            return false;
        };
        let rel = spatial.map(|(pos, range)| (origin.relative_pos(pos), range));
        self.engine.play_oneshot(name, volume, rel)
    }

    /// Return the latest spatial mix for emitter `entity`, if tracked.
    #[must_use]
    pub fn emitter_mix(&self, entity: EntityId) -> Option<SpatialMix> {
        self.engine.emitter_mix(entity.raw())
    }

    /// Sync listener and all `AudioEmitter3d` entities from `world` relative to `origin`.
    /// Warmed steady-state ticks with unchanged emitter descriptors allocate zero heap bytes.
    pub fn sync_from_world(&mut self, world: &World, origin: &FloatingOriginTracker) {
        self.resolve_component_ids(world);
        self.seen_mark = self.seen_mark.wrapping_add(1).max(1);
        let mark = self.seen_mark;

        let Some(transform_cid) = self.comp_ids.transform else {
            return;
        };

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
                    let cam =
                        Camera3d::read_component_bytes(&cols[0][row * cam_sz..(row + 1) * cam_sz]);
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

        // 2. Sync AudioEmitter3d entities using chunk-relative positions.
        if let Some(emitter_cid) = self.comp_ids.emitter {
            let required = [emitter_cid, transform_cid];
            let clip_names = &self.clip_names;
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
                    let id = entity.raw();
                    let position = if em.range <= 0.0 || !em.range.is_finite() {
                        None
                    } else {
                        Some(origin.relative_transform(&wt))
                    };
                    let key = CachedEmitterKey {
                        clip: em.clip,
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
                    let Some(clip_name) = clip_names.get(&em.clip) else {
                        continue;
                    };
                    engine.sync_emitter(
                        id,
                        EmitterState {
                            clip: clip_name.clone(),
                            position,
                            range: em.range,
                            volume: em.volume,
                            playing: em.playing,
                            looping: em.looping,
                        },
                    );
                }
            });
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
            self.keep_scratch.clear();
            self.stale_scratch.clear();
            for (&id, entry) in &self.tracked_emitters {
                if entry.seen_mark == mark {
                    self.keep_scratch.insert(id);
                } else {
                    self.stale_scratch.push(id);
                }
            }
            for &id in &self.stale_scratch {
                self.tracked_emitters.remove(&id);
            }
            self.engine.retain_emitters(&self.keep_scratch);
        }

        self.engine.update();
    }

    fn resolve_component_ids(&mut self, world: &World) {
        if self.comp_ids.emitter.is_none() {
            self.comp_ids.emitter = world.component_id_by_slug(AudioEmitter3d::SCHEMA.slug);
        }
        if self.comp_ids.camera.is_none() {
            self.comp_ids.camera = world.component_id_by_slug(Camera3d::SCHEMA.slug);
        }
        if self.comp_ids.transform.is_none() {
            self.comp_ids.transform = world.component_id_by_slug(WorldTransform3d::SCHEMA.slug);
        }
    }
}
