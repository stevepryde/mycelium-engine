//! Bounded causal trace ring (`ECS-12`).

use mycelium_api::SystemPhase;
use mycelium_schema::{EntityId, SymbolId};
use serde::{Deserialize, Serialize};

use crate::arena::Arena;

/// Maximum number of entries retained in [`CausalTraceRing`] (`ECS-12`).
pub const TRACE_RING_CAPACITY: usize = 8_192;

/// Classification of a causal trace event (`ECS-12`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceKind {
    Spawned,
    Despawned,
    ComponentMutated,
    EventEmitted,
    LogicSwapped,
    SystemPanicked,
}

#[derive(Clone, Debug)]
struct TraceSlot {
    seq: u64,
    tick: u64,
    phase: Option<SystemPhase>,
    kind: TraceKind,
    system_slug: SymbolId,
    entity: Option<EntityId>,
    component_or_event: SymbolId,
    detail: Option<String>,
    old_len: u8,
    old_sample: [u8; 32],
    new_len: u8,
    new_sample: [u8; 32],
}

impl Default for TraceSlot {
    fn default() -> Self {
        Self {
            seq: 0,
            tick: 0,
            phase: None,
            kind: TraceKind::Spawned,
            system_slug: SymbolId::EMPTY,
            entity: None,
            component_or_event: SymbolId::EMPTY,
            detail: None,
            old_len: 0,
            old_sample: [0u8; 32],
            new_len: 0,
            new_sample: [0u8; 32],
        }
    }
}

/// Resolved, JSON-serializable trace record returned by [`CausalTraceRing::query`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    pub seq: u64,
    pub tick: u64,
    pub phase: Option<SystemPhase>,
    pub kind: TraceKind,
    pub system_slug: Option<String>,
    pub entity: Option<u64>,
    pub component_or_event: Option<String>,
    pub summary: Option<String>,
    pub old_sample_hex: Option<String>,
    pub new_sample_hex: Option<String>,
}

/// Query filter for [`CausalTraceRing::query`] (`AGT-5`).
#[derive(Clone, Debug, Default)]
pub struct TraceFilter {
    pub entity: Option<EntityId>,
    pub component: Option<String>,
    pub event: Option<String>,
    pub system: Option<String>,
    pub kind: Option<TraceKind>,
    pub since_tick: Option<u64>,
    pub limit: Option<usize>,
}

/// Fixed-capacity ring buffer recording structural, mutation, event, reload, and panic trace entries (`ECS-12`).
///
/// Zero overhead when disabled, and zero steady-state allocations when warmed up / pre-allocated.
#[derive(Clone, Debug)]
pub struct CausalTraceRing {
    enabled: bool,
    slots: Vec<TraceSlot>,
    write_cursor: usize,
    total_written: u64,
}

impl Default for CausalTraceRing {
    fn default() -> Self {
        Self::new(false)
    }
}

impl CausalTraceRing {
    /// Create a causal trace ring (pre-allocating `TRACE_RING_CAPACITY` slots immediately if `enabled`).
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        let slots = if enabled {
            vec![TraceSlot::default(); TRACE_RING_CAPACITY]
        } else {
            Vec::new()
        };
        Self {
            enabled,
            slots,
            write_cursor: 0,
            total_written: 0,
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled && self.slots.len() < TRACE_RING_CAPACITY {
            self.slots
                .resize_with(TRACE_RING_CAPACITY, TraceSlot::default);
        }
    }

    #[must_use]
    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    #[must_use]
    pub fn len(&self) -> usize {
        (self.total_written as usize).min(self.slots.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_written == 0
    }

    pub fn clear(&mut self) {
        self.write_cursor = 0;
        self.total_written = 0;
    }

    /// Record a trace event without allocating heap memory (for spawns, despawns, mutations, events).
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        tick: u64,
        phase: Option<SystemPhase>,
        kind: TraceKind,
        system_slug: SymbolId,
        entity: Option<EntityId>,
        component_or_event: SymbolId,
        old_bytes: Option<&[u8]>,
        new_bytes: Option<&[u8]>,
    ) {
        if !self.enabled {
            return;
        }
        let slot = self.next_slot_mut(tick, phase, kind, system_slug, entity, component_or_event);
        slot.detail = None;
        copy_sample(old_bytes, &mut slot.old_len, &mut slot.old_sample);
        copy_sample(new_bytes, &mut slot.new_len, &mut slot.new_sample);
    }

