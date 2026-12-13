//! Double-buffered typed event ring, tuneable singletons, player input state, and deferred command buffer (`ECS-10`, `ECS-11`, `ARCH-4`).

use std::sync::Arc;

use mycelium_api::{PlayerAim, SystemPhase};
use mycelium_schema::input::PresentationInput;
use mycelium_schema::{
    ComponentId, EntityFlags, EntityId, MigrationPlan, SchemaDescriptor, SchemaInfo, SymbolId,
    fnv1a_64,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sgl_core::StateHasher;

use crate::arena::Arena;

/// Default cap on events emitted in a single fixed simulation step (`ECS-11`).
pub const DEFAULT_MAX_EVENTS_PER_STEP: usize = 65_536;

/// Fixed capacity of the non-destructive [`SoundEventRing`] (`CAP-4`, `CAP-5`, `ARCH-4`).
pub const SOUND_EVENT_RING_CAP: usize = 256;

/// Bounded, non-destructive, zero-allocation ring buffer of [`mycelium_api::PlaySoundEvent`] cues.
///
/// Multiple read-only consumers (`AudioBridge`, `NetServer`, `OfflineAudioBouncer`) track their
/// own sequence cursor via [`Self::read_since`] without stealing events from one another or
/// allocating heap memory in steady state.
#[derive(Clone, Debug)]
pub struct SoundEventRing {
    slots: Arc<[(u64, mycelium_api::PlaySoundEvent); SOUND_EVENT_RING_CAP]>,
    next_seq: u64,
}

impl Default for SoundEventRing {
    fn default() -> Self {
        Self::new()
    }
}

impl SoundEventRing {
    #[must_use]
    pub fn new() -> Self {
        let boxed: Box<[(u64, mycelium_api::PlaySoundEvent); SOUND_EVENT_RING_CAP]> =
            vec![(0_u64, mycelium_api::PlaySoundEvent::default()); SOUND_EVENT_RING_CAP]
                .into_boxed_slice()
                .try_into()
                .expect("exact ring capacity");
        Self {
            slots: Arc::from(boxed),
            next_seq: 1,
        }
    }

    /// Push a sound event into the ring, overwriting the oldest slot when full with zero allocations
    /// when uniquely owned (CoW `Arc` makes silent-tick `World::snapshot()` O(1) and allocation-free).
    #[inline]
    pub fn push(&mut self, ev: mycelium_api::PlaySoundEvent) {
        let seq = self.next_seq;
        let slots = Arc::make_mut(&mut self.slots);
        slots[(seq as usize) % SOUND_EVENT_RING_CAP] = (seq, ev);
        self.next_seq = self.next_seq.saturating_add(1);
    }

    /// Sequence number of the latest pushed event (`0` if none pushed yet).
    #[inline]
    #[must_use]
    pub fn head_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Visit all sound events with sequence strictly greater than `after_seq` in FIFO order,
    /// returning the updated cursor (`head_seq`).
    ///
    /// If `after_seq >= head_seq` (caught up, or `World` rewound to an earlier snapshot), no
    /// events are visited and `head_seq` is returned so the caller's cursor stays synchronized.
    pub fn read_since(
        &self,
        after_seq: u64,
        mut visit: impl FnMut(mycelium_api::PlaySoundEvent),
    ) -> u64 {
        let head = self.head_seq();
        if head == 0 || after_seq >= head {
            return head;
        }
        let earliest = head.saturating_sub(SOUND_EVENT_RING_CAP as u64 - 1).max(1);
        let start = after_seq.saturating_add(1).max(earliest);
        for seq in start..=head {
            let (slot_seq, ev) = self.slots[(seq as usize) % SOUND_EVENT_RING_CAP];
            if slot_seq == seq {
                visit(ev);
            }
        }
        head
    }
}

#[derive(Clone, Debug)]
struct EventQueue {
    schema: SchemaDescriptor,
    symbol: SymbolId,
    prev: Vec<u8>,
    curr: Vec<u8>,
}

/// Double-buffered typed event storage (`ECS-11`).
#[derive(Clone, Debug)]
pub struct EventRegistry {
    queues: Vec<EventQueue>,
    by_hash: Arc<FxHashMap<u64, usize>>,
    pub max_events_per_step: usize,
    pub events_this_step: usize,
    pub dropped_events_this_step: usize,
}

impl Default for EventRegistry {
    fn default() -> Self {
        Self {
            queues: Vec::new(),
            by_hash: Arc::new(FxHashMap::default()),
            max_events_per_step: DEFAULT_MAX_EVENTS_PER_STEP,
            events_this_step: 0,
            dropped_events_this_step: 0,
        }
    }
}

impl EventRegistry {
    pub fn register(&mut self, schema: SchemaDescriptor, arena: &mut Arena) {
        let sym = arena.intern_symbol(schema.slug);
        if let Some(&idx) = self.by_hash.get(&schema.slug_hash) {
            let q = &mut self.queues[idx];
            if q.schema.size != schema.size {
                q.prev.clear();
                q.curr.clear();
            }
            q.schema = schema;
            q.symbol = sym;
            return;
        }
        let idx = self.queues.len();
        self.queues.push(EventQueue {
            schema,
            symbol: sym,
            prev: Vec::new(),
            curr: Vec::new(),
        });
        Arc::make_mut(&mut self.by_hash).insert(schema.slug_hash, idx);
    }

    pub fn begin_step(&mut self) {
        self.events_this_step = 0;
        self.dropped_events_this_step = 0;
    }

    /// Emit raw event bytes. Returns `Some(symbol)` if accepted, `None` if dropped or unknown.
    pub fn emit_raw(&mut self, slug_hash: u64, bytes: &[u8]) -> Option<SymbolId> {
        if self.events_this_step >= self.max_events_per_step {
            self.dropped_events_this_step += 1;
            return None;
        }
        let &idx = self.by_hash.get(&slug_hash)?;
        let q = &mut self.queues[idx];
        if bytes.len() != q.schema.size {
            return None;
        }
        q.curr.extend_from_slice(bytes);
        self.events_this_step += 1;
        Some(q.symbol)
    }

    /// Iterate all readable events matching `slug_hash` with zero allocations.
    pub fn read_raw(&self, slug_hash: u64, visit: &mut dyn FnMut(&[u8])) {
        let Some(&idx) = self.by_hash.get(&slug_hash) else {
            return;
        };
        let q = &self.queues[idx];
        let sz = q.schema.size;
        if sz == 0 {
            return;
        }
        for chunk in q.prev.chunks_exact(sz) {
            visit(chunk);
        }
        for chunk in q.curr.chunks_exact(sz) {
            visit(chunk);
        }
    }

    /// Advance phase buffer:
    /// - `PreSim` / `PostSim` swap `curr` into `prev` (clearing prior `prev` so tick events expire after `PostSim`).
    /// - `Gameplay` / `Physics` carry earlier phases through to `PostSim` without dropping intra-tick reactions.
    pub fn advance_phase(&mut self, phase: SystemPhase) {
        for q in &mut self.queues {
            match phase {
                SystemPhase::PreSim | SystemPhase::PostSim => {
                    q.prev.clear();
                    std::mem::swap(&mut q.prev, &mut q.curr);
                }
                SystemPhase::Gameplay | SystemPhase::Physics => {
                    if !q.curr.is_empty() {
                        q.prev.extend_from_slice(&q.curr);
                        q.curr.clear();
                    }
                }
            }
        }
    }

    #[must_use]
    pub fn infos(&self) -> Vec<SchemaInfo> {
        self.queues.iter().map(|q| q.schema.to_info()).collect()
    }

    #[must_use]
    pub fn schema_by_hash(&self, slug_hash: u64) -> Option<&SchemaDescriptor> {
        let &idx = self.by_hash.get(&slug_hash)?;
        Some(&self.queues[idx].schema)
    }
}

#[derive(Clone, Debug)]
pub struct TunerEntry {
    pub schema: SchemaDescriptor,
    pub layout_hash: [u8; 32],
    pub bytes: Vec<u8>,
}

/// Registry of `#[derive(Tune)]` singleton structs with 3-way schema migration (`DIR-6`, `HOT-3`).
#[derive(Clone, Debug, Default)]
pub struct TunerRegistry {
    entries: Vec<TunerEntry>,
    by_hash: Arc<FxHashMap<u64, usize>>,
}

impl TunerRegistry {
    pub fn register_or_migrate(&mut self, schema: SchemaDescriptor) -> Vec<String> {
        let new_hash = schema.layout_hash();
        if let Some(&idx) = self.by_hash.get(&schema.slug_hash) {
            let entry = &mut self.entries[idx];
            if entry.layout_hash == new_hash {
                entry.schema = schema;
                return Vec::new();
            }
            let plan = MigrationPlan::compute(&entry.schema, &schema);
            let mut migrated = vec![0u8; schema.size];
            plan.migrate_row(&entry.bytes, None, None, &mut migrated);
            entry.schema = schema;
            entry.layout_hash = new_hash;
            entry.bytes = migrated;
            return plan.notices;
        }
        let idx = self.entries.len();
        self.entries.push(TunerEntry {
            bytes: schema.default_bytes(),
            schema,
            layout_hash: new_hash,
        });
        Arc::make_mut(&mut self.by_hash).insert(schema.slug_hash, idx);
        Vec::new()
    }

    #[must_use]
    pub fn read_raw(&self, slug_hash: u64, out: &mut [u8]) -> bool {
        let Some(&idx) = self.by_hash.get(&slug_hash) else {
            return false;
        };
        let entry = &self.entries[idx];
        if out.len() != entry.bytes.len() {
            return false;
        }
        out.copy_from_slice(&entry.bytes);
        true
    }

    pub fn write_raw(&mut self, slug_hash: u64, bytes: &[u8]) -> bool {
        let Some(&idx) = self.by_hash.get(&slug_hash) else {
            return false;
        };
        let entry = &mut self.entries[idx];
        if bytes.len() != entry.bytes.len() {
            return false;
        }
        entry.bytes.copy_from_slice(bytes);
        true
    }

    #[must_use]
    pub fn get_by_slug(&self, slug: &str) -> Option<&TunerEntry> {
        let hash = fnv1a_64(slug.as_bytes());
        let &idx = self.by_hash.get(&hash)?;
        let entry = &self.entries[idx];
        (entry.schema.slug == slug).then_some(entry)
    }

    pub fn hash_canonical(&self, hasher: &mut StateHasher) {
        let mut order: Vec<(u64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.schema.slug_hash, i))
            .collect();
        order.sort_unstable();
        hasher.length(order.len());
        for (_, idx) in order {
            let e = &self.entries[idx];
            e.schema.hash_canonical_bytes(&e.bytes, hasher);
        }
    }

    #[must_use]
    pub fn infos(&self) -> Vec<SchemaInfo> {
        self.entries.iter().map(|e| e.schema.to_info()).collect()
    }
}

