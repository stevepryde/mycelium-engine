//! Multiplayer ECS support: `ClientIntent` double-buffered registry (`NET-4`), combined
//! replication schema digest (`NET-3`), server-ID entity activation (`NET-7`), and
//! `SystemDomain::Presentation` local-entity isolation & mutation traps (`NET-9`).

use std::sync::Arc;

use mycelium_api::{SimRole, SystemDomain};
use mycelium_schema::{
    ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId, SchemaDescriptor,
    validate_finite_bytes,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sgl_core::{Digest, StateHasher};

use crate::entity::EntitySlot;
use crate::world::World;

/// Serialized client->server RPC intent record (`NET-4`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawClientIntent {
    pub player: u32,
    pub slug_hash: u64,
    pub payload: Vec<u8>,
}

/// Registry and zero-steady-state-allocation queues for `#[derive(ClientIntent)]` commands (`NET-4`).
#[derive(Clone, Debug, Default)]
pub struct IntentRegistry {
    schemas: Arc<FxHashMap<u64, SchemaDescriptor>>,
    /// Intents queued by a `SimRole::Client` world awaiting network transmission over `Reliable(LANE_CONTROL)`.
    outbound: Vec<RawClientIntent>,
    /// Validated intents staged before or during the current tick for `Authority` systems.
    staged_inbound: Vec<RawClientIntent>,
    /// Active intents readable via `ctx.read_intents::<I>()` during the current tick.
    active_inbound: Vec<RawClientIntent>,
}

impl IntentRegistry {
    pub fn register(&mut self, schema: SchemaDescriptor) {
        Arc::make_mut(&mut self.schemas).insert(schema.slug_hash, schema);
    }

    #[must_use]
    pub fn schema(&self, slug_hash: u64) -> Option<&SchemaDescriptor> {
        self.schemas.get(&slug_hash)
    }

    pub fn schemas(&self) -> impl Iterator<Item = &SchemaDescriptor> {
        self.schemas.values()
    }

    /// Promote staged inbound intents at the start of a simulation tick (`World::step`).
    pub fn begin_step(&mut self) {
        self.active_inbound.clear();
        std::mem::swap(&mut self.active_inbound, &mut self.staged_inbound);
    }

    /// Clear consumed active intents at the end of `PostSim`.
    pub fn end_step(&mut self) {
        self.active_inbound.clear();
    }

    /// Queue an intent emitted by a gameplay/presentation system via `ctx.send_intent` (`NET-4`).
    ///
    /// - `Standalone`: delivers locally to `Authority` systems in the same/next step.
    /// - `Client`: queues once onto `outbound` for `Reliable(LANE_CONTROL)` transmission (suppressed during replay).
    /// - `Server`: no-op (`Authority` systems consume intents received over the network via `push_validated_network_intent`).
    pub fn send_from_system(
        &mut self,
        role: SimRole,
        in_step: bool,
        suppress_client_outbound: bool,
        player: u32,
        slug_hash: u64,
        bytes: &[u8],
    ) {
        if let Some(schema) = self.schemas.get(&slug_hash)
            && (bytes.len() != schema.size || validate_finite_bytes(schema, bytes).is_err())
        {
            return;
        }
        match role {
            SimRole::Client => {
                if !suppress_client_outbound {
                    self.outbound.push(RawClientIntent {
                        player,
                        slug_hash,
                        payload: bytes.to_vec(),
                    });
                }
            }
            SimRole::Standalone => {
                let record = RawClientIntent {
                    player,
                    slug_hash,
                    payload: bytes.to_vec(),
                };
                if in_step {
                    self.active_inbound.push(record);
                } else {
                    self.staged_inbound.push(record);
                }
            }
            SimRole::Server => {}
        }
    }

