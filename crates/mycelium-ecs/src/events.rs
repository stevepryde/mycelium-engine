//! Double-buffered typed event ring, tuneable singletons, player input state, and deferred command buffer (`ECS-10`, `ECS-11`, `ARCH-4`).

use std::sync::Arc;

use mycelium_api::SystemPhase;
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

/// Per-tick snapshot of player inputs recorded by `RewindRing` (`ECS-8`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerActionFrame {
    pub tick: u64,
    pub players: Vec<u32>,
    pub actions: Vec<PlayerActionEntry>,
}

/// Live player input state exposed via `WorldHost` (`NET-4`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerInputState {
    pub players: Vec<u32>,
    pub actions: Vec<PlayerActionEntry>,
}

impl PlayerInputState {
    pub fn set_players(&mut self, players: &[u32]) {
        self.players.clear();
        self.players.extend_from_slice(players);
    }

    pub fn set_action(&mut self, player: u32, action_hash: u64, held: bool, value: f32) {
        if let Some(existing) = self
            .actions
            .iter_mut()
            .find(|a| a.player == player && a.action_hash == action_hash)
        {
            existing.held = held;
            existing.value = value;
        } else {
            self.actions.push(PlayerActionEntry {
                player,
                action_hash,
                held,
                value,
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
    pub fn capture_frame(&self, tick: u64) -> PlayerActionFrame {
        PlayerActionFrame {
            tick,
            players: self.players.clone(),
            actions: self.actions.clone(),
        }
    }

    pub fn apply_frame(&mut self, frame: &PlayerActionFrame) {
        self.players.clear();
        self.players.extend_from_slice(&frame.players);
        self.actions.clear();
        self.actions.extend_from_slice(&frame.actions);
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