/// One player action state entry stored in [`PlayerActionFrame`] and [`PlayerInputState`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerActionEntry {
    pub player: u32,
    pub action_hash: u64,
    pub held: bool,
    pub value: f32,
}

/// One player aim orientation entry stored in [`PlayerActionFrame`] and [`PlayerInputState`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerAimEntry {
    pub player: u32,
    pub aim: PlayerAim,
    pub tick_start_yaw: f32,
    pub tick_start_pitch: f32,
}

/// Per-tick snapshot of player inputs recorded by `RewindRing` (`ECS-8`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerActionFrame {
    pub tick: u64,
    pub players: Vec<u32>,
    pub actions: Vec<PlayerActionEntry>,
    #[serde(default)]
    pub aims: Vec<PlayerAimEntry>,
    #[serde(default)]
    pub pointer_capture_requested: bool,
    #[serde(default)]
    pub presentation: PresentationInput,
}

/// Live player input state exposed via `WorldHost` (`NET-4`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerInputState {
    pub players: Vec<u32>,
    pub actions: Vec<PlayerActionEntry>,
    pub aims: Vec<PlayerAimEntry>,
    pub pointer_capture_requested: bool,
    pub presentation: PresentationInput,
}

impl PlayerInputState {
    pub fn set_players(&mut self, players: &[u32]) {
        self.players.clear();
        self.players.extend_from_slice(players);
        self.actions.retain(|a| players.contains(&a.player));
        self.aims.retain(|a| players.contains(&a.player));
    }