    /// Record a trace event with an optional human-readable detail string (for reloads/panics).
    #[allow(clippy::too_many_arguments)]
    pub fn record_with_detail(
        &mut self,
        tick: u64,
        phase: Option<SystemPhase>,
        kind: TraceKind,
        system_slug: SymbolId,
        entity: Option<EntityId>,
        component_or_event: SymbolId,
        detail: Option<String>,
    ) {
        if !self.enabled {
            return;
        }
        let slot = self.next_slot_mut(tick, phase, kind, system_slug, entity, component_or_event);
        slot.detail = detail;
        slot.old_len = 0;
        slot.new_len = 0;
    }

    fn next_slot_mut(
        &mut self,
        tick: u64,
        phase: Option<SystemPhase>,
        kind: TraceKind,
        system_slug: SymbolId,
        entity: Option<EntityId>,
        component_or_event: SymbolId,
    ) -> &mut TraceSlot {
        if self.slots.len() < TRACE_RING_CAPACITY {
            self.slots
                .resize_with(TRACE_RING_CAPACITY, TraceSlot::default);
        }
        self.total_written += 1;
        let seq = self.total_written;
        let idx = self.write_cursor % TRACE_RING_CAPACITY;
        self.write_cursor = (idx + 1) % TRACE_RING_CAPACITY;
        let slot = &mut self.slots[idx];
        slot.seq = seq;
        slot.tick = tick;
        slot.phase = phase;
        slot.kind = kind;
        slot.system_slug = system_slug;
        slot.entity = entity;
        slot.component_or_event = component_or_event;
        slot
    }

    /// Ticks of emitted events and failures recorded after a previous
    /// [`Self::total_written`] cursor. Skip overwritten slots and avoid resolving
    /// (or allocating) the full trace entries for the Director timeline.
    pub fn event_ticks_since(&self, cursor: u64) -> impl Iterator<Item = u64> + '_ {
        let unread = self
            .total_written
            .saturating_sub(cursor)
            .min(self.len() as u64) as usize;
        let start = self.write_cursor + TRACE_RING_CAPACITY - unread;
        (0..unread).filter_map(move |offset| {
            let slot = &self.slots[(start + offset) % TRACE_RING_CAPACITY];
            matches!(
                slot.kind,
                TraceKind::EventEmitted | TraceKind::SystemPanicked
            )
            .then_some(slot.tick)
        })
    }

    /// Query matching entries in chronological order (most recent up to `limit`, default `50`).
    #[must_use]
    pub fn query(&self, filter: &TraceFilter, arena: &Arena) -> Vec<TraceEntry> {
        let count = self.len();
        if count == 0 {
            return Vec::new();
        }
        let limit = filter.limit.unwrap_or(50);
        if limit == 0 {
            return Vec::new();
        }

        let start = if self.total_written as usize >= TRACE_RING_CAPACITY {
            self.write_cursor
        } else {
            0
        };

        let mut matched = Vec::new();
        for offset in (0..count).rev() {
            let idx = (start + offset) % TRACE_RING_CAPACITY;
            let slot = &self.slots[idx];

            if let Some(since) = filter.since_tick
                && slot.tick < since
            {
                continue;
            }
            if let Some(kind) = filter.kind
                && slot.kind != kind
            {
                continue;
            }
            if let Some(ent) = filter.entity
                && slot.entity != Some(ent)
            {
                continue;
            }

            let sys_name = if slot.system_slug == SymbolId::EMPTY {
                None
            } else {
                arena.resolve_symbol(slot.system_slug)
            };
            if let Some(ref expected_sys) = filter.system
                && sys_name != Some(expected_sys.as_str())
            {
                continue;
            }

            let target_name = if slot.component_or_event == SymbolId::EMPTY {
                None
            } else {
                arena.resolve_symbol(slot.component_or_event)
            };
            if let Some(ref comp) = filter.component
                && (slot.kind != TraceKind::ComponentMutated || target_name != Some(comp.as_str()))
            {
                continue;
            }
            if let Some(ref ev) = filter.event
                && (slot.kind != TraceKind::EventEmitted || target_name != Some(ev.as_str()))
            {
                continue;
            }

            matched.push(TraceEntry {
                seq: slot.seq,
                tick: slot.tick,
                phase: slot.phase,
                kind: slot.kind,
                system_slug: sys_name.map(str::to_string),
                entity: slot.entity.map(EntityId::raw),
                component_or_event: target_name.map(str::to_string),
                summary: slot.detail.clone(),
                old_sample_hex: format_hex_sample(&slot.old_sample, slot.old_len),
                new_sample_hex: format_hex_sample(&slot.new_sample, slot.new_len),
            });

            if matched.len() >= limit {
                break;
            }
        }
        matched.reverse();
        matched
    }
}

