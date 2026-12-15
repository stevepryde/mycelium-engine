//! O(N) chunk-AOI spatial indexing, spawn baseline extraction, and starvation-ordered
//! quantized delta packing (`NET-7`, `NET-8`).

use std::collections::VecDeque;

use mycelium_api::{Component, Mover3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentFlags, ComponentId, EntityFlags, EntityId, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_core::prediction::InputQueue;
use sgl_net::{ConnectionId, Delivery, Lane, MAX_UNRELIABLE_BYTES, SendError, ServerIo};

use crate::interpolation::resolve_component_id;
use crate::net_wire::{
    AoiEntitySpawn, LANE_LIFECYCLE, LANE_WORLD_STATE, NetInputFrame, QuantizedDeltaBatch,
    QuantizedEntityDelta, QuantizedMover3d, QuantizedTransform3d, ServerWireMsg, encode_server_msg,
    encode_server_msg_into_slice,
};

const AOI_ENTER_BATCH_LIMIT: usize = 32;
const AOI_EXIT_BATCH_LIMIT: usize = 256;

pub(crate) struct ClientSession {
    pub conn: ConnectionId,
    pub joined: bool,
    pub player_id: u32,
    pub avatar_entity: Option<EntityId>,
    pub anchor_chunk: ChunkCoord,
    pub input_queue: InputQueue<NetInputFrame>,
    pub last_acked_input_tick: u64,
    pub acked_baseline_tick: u64,
    pub known_aoi: FxHashSet<EntityId>,
    pub entity_priority: FxHashMap<EntityId, f32>,
    pub entity_last_sent_tick: FxHashMap<EntityId, u64>,
    pub pending_reliable: VecDeque<(Lane, Vec<u8>)>,
}

impl ClientSession {
    pub fn new_pending(conn: ConnectionId, capacity: usize, start_tick: u64) -> Self {
        Self {
            conn,
            joined: false,
            player_id: 0,
            avatar_entity: None,
            anchor_chunk: ChunkCoord::ZERO,
            input_queue: InputQueue::new(start_tick, capacity.max(1)),
            last_acked_input_tick: start_tick.saturating_sub(1),
            acked_baseline_tick: 0,
            known_aoi: FxHashSet::default(),
            entity_priority: FxHashMap::default(),
            entity_last_sent_tick: FxHashMap::default(),
            pending_reliable: VecDeque::new(),
        }
    }
}

#[derive(Default)]
pub(crate) struct AoiScratch {
    pub desired_set: FxHashSet<EntityId>,
    pub desired_list: Vec<EntityId>,
    pub exits: Vec<EntityId>,
    pub enters: Vec<EntityId>,
    pub candidates: Vec<(EntityId, f32)>,
}

#[derive(Default)]
pub(crate) struct AoiSpatialIndex {
    pub chunk_entities: FxHashMap<ChunkCoord, Vec<EntityId>>,
    pub persistent_globals: Vec<EntityId>,
    pub slot_dirty: Vec<u64>,
    pub slot_chunk: Vec<ChunkCoord>,
    pub slot_is_static: Vec<bool>,
}

impl AoiSpatialIndex {
    pub fn rebuild(&mut self, world: &World) {
        for list in self.chunk_entities.values_mut() {
            list.clear();
        }
        self.persistent_globals.clear();

        let total_slots = world.entities().total_slots() as usize;
        if self.slot_dirty.len() < total_slots {
            self.slot_dirty.resize(total_slots, 0);
            self.slot_chunk.resize(total_slots, ChunkCoord::ZERO);
            self.slot_is_static.resize(total_slots, false);
        }

        let wt_id = resolve_component_id::<WorldTransform3d>(world);
        let entities = world.entities();

        for arch in &world.archetypes().archetypes {
            let mut rep_cols: Vec<usize> = Vec::new();
            for (col_idx, col) in arch.layout.columns.iter().enumerate() {
                if world
                    .components()
                    .schema(col.component)
                    .flags
                    .contains(ComponentFlags::REPLICATED)
                {
                    rep_cols.push(col_idx);
                }
            }
            if rep_cols.is_empty() {
                continue;
            }
            let wt_col_idx = wt_id.and_then(|id| arch.layout.column_index(id));
            let wt_sz = core::mem::size_of::<WorldTransform3d>();

            for page in &arch.pages {
                let mut page_dirty_max = 0u64;
                for &col_idx in &rep_cols {
                    page_dirty_max = page_dirty_max.max(page.dirty_ticks.get(col_idx));
                }
                let wt_bytes = wt_col_idx.map(|ci| {
                    let col = &arch.layout.columns[ci];
                    &page.as_bytes()[col.offset..col.offset + col.size * page.len]
                });

                for (row_idx, &eid) in page.entities[..page.len].iter().enumerate() {
                    let Some(slot) = entities.get(eid) else {
                        continue;
                    };
                    if eid.is_local() || slot.flags.contains(EntityFlags::LOCAL_ONLY) {
                        continue;
                    }
                    let s_idx = eid.slot() as usize;
                    self.slot_dirty[s_idx] = page_dirty_max;
                    self.slot_is_static[s_idx] = slot.flags.contains(EntityFlags::STATIC);

                    if let Some(wt_col) = wt_bytes {
                        let wt = WorldTransform3d::read_component_bytes(
                            &wt_col[row_idx * wt_sz..(row_idx + 1) * wt_sz],
                        );
                        self.slot_chunk[s_idx] = wt.chunk;
                        if slot.flags.contains(EntityFlags::PERSISTENT) {
                            self.persistent_globals.push(eid);
                        } else {
                            self.chunk_entities.entry(wt.chunk).or_default().push(eid);
                        }
                    } else {
                        self.slot_chunk[s_idx] = ChunkCoord::ZERO;
                        self.persistent_globals.push(eid);
                    }
                }
            }
        }
    }

    pub fn collect_interest(
        &self,
        center: ChunkCoord,
        radius: i32,
        avatar: Option<EntityId>,
        world: &World,
        scratch: &mut AoiScratch,
    ) {
        scratch.desired_set.clear();
        scratch.desired_list.clear();
        for &eid in &self.persistent_globals {
            if scratch.desired_set.insert(eid) {
                scratch.desired_list.push(eid);
            }
        }
        if let Some(av) = avatar
            && world.entities().is_alive(av)
            && scratch.desired_set.insert(av)
        {
            scratch.desired_list.push(av);
        }
        let r = radius.max(0);
        for dy in -r..=r {
            for dz in -r..=r {
                for dx in -r..=r {
                    let cc = ChunkCoord::new(center.x + dx, center.y + dy, center.z + dz);
                    if let Some(list) = self.chunk_entities.get(&cc) {
                        for &eid in list {
                            if scratch.desired_set.insert(eid) {
                                scratch.desired_list.push(eid);
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(crate) struct DeltaPackConfig {
    pub server_tick: u64,
    pub wt_id: Option<ComponentId>,
    pub mv_id: Option<ComponentId>,
    pub chunk_size: f32,
    pub max_datagrams: usize,
}

pub(crate) fn diff_and_send_aoi(
    world: &World,
    session: &mut ClientSession,
    io: &mut dyn ServerIo,
    scratch: &mut AoiScratch,
    server_tick: u64,
    telemetry: &mut crate::net_server::NetServerTelemetry,
) {
    scratch.exits.clear();
    for &eid in &session.known_aoi {
        if !scratch.desired_set.contains(&eid) {
            scratch.exits.push(eid);
        }
    }
    for &eid in &scratch.exits {
        session.known_aoi.remove(&eid);
        session.entity_priority.remove(&eid);
        session.entity_last_sent_tick.remove(&eid);
    }
    for chunk in scratch.exits.chunks(AOI_EXIT_BATCH_LIMIT) {
        if let Ok(bytes) = encode_server_msg(&ServerWireMsg::AoiExit(chunk.to_vec())) {
            telemetry.total_aoi_exits += chunk.len() as u64;
            queue_or_send_reliable(
                io,
                session,
                LANE_LIFECYCLE,
                bytes,
                &mut telemetry.bytes_sent_per_client,
            );
        }
    }

    scratch.enters.clear();
    for &eid in &scratch.desired_list {
        if session.known_aoi.insert(eid) {
            session.entity_priority.insert(eid, 0.0);
            session.entity_last_sent_tick.insert(eid, server_tick);
            scratch.enters.push(eid);
        }
    }
    for chunk in scratch.enters.chunks(AOI_ENTER_BATCH_LIMIT) {
        let spawns: Vec<AoiEntitySpawn> = chunk
            .iter()
            .filter_map(|&eid| build_aoi_spawn(world, eid))
            .collect();
        if !spawns.is_empty()
            && let Ok(bytes) = encode_server_msg(&ServerWireMsg::AoiEnter(spawns))
        {
            telemetry.total_aoi_enters += chunk.len() as u64;
            queue_or_send_reliable(
                io,
                session,
                LANE_LIFECYCLE,
                bytes,
                &mut telemetry.bytes_sent_per_client,
            );
        }
    }
}

pub(crate) fn pack_and_send_deltas(
    world: &World,
    session: &mut ClientSession,
    io: &mut dyn ServerIo,
    index: &AoiSpatialIndex,
    scratch: &mut AoiScratch,
    cfg: DeltaPackConfig,
    telemetry: &mut crate::net_server::NetServerTelemetry,
) {
    let server_tick = cfg.server_tick;
    let wt_id = cfg.wt_id;
    let mv_id = cfg.mv_id;
    let chunk_size = cfg.chunk_size;
    let max_datagrams = cfg.max_datagrams;
    let bytes_sent = &mut telemetry.bytes_sent_per_client;
    let last_datagram_max_bytes = &mut telemetry.last_datagram_max_bytes;
    let center = session.anchor_chunk;
    scratch.candidates.clear();
    for &eid in &session.known_aoi {
        let is_avatar = Some(eid) == session.avatar_entity;
        let last_sent = session
            .entity_last_sent_tick
            .get(&eid)
            .copied()
            .unwrap_or(0);
        if !is_avatar && last_sent == server_tick {
            continue;
        }
        let s_idx = eid.slot() as usize;
        let dirty_max = index.slot_dirty.get(s_idx).copied().unwrap_or(0);
        let is_static = index.slot_is_static.get(s_idx).copied().unwrap_or(false);
        if !is_avatar && (is_static || dirty_max <= last_sent) {
            continue;
        }
        let weight = if is_avatar {
            f32::INFINITY
        } else {
            let ec = index.slot_chunk.get(s_idx).copied().unwrap_or(center);
            1.0 / (1.0 + (ec.to_ivec3() - center.to_ivec3()).length_squared() as f32)
        };
        let acc = session.entity_priority.entry(eid).or_insert(0.0);
        *acc = if is_avatar {
            f32::INFINITY
        } else {
            *acc + weight
        };
        scratch.candidates.push((eid, *acc));
    }

    let max_consider = (max_datagrams * 48).max(16);
    if scratch.candidates.len() > max_consider {
        scratch
            .candidates
            .select_nth_unstable_by(max_consider, |a, b| b.1.total_cmp(&a.1));
        scratch.candidates.truncate(max_consider);
    }
    scratch
        .candidates
        .sort_unstable_by(|a, b| b.1.total_cmp(&a.1));

    let mut datagrams_sent = 0usize;
    let mut batch = QuantizedDeltaBatch {
        server_tick,
        acked_input_tick: session.last_acked_input_tick,
        deltas: Vec::new(),
    };
    let mut pkt_buf = [0u8; MAX_UNRELIABLE_BYTES + 64];

    for &(eid, _) in &scratch.candidates {
        batch
            .deltas
            .push(build_entity_delta(world, eid, wt_id, mv_id, chunk_size));
        let fits =
            encode_server_msg_into_slice(&ServerWireMsg::DeltaBatch(batch.clone()), &mut pkt_buf)
                .is_ok_and(|s| s.len() <= MAX_UNRELIABLE_BYTES);
        if fits {
            session.entity_priority.insert(eid, 0.0);
            session.entity_last_sent_tick.insert(eid, server_tick);
            continue;
        }
        let popped = batch.deltas.pop().expect("just pushed");
        if !batch.deltas.is_empty() {
            if let Ok(enc) = encode_server_msg_into_slice(
                &ServerWireMsg::DeltaBatch(batch.clone()),
                &mut pkt_buf,
            ) && enc.len() <= MAX_UNRELIABLE_BYTES
            {
                send_unreliable_delta(io, session.conn, enc, bytes_sent, last_datagram_max_bytes);
            }
            datagrams_sent += 1;
        }
        batch.deltas.clear();
        if datagrams_sent >= max_datagrams {
            break;
        }
        batch.deltas.push(popped);
        if encode_server_msg_into_slice(&ServerWireMsg::DeltaBatch(batch.clone()), &mut pkt_buf)
            .is_ok_and(|s| s.len() <= MAX_UNRELIABLE_BYTES)
        {
            session.entity_priority.insert(eid, 0.0);
            session.entity_last_sent_tick.insert(eid, server_tick);
        } else {
            batch.deltas.clear();
        }
    }

    if datagrams_sent < max_datagrams
        && (!batch.deltas.is_empty() || datagrams_sent == 0)
        && let Ok(enc) =
            encode_server_msg_into_slice(&ServerWireMsg::DeltaBatch(batch), &mut pkt_buf)
        && enc.len() <= MAX_UNRELIABLE_BYTES
    {
        send_unreliable_delta(io, session.conn, enc, bytes_sent, last_datagram_max_bytes);
    }
}

pub(crate) fn queue_or_send_reliable(
    io: &mut dyn ServerIo,
    session: &mut ClientSession,
    lane: Lane,
    bytes: Vec<u8>,
    bytes_sent: &mut FxHashMap<ConnectionId, u64>,
) {
    if session.pending_reliable.is_empty() {
        match io.send(session.conn, Delivery::Reliable(lane), &bytes) {
            Ok(()) => {
                *bytes_sent.entry(session.conn).or_insert(0) += bytes.len() as u64;
                return;
            }
            Err(SendError::WouldBlock) => {}
            Err(_) => return,
        }
    }
    session.pending_reliable.push_back((lane, bytes));
}

fn send_unreliable_delta(
    io: &mut dyn ServerIo,
    conn: ConnectionId,
    encoded: &[u8],
    bytes_sent: &mut FxHashMap<ConnectionId, u64>,
    last_datagram_max_bytes: &mut usize,
) {
    debug_assert!(encoded.len() <= MAX_UNRELIABLE_BYTES);
    if io
        .send(conn, Delivery::Unreliable(LANE_WORLD_STATE), encoded)
        .is_ok()
    {
        *bytes_sent.entry(conn).or_insert(0) += encoded.len() as u64;
        *last_datagram_max_bytes = (*last_datagram_max_bytes).max(encoded.len());
    }
}

fn build_aoi_spawn(world: &World, entity: EntityId) -> Option<AoiEntitySpawn> {
    let slot = world.entities().get(entity)?;
    let name = if slot.name == SymbolId::EMPTY {
        None
    } else {
        world.arena().resolve_symbol(slot.name).map(str::to_string)
    };
    let arch = &world.archetypes().archetypes[slot.archetype_id as usize];
    let page = &arch.pages[slot.page_idx as usize];
    let mut components = Vec::new();
    for (col_idx, col) in arch.layout.columns.iter().enumerate() {
        let schema = world.components().schema(col.component);
        if !schema.flags.contains(ComponentFlags::REPLICATED) {
            continue;
        }
        let cell = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
        components.push((schema.slug_hash, cell.to_vec()));
    }
    Some(AoiEntitySpawn {
        entity,
        parent: slot.parent,
        flags: slot.flags,
        name,
        lineage: slot.lineage,
        components,
    })
}

fn build_entity_delta(
    world: &World,
    entity: EntityId,
    wt_id: Option<ComponentId>,
    mv_id: Option<ComponentId>,
    chunk_size: f32,
) -> QuantizedEntityDelta {
    let mut transform = None;
    let mut mover = None;
    let mut extra_components = Vec::new();
    if let Some(slot) = world.entities().get(entity) {
        let arch = &world.archetypes().archetypes[slot.archetype_id as usize];
        let page = &arch.pages[slot.page_idx as usize];
        for (col_idx, col) in arch.layout.columns.iter().enumerate() {
            let schema = world.components().schema(col.component);
            if !schema.flags.contains(ComponentFlags::REPLICATED) {
                continue;
            }
            let cell = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
            if Some(col.component) == wt_id {
                let wt = WorldTransform3d::read_component_bytes(cell);
                transform = Some(QuantizedTransform3d::quantize(&wt, chunk_size));
            } else if Some(col.component) == mv_id {
                let mv = Mover3d::read_component_bytes(cell);
                mover = Some(QuantizedMover3d::quantize(&mv));
            } else {
                extra_components.push((schema.slug_hash, cell.to_vec()));
            }
        }
    }
    QuantizedEntityDelta {
        entity,
        transform,
        mover,
        extra_components,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_prediction::ClientReplicationState;
    use crate::{NetClientConfig, SimRunner};
    use mycelium_api::{BonePose3d, EmptySpatialNavBackend, LineageId, SimRole};

    #[test]
    fn same_tick_batches_deliver_distinct_bone_poses_once() {
        let mut server = World::new(1, 60, SimRole::Server);
        let mut client = World::new(1, 60, SimRole::Client);
        let config = NetClientConfig::default();
        let mut rep = ClientReplicationState::new(config.correction_fade);
        let mut sim = SimRunner::new(60.0);
        let backend = EmptySpatialNavBackend::default();

        let [mut a, b] = [0.5, 1.0].map(|weight| {
            let entity = server
                .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
                .unwrap();
            rep.apply_aoi_enter(
                vec![build_aoi_spawn(&server, entity).unwrap()],
                &mut client,
                &config,
            );
            let pose = BonePose3d {
                weight,
                translation_node: 0,
                translation: glam::Vec3::Y * weight,
                ..Default::default()
            };
            server.insert_component(entity, pose).unwrap();
            QuantizedDeltaBatch {
                server_tick: 10,
                acked_input_tick: 0,
                deltas: vec![build_entity_delta(&server, entity, None, None, 32.0)],
            }
        });
        let mut deliver = |batch, world: &mut World| {
            rep.apply_delta_batch(batch, &mut sim, world, &backend, &backend, &config)
        };
        deliver(a.clone(), &mut client);
        deliver(b.clone(), &mut client);
        assert_eq!(
            client.replicated_state_digest(),
            server.replicated_state_digest()
        );

        // Replaying B both before and after the next tick must leave its new pose alone.
        let entity = b.deltas[0].entity;
        client
            .insert_component(entity, BonePose3d::default())
            .unwrap();
        let before = client.replicated_state_digest();
        assert!(!deliver(b.clone(), &mut client));
        a.server_tick += 1;
        assert!(deliver(a.clone(), &mut client));
        assert!(!deliver(b, &mut client));
        assert_eq!(client.replicated_state_digest(), before);

        // The next complete snapshot drops both overrides, including the
        // locally owned avatar, which uses a separate reconciliation path.
        rep.avatar_entity = Some(entity);
        let pose = crate::interpolation::resolve_component_id::<BonePose3d>(&server).unwrap();
        a.server_tick += 1;
        a.deltas = [entity, a.deltas[0].entity]
            .map(|id| {
                assert!(server.remove_raw(id, pose));
                build_entity_delta(&server, id, None, None, 32.)
            })
            .into();
        rep.apply_delta_batch(a, &mut sim, &mut client, &backend, &backend, &config);
        assert_eq!(
            client.replicated_state_digest(),
            server.replicated_state_digest()
        );
    }
}