    pub fn set_action(&mut self, player: u32, action_hash: u64, held: bool, value: f32) {
        let clean_val = if !value.is_finite() || value == 0.0 {
            0.0
        } else {
            value
        };
        if let Some(existing) = self
            .actions
            .iter_mut()
            .find(|a| a.player == player && a.action_hash == action_hash)
        {
            existing.held = held;
            existing.value = clean_val;
        } else {
            self.actions.push(PlayerActionEntry {
                player,
                action_hash,
                held,
                value: clean_val,
            });
        }
    }

    #[must_use]
    pub fn action_held(&self, player: u32, action_hash: u64) -> bool {
        self.actions
            .iter()
            .find(|a| a.player == player && a.action_hash == action_hash)
            .is_some_and(|a| a.held)
    }

    #[must_use]
    pub fn action_value(&self, player: u32, action_hash: u64) -> f32 {
        self.actions
            .iter()
            .find(|a| a.player == player && a.action_hash == action_hash)
            .map_or(0.0, |a| a.value)
    }

    #[must_use]
    pub fn player_aim(&self, player: u32) -> PlayerAim {
        self.aims
            .iter()
            .find(|a| a.player == player)
            .map_or_else(PlayerAim::default, |a| a.aim)
    }

    /// Set absolute canonical aim for `player`; computes per-tick delta solely from
    /// `(canonical_yaw, tick_start_yaw)` and `(clamped_pitch, tick_start_pitch)`.
    pub fn set_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        let y = PlayerAim::canonical_yaw(yaw);
        let p = PlayerAim::clamp_pitch(pitch);
        if let Some(entry) = self.aims.iter_mut().find(|a| a.player == player) {
            entry.aim.yaw = y;
            entry.aim.pitch = p;
            entry.aim.delta_yaw = PlayerAim::wrap_angle_pi(y - entry.tick_start_yaw);
            let dp = p - entry.tick_start_pitch;
            entry.aim.delta_pitch = if dp == 0.0 { 0.0 } else { dp };
        } else {
            self.aims.push(PlayerAimEntry {
                player,
                aim: PlayerAim {
                    yaw: y,
                    pitch: p,
                    delta_yaw: y,
                    delta_pitch: p,
                },
                tick_start_yaw: 0.0,
                tick_start_pitch: 0.0,
            });
        }
    }

    /// Increment `player`'s aim by `(dyaw, dpitch)` radians and return the resulting [`PlayerAim`].
    pub fn add_aim_delta(&mut self, player: u32, dyaw: f32, dpitch: f32) -> PlayerAim {
        let dy = if dyaw.is_finite() { dyaw } else { 0.0 };
        let dp = if dpitch.is_finite() { dpitch } else { 0.0 };
        let cur = self.player_aim(player);
        self.set_aim(player, cur.yaw + dy, cur.pitch + dp);
        self.player_aim(player)
    }

    /// Seed both current orientation and tick-start baseline with zero deltas (used before reconciliation).
    pub fn seed_aim_baseline(&mut self, player: u32, yaw: f32, pitch: f32) {
        let y = PlayerAim::canonical_yaw(yaw);
        let p = PlayerAim::clamp_pitch(pitch);
        if let Some(entry) = self.aims.iter_mut().find(|a| a.player == player) {
            entry.aim = PlayerAim {
                yaw: y,
                pitch: p,
                delta_yaw: 0.0,
                delta_pitch: 0.0,
            };
            entry.tick_start_yaw = y;
            entry.tick_start_pitch = p;
        } else {
            self.aims.push(PlayerAimEntry {
                player,
                aim: PlayerAim {
                    yaw: y,
                    pitch: p,
                    delta_yaw: 0.0,
                    delta_pitch: 0.0,
                },
                tick_start_yaw: y,
                tick_start_pitch: p,
            });
        }
    }

    /// Advance per-tick aim baselines at the end of a simulation step with zero allocations.
    pub fn finish_step(&mut self) {
        for entry in &mut self.aims {
            entry.tick_start_yaw = entry.aim.yaw;
            entry.tick_start_pitch = entry.aim.pitch;
            entry.aim.delta_yaw = 0.0;
            entry.aim.delta_pitch = 0.0;
        }
    }

    /// Rewrite held actions and aim state from `from` onto `to`, deduplicating if `to` already exists.
    pub fn remap_player(&mut self, from: u32, to: u32) {
        if from == to {
            return;
        }
        if self.players.contains(&from) {
            if self.players.contains(&to) {
                self.players.retain(|&p| p != from);
            } else {
                for p in &mut self.players {
                    if *p == from {
                        *p = to;
                    }
                }
            }
        }
        let mut idx = 0;
        while idx < self.actions.len() {
            if self.actions[idx].player == from {
                let entry = self.actions[idx];
                if let Some(existing) = self
                    .actions
                    .iter_mut()
                    .find(|a| a.player == to && a.action_hash == entry.action_hash)
                {
                    existing.held = entry.held;
                    existing.value = entry.value;
                    self.actions.remove(idx);
                    continue;
                }
                self.actions[idx].player = to;
            }
            idx += 1;
        }
        if let Some(from_pos) = self.aims.iter().position(|a| a.player == from) {
            let mut moved = self.aims.remove(from_pos);
            moved.player = to;
            if let Some(existing) = self.aims.iter_mut().find(|a| a.player == to) {
                *existing = moved;
            } else {
                self.aims.push(moved);
            }
        }
    }

    /// Apply a network player input frame in place with zero steady-state heap allocations.
    pub fn apply_network_player_input(
        &mut self,
        player: u32,
        yaw_rad: f32,
        pitch_rad: f32,
        actions: impl Iterator<Item = (u64, bool, f32)>,
    ) {
        if !self.players.contains(&player) {
            self.players.push(player);
        }
        self.actions.retain(|a| a.player != player);
        for (action_hash, held, value) in actions {
            let clean_val = if !value.is_finite() || value == 0.0 {
                0.0
            } else {
                value
            };
            self.actions.push(PlayerActionEntry {
                player,
                action_hash,
                held,
                value: clean_val,
            });
        }
        self.set_aim(player, yaw_rad, pitch_rad);
    }

    #[must_use]
    pub fn capture_frame(&self, tick: u64) -> PlayerActionFrame {
        PlayerActionFrame {
            tick,
            players: self.players.clone(),
            actions: self.actions.clone(),
            aims: self.aims.clone(),
            pointer_capture_requested: self.pointer_capture_requested,
            presentation: self.presentation,
        }
    }

    pub fn apply_frame(&mut self, frame: &PlayerActionFrame) {
        self.players.clear();
        self.players.extend_from_slice(&frame.players);
        self.actions.clear();
        self.actions.extend_from_slice(&frame.actions);
        self.aims.clear();
        self.aims.extend_from_slice(&frame.aims);
        self.pointer_capture_requested = frame.pointer_capture_requested;
        self.presentation = frame.presentation;
    }
}