    /// Validate an incoming network intent packet against its registered `SchemaDescriptor`
    /// and stage it for the next `Server` simulation tick (`NET-4`).
    pub fn push_validated_network_intent(
        &mut self,
        player: u32,
        slug_hash: u64,
        bytes: &[u8],
    ) -> Result<(), String> {
        let Some(schema) = self.schemas.get(&slug_hash) else {
            return Err(format!("unknown ClientIntent schema hash {slug_hash:#x}"));
        };
        if bytes.len() != schema.size {
            return Err(format!(
                "ClientIntent `{}` byte length mismatch: expected {}, got {}",
                schema.slug,
                schema.size,
                bytes.len()
            ));
        }
        validate_finite_bytes(schema, bytes)
            .map_err(|e| format!("non-finite float in ClientIntent `{}`: {e}", schema.slug))?;
        self.staged_inbound.push(RawClientIntent {
            player,
            slug_hash,
            payload: bytes.to_vec(),
        });
        Ok(())
    }

    /// Drain outbound intents queued on a `SimRole::Client` world for network transmission.
    pub fn drain_outbound(&mut self, out: &mut Vec<RawClientIntent>) {
        out.append(&mut self.outbound);
    }

    pub fn read_raw(&self, slug_hash: u64, visit: &mut dyn FnMut(u32, &[u8])) {
        for item in &self.active_inbound {
            if item.slug_hash == slug_hash {
                visit(item.player, &item.payload);
            }
        }
    }
}

impl World {
    #[must_use]
    pub fn intents(&self) -> &IntentRegistry {
        &self.intents
    }

    pub fn intents_mut(&mut self) -> &mut IntentRegistry {
        &mut self.intents
    }

    /// Register a `#[derive(ClientIntent)]` schema directly (e.g. in standalone/net unit tests).
    pub fn register_intent_schema(&mut self, schema: SchemaDescriptor) {
        self.intents.register(schema);
    }

    /// Drain outbound client intents queued during recent ticks (`NET-4`).
    pub fn drain_outbound_intents(&mut self, out: &mut Vec<RawClientIntent>) {
        self.intents.drain_outbound(out);
    }

    /// Validate and stage an incoming network client intent on an authoritative server (`NET-4`).
    pub fn push_validated_client_intent(
        &mut self,
        player: u32,
        slug_hash: u64,
        bytes: &[u8],
    ) -> Result<(), String> {
        self.intents
            .push_validated_network_intent(player, slug_hash, bytes)
    }

    /// Compute the combined `BLAKE3` replication + intent schema digest checked during
    /// `ClientHello` / `ServerWelcome` (`NET-3`, `NET-10`).
    #[must_use]
    pub fn replication_schema_digest(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"mycelium-net-schemas-v1");

        let mut comp_schemas: Vec<(&str, [u8; 32], u16)> = self
            .components
            .entries
            .iter()
            .filter(|e| {
                e.active
                    && (e.schema.flags.contains(ComponentFlags::REPLICATED)
                        || e.schema.flags.contains(ComponentFlags::PREDICTED))
            })
            .map(|e| (e.schema.slug, e.layout_hash, e.schema.flags.0))
            .collect();
        comp_schemas.sort_unstable_by_key(|(slug, _, _)| *slug);
        hasher.update(&(comp_schemas.len() as u64).to_le_bytes());
        for (slug, layout_hash, flags) in comp_schemas {
            hasher.update(slug.as_bytes());
            hasher.update(&flags.to_le_bytes());
            hasher.update(&layout_hash);
        }

        let mut intent_schemas: Vec<(&str, [u8; 32])> = self
            .intents
            .schemas()
            .map(|s| (s.slug, s.layout_hash()))
            .collect();
        intent_schemas.sort_unstable_by_key(|(slug, _)| *slug);
        hasher.update(&(intent_schemas.len() as u64).to_le_bytes());
        for (slug, layout_hash) in intent_schemas {
            hasher.update(slug.as_bytes());
            hasher.update(&layout_hash);
        }

