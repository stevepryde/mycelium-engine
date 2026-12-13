//! `<100 µs` CoW [`WorldSnapshot`] and 60-second continuous [`RewindRing`] (`ECS-8`).

use std::collections::VecDeque;
use std::fmt;

use sgl_core::SplitMix64;

use crate::arena::Arena;
use crate::entity::EntityDirectory;
use crate::events::{
    EventRegistry, PlayerActionFrame, PlayerInputState, SoundEventRing, TunerRegistry,
};
use crate::net_support::IntentRegistry;
use crate::query::{ArchetypeStorage, AuthoredBaselineStore};
use crate::schedule::ComponentRegistry;
use crate::world::World;

/// Default tick interval between automatic [`RewindRing`] keyframes (`1 s` at `60 Hz`).
pub const DEFAULT_KEYFRAME_INTERVAL: u64 = 60;

/// Default maximum retained keyframes (`60` keyframes = `60 s` at `60 Hz`).
pub const DEFAULT_MAX_KEYFRAMES: usize = 60;

/// Lightweight `<100 µs` Copy-on-Write world state snapshot (`ECS-8`).
#[derive(Clone, Debug)]
pub struct WorldSnapshot {
    pub tick: u64,
    pub rng: SplitMix64,
    pub entities: EntityDirectory,
    pub archetypes: ArchetypeStorage,
    pub authored_baselines: AuthoredBaselineStore,
    pub arena: Arena,
    pub components: ComponentRegistry,
    pub events: EventRegistry,
    pub sound_ring: SoundEventRing,
    pub tuners: TunerRegistry,
    pub intents: IntentRegistry,
    pub inputs: PlayerInputState,
}

/// Error returned when [`RewindRing::reconstruct_tick`] cannot reach `target_tick`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RewindError {
    Empty,
    TickOutOfRange {
        target_tick: u64,
        earliest_tick: u64,
        latest_tick: u64,
    },
    MissingInputFrame {
        tick: u64,
    },
}

impl fmt::Display for RewindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "rewind ring contains no keyframes"),
            Self::TickOutOfRange {
                target_tick,
                earliest_tick,
                latest_tick,
            } => write!(
                f,
                "target tick {target_tick} outside rewind window [{earliest_tick}, {latest_tick}]"
            ),
            Self::MissingInputFrame { tick } => {
                write!(f, "missing recorded player input frame for tick {tick}")
            }
        }
    }
}

impl std::error::Error for RewindError {}

/// Continuous 60-second CoW keyframe + per-tick input log for deterministic tick reconstruction (`ECS-8`, `DIR-5`).
#[derive(Clone, Debug)]
pub struct RewindRing {
    keyframes: VecDeque<WorldSnapshot>,
    inputs: VecDeque<PlayerActionFrame>,
    keyframe_interval: u64,
    max_keyframes: usize,
}

impl Default for RewindRing {
    fn default() -> Self {
        Self::new()
    }
}