/// Deferred structural/component command queued during system execution (`ECS-10`).
#[derive(Clone, Copy, Debug)]
pub enum QueuedCommand {
    Spawn {
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
    },
    Despawn {
        entity: EntityId,
    },
    InsertRaw {
        entity: EntityId,
        comp: ComponentId,
        offset: usize,
        len: usize,
    },
    Remove {
        entity: EntityId,
        comp: ComponentId,
    },
}

/// Zero-steady-state-allocation buffer for deferred [`QueuedCommand`]s (`ECS-10`, `ARCH-4`).
#[derive(Clone, Debug, Default)]
pub struct CommandBuffer {
    pub commands: Vec<QueuedCommand>,
    pub payload: Vec<u8>,
}

impl CommandBuffer {
    pub fn push_spawn(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
    ) {
        self.commands.push(QueuedCommand::Spawn {
            entity,
            parent,
            flags,
            name,
        });
    }

    pub fn push_despawn(&mut self, entity: EntityId) {
        self.commands.push(QueuedCommand::Despawn { entity });
    }

    pub fn push_insert(&mut self, entity: EntityId, comp: ComponentId, bytes: &[u8]) {
        let offset = self.payload.len();
        self.payload.extend_from_slice(bytes);
        self.commands.push(QueuedCommand::InsertRaw {
            entity,
            comp,
            offset,
            len: bytes.len(),
        });
    }

    pub fn push_remove(&mut self, entity: EntityId, comp: ComponentId) {
        self.commands.push(QueuedCommand::Remove { entity, comp });
    }

    pub fn clear(&mut self) {
        self.commands.clear();
        self.payload.clear();
    }
}