        *hasher.finalize().as_bytes()
    }

    /// Compute a canonical `BLAKE3` digest over all live non-`LOCAL_ONLY` entities and their
    /// `ComponentFlags::REPLICATED` components (`NET-5`, `NET-9`).
    #[must_use]
    pub fn replicated_state_digest(&self) -> Digest {
        let mut hasher = StateHasher::new();
        hasher.u32(1);
        let mut live: Vec<(EntityId, EntitySlot)> = Vec::with_capacity(self.entities.live_count());
        self.entities.collect_live_sorted(&mut live);

        let replicated_live: Vec<(EntityId, EntitySlot)> = live
            .into_iter()
            .filter(|(id, slot)| !id.is_local() && !slot.flags.contains(EntityFlags::LOCAL_ONLY))
            .collect();
        hasher.length(replicated_live.len());

        for (entity, slot) in replicated_live {
            hasher.u64(entity.raw());
            let arch = &self.archetypes.archetypes[slot.archetype_id as usize];
            let page = &arch.pages[slot.page_idx as usize];
            for &col_idx in &arch.layout.digest_col_order {
                let cid = arch.layout.columns[col_idx].component;
                let schema = self.components.schema(cid);
                if !schema.flags.contains(ComponentFlags::REPLICATED) {
                    continue;
                }
                hasher.u64(schema.slug_hash);
                let cell = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
                schema.hash_canonical_bytes(cell, &mut hasher);
            }
        }
        hasher.finish()
    }

    /// Spawn a replicated entity on a `Client` world using the exact authoritative `EntityId`
    /// assigned by the `Server` (`NET-7`).
    pub fn spawn_replicated_with_id(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: Option<&str>,
        lineage: LineageId,
    ) -> Result<(), String> {
        if self.entities.is_alive(entity) {
            return Ok(());
        }
        self.entities.prepare_replicated_slot(entity)?;
        let name_sym = name.map_or(mycelium_schema::SymbolId::EMPTY, |s| {
            self.arena.intern_symbol(s)
        });
        if !self.activate_spawn_internal(entity, parent, flags, name_sym, lineage) {
            return Err(format!("failed to activate replicated entity {entity}"));
        }
        Ok(())
    }

    /// Immediately spawn a client-local presentation entity (`LOCAL_SLOT_BIT` + `LOCAL_ONLY`, `NET-9`).
    pub fn spawn_local_immediate(
        &mut self,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: Option<&str>,
    ) -> EntityId {
        let entity = self.entities.reserve_local();
        let name_sym = name.map_or(mycelium_schema::SymbolId::EMPTY, |s| {
            self.arena.intern_symbol(s)
        });
        let local_flags = flags.with(EntityFlags::LOCAL_ONLY, true);
        let ok =
            self.activate_spawn_internal(entity, parent, local_flags, name_sym, LineageId::DYNAMIC);
        debug_assert!(ok, "freshly reserved local entity must activate");
        entity
    }

    #[inline]
    pub(crate) fn is_entity_local_presentation(&self, entity: EntityId) -> bool {
        entity.is_local()
            || self
                .entities
                .get(entity)
                .is_some_and(|s| s.flags.contains(EntityFlags::LOCAL_ONLY))
    }

    pub(crate) fn guard_presentation_mutation(
        &self,
        entity: EntityId,
        comp: Option<ComponentId>,
        op: &str,
    ) {
        if self.current_domain != Some(SystemDomain::Presentation) {
            return;
        }
        if self.is_entity_local_presentation(entity) {
            return;
        }
        match comp {
            None => panic!(
                "NET-9 violation: SystemDomain::Presentation system cannot {op} server-owned entity {entity}"
            ),
            Some(cid) => {
                let schema = self.components.schema(cid);
                if schema.flags.contains(ComponentFlags::REPLICATED) {
                    panic!(
                        "NET-9 violation: SystemDomain::Presentation system cannot {op} REPLICATED component `{}` on server-owned entity {entity}",
                        schema.slug
                    );
                }
            }
        }
    }
}