fn copy_sample(src: Option<&[u8]>, out_len: &mut u8, out_buf: &mut [u8; 32]) {
    if let Some(bytes) = src {
        let len = bytes.len().min(32);
        *out_len = len as u8;
        out_buf[..len].copy_from_slice(&bytes[..len]);
    } else {
        *out_len = 0;
    }
}

fn format_hex_sample(buf: &[u8; 32], len: u8) -> Option<String> {
    if len == 0 {
        return None;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(usize::from(len) * 2);
    for &b in &buf[..usize::from(len)] {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 15)]));
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_cursor_skips_overwritten_events_and_unrelated_mutations() {
        let mut ring = CausalTraceRing::new(true);
        let emit = |ring: &mut CausalTraceRing, tick, kind| {
            ring.record(
                tick,
                None,
                kind,
                SymbolId::EMPTY,
                None,
                SymbolId::EMPTY,
                None,
                None,
            );
        };
        emit(&mut ring, 2, TraceKind::EventEmitted);
        for _ in 1..TRACE_RING_CAPACITY {
            emit(&mut ring, 3, TraceKind::ComponentMutated);
        }
        emit(&mut ring, 5, TraceKind::EventEmitted);
        let cursor = ring.total_written();
        emit(&mut ring, 6, TraceKind::Spawned);
        emit(&mut ring, 8, TraceKind::SystemPanicked);
        assert!(ring.event_ticks_since(0).eq([5, 8]));
        assert!(ring.event_ticks_since(cursor).eq([8]));
    }

    #[test]
    fn ring_overwrites_oldest_and_filters_by_entity_and_system() {
        let mut arena = Arena::default();
        let sys_a = arena.intern_symbol("move_sys");
        let sys_b = arena.intern_symbol("dmg_sys");
        let comp = arena.intern_symbol("health");
        let e1 = EntityId::new(0, 1).unwrap();
        let e2 = EntityId::new(1, 1).unwrap();

        let mut ring = CausalTraceRing::new(true);
        for t in 1..=(TRACE_RING_CAPACITY as u64 + 10) {
            ring.record(
                t,
                Some(SystemPhase::Gameplay),
                TraceKind::ComponentMutated,
                if t % 2 == 0 { sys_a } else { sys_b },
                Some(if t % 3 == 0 { e1 } else { e2 }),
                comp,
                None,
                Some(&t.to_le_bytes()),
            );
        }
        assert_eq!(ring.len(), TRACE_RING_CAPACITY);

        let hits = ring.query(
            &TraceFilter {
                entity: Some(e1),
                system: Some("move_sys".into()),
                since_tick: Some(TRACE_RING_CAPACITY as u64),
                limit: Some(10),
                ..Default::default()
            },
            &arena,
        );
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.entity == Some(e1.raw())));
        assert!(
            hits.iter()
                .all(|h| h.system_slug.as_deref() == Some("move_sys"))
        );
    }
}