impl RewindRing {
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(DEFAULT_KEYFRAME_INTERVAL, DEFAULT_MAX_KEYFRAMES)
    }

    #[must_use]
    pub fn with_config(keyframe_interval: u64, max_keyframes: usize) -> Self {
        Self {
            keyframes: VecDeque::new(),
            inputs: VecDeque::new(),
            keyframe_interval: keyframe_interval.max(1),
            max_keyframes: max_keyframes.max(1),
        }
    }

    #[must_use]
    pub fn keyframe_interval(&self) -> u64 {
        self.keyframe_interval
    }

    #[must_use]
    pub fn max_keyframes(&self) -> usize {
        self.max_keyframes
    }

    #[must_use]
    pub fn keyframe_count(&self) -> usize {
        self.keyframes.len()
    }

    #[must_use]
    pub fn input_count(&self) -> usize {
        self.inputs.len()
    }

    #[must_use]
    pub fn earliest_tick(&self) -> Option<u64> {
        self.keyframes.front().map(|k| k.tick)
    }

    #[must_use]
    pub fn latest_tick(&self) -> Option<u64> {
        self.inputs
            .back()
            .map(|f| f.tick)
            .into_iter()
            .chain(self.keyframes.back().map(|k| k.tick))
            .max()
    }

    pub fn clear(&mut self) {
        self.keyframes.clear();
        self.inputs.clear();
    }

    /// Record a [`WorldSnapshot`] keyframe, evicting oldest keyframes beyond `max_keyframes`.
    pub fn record_keyframe(&mut self, snapshot: WorldSnapshot) {
        if let Some(last) = self.keyframes.back() {
            if last.tick == snapshot.tick {
                *self.keyframes.back_mut().expect("checked non-empty") = snapshot;
                return;
            }
            if snapshot.tick < last.tick {
                // Truncate future branch when branching from an earlier reconstructed tick.
                while self
                    .keyframes
                    .back()
                    .is_some_and(|k| k.tick >= snapshot.tick)
                {
                    self.keyframes.pop_back();
                }
                while self.inputs.back().is_some_and(|f| f.tick > snapshot.tick) {
                    self.inputs.pop_back();
                }
            }
        }
        self.keyframes.push_back(snapshot);
        while self.keyframes.len() > self.max_keyframes {
            self.keyframes.pop_front();
        }
        self.trim_before(0);
    }

    /// Keep the last keyframe at or before the cutoff, and all inputs after it.
    /// This lets a time-limited recording also capture out-of-band streaming changes.
    pub fn trim_before(&mut self, cutoff: u64) {
        while self.keyframes.get(1).is_some_and(|k| k.tick <= cutoff) {
            self.keyframes.pop_front();
        }
        if let Some(oldest) = self.keyframes.front() {
            let cutoff = oldest.tick;
            while self.inputs.front().is_some_and(|f| f.tick <= cutoff) {
                self.inputs.pop_front();
            }
        }
    }

    /// Record one tick's [`PlayerActionFrame`] (for transition `frame.tick - 1 -> frame.tick`).
    pub fn record_input(&mut self, frame: PlayerActionFrame) {
        while self.inputs.back().is_some_and(|f| f.tick >= frame.tick) {
            self.inputs.pop_back();
        }
        self.inputs.push_back(frame);
    }

    /// Snapshot `world` if at a keyframe boundary, record current inputs, and step `world` by 1 tick.
    pub fn step_and_record(&mut self, world: &mut World) {
        let cur_tick = world.tick();
        let need_kf = self.keyframes.back().is_none_or(|k| {
            cur_tick < k.tick || cur_tick.saturating_sub(k.tick) >= self.keyframe_interval
        });
        if need_kf || cur_tick.is_multiple_of(self.keyframe_interval) {
            self.record_keyframe(world.snapshot());
        }
        let next_tick = cur_tick + 1;
        let frame = world.capture_action_frame(next_tick);
        self.record_input(frame);
        world.step();
    }

    /// Copy only the checkpoint and input interval needed to reconstruct
    /// one tick after the source ring has moved on.
    pub fn replay_window(&self, target_tick: u64) -> Result<Self, RewindError> {
        let frame = self.keyframe_for(target_tick)?;
        let start = self.inputs.partition_point(|f| f.tick <= frame.tick);
        let end = self.inputs.partition_point(|f| f.tick <= target_tick);
        Ok(Self {
            keyframes: VecDeque::from([frame.clone()]),
            inputs: self.inputs.range(start..end).cloned().collect(),
            keyframe_interval: self.keyframe_interval,
            max_keyframes: 1,
        })
    }

    fn keyframe_for(&self, target_tick: u64) -> Result<&WorldSnapshot, RewindError> {
        let earliest = self.earliest_tick().ok_or(RewindError::Empty)?;
        let latest = self.latest_tick().unwrap_or(earliest);
        if target_tick < earliest || target_tick > latest {
            return Err(RewindError::TickOutOfRange {
                target_tick,
                earliest_tick: earliest,
                latest_tick: latest,
            });
        }

        let kf_pos = self.keyframes.partition_point(|k| k.tick <= target_tick);
        if kf_pos == 0 {
            return Err(RewindError::TickOutOfRange {
                target_tick,
                earliest_tick: earliest,
                latest_tick: latest,
            });
        }
        Ok(&self.keyframes[kf_pos - 1])
    }

    /// Reconstruct `world` at exact `target_tick` by restoring the nearest keyframe `<= target_tick`
    /// and replaying recorded [`PlayerActionFrame`]s up to `target_tick` (`ECS-8`).
    ///
    /// Uses `World::step` (empty spatial/nav backends). When physics or navmesh queries participate
    /// in simulation, prefer [`Self::reconstruct_tick_with`] so each replayed tick runs against the
    /// live spatial/nav backends.
    pub fn reconstruct_tick(&self, world: &mut World, target_tick: u64) -> Result<(), RewindError> {
        self.reconstruct_tick_with(world, target_tick, World::step)
    }

    /// Reconstruct `world` at exact `target_tick` using `step_world` for each replayed tick after
    /// restoring the nearest keyframe `<= target_tick` (`ECS-8`).
    pub fn reconstruct_tick_with<F>(
        &self,
        world: &mut World,
        target_tick: u64,
        step_world: F,
    ) -> Result<(), RewindError>
    where
        F: FnMut(&mut World),
    {
        let keyframe = self.keyframe_for(target_tick)?;
        world.restore_snapshot(keyframe);

        self.replay_inputs_with(world, target_tick, step_world)
    }

    /// Continue playback on an already reconstructed world within the same keyframe interval.
    /// The caller must start at a matching recorded state.
    pub fn replay_inputs_with<F>(
        &self,
        world: &mut World,
        target_tick: u64,
        mut step_world: F,
    ) -> Result<(), RewindError>
    where
        F: FnMut(&mut World),
    {
        if target_tick == world.tick() {
            return Ok(());
        }
        let start_tick = world.tick() + 1;
        let base_idx = self.inputs.partition_point(|f| f.tick < start_tick);
        for (offset, t) in (start_tick..=target_tick).enumerate() {
            let Some(frame) = self.inputs.get(base_idx + offset) else {
                return Err(RewindError::MissingInputFrame { tick: t });
            };
            if frame.tick != t {
                return Err(RewindError::MissingInputFrame { tick: t });
            }
            world.apply_action_frame(frame);
            step_world(world);
        }
        Ok(())
    }
}
