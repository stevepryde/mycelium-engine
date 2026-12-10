//! Authoritative chunk-AOI server, handshake validator, and `InputQueue` driver
//! (`NET-3`, `NET-4`, `NET-5`, `NET-7`, `NET-8`).

use glam::Vec3;
use mycelium_api::{
    Mover3d, NavQueryBackend, PlaySoundEvent, SpatialQueryBackend, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use rustc_hash::FxHashMap;
use sgl_core::prediction::{InputQueue, QueueFull, TickInput};
use sgl_net::{ConnectionId, Delivery, SendError, ServerEvent, ServerIo};

use crate::interpolation::resolve_component_id;
use crate::net_aoi::{
    AoiScratch, AoiSpatialIndex, ClientSession, DeltaPackConfig, diff_and_send_aoi,
    pack_and_send_deltas, queue_or_send_reliable,
};
use crate::net_wire::{
    ClientHello, ClientWireMsg, LANE_BULK, LANE_CONTROL, LANE_WORLD_STATE,
    MYCELIUM_NET_PROTOCOL_VERSION, ServerRefused, ServerWelcome, ServerWireMsg, decode_client_msg,
    encode_server_msg,
};
use crate::runner::SimRunner;

/// Configuration for [`NetServer`].
#[derive(Clone, Debug)]
pub struct NetServerConfig {
    pub net_aoi_radius: i32,
    pub max_datagrams_per_client_per_tick: usize,
    pub content_manifest_hash: [u8; 32],
    pub input_queue_capacity: usize,
    pub default_spawn_chunk: ChunkCoord,
    pub default_spawn_local: Vec3,
}

impl Default for NetServerConfig {
    fn default() -> Self {
        Self {
            net_aoi_radius: 2,
            max_datagrams_per_client_per_tick: 2,
            content_manifest_hash: [0u8; 32],
            input_queue_capacity: 128,
            default_spawn_chunk: ChunkCoord::ZERO,
            default_spawn_local: Vec3::new(16.0, 1.0, 16.0),
        }
    }
}

/// Runtime telemetry counters exposed by [`NetServer`].
#[derive(Clone, Debug, Default)]
pub struct NetServerTelemetry {
    pub bytes_sent_per_client: FxHashMap<ConnectionId, u64>,
    pub last_datagram_max_bytes: usize,
    pub connected_players: usize,
    pub rejected_invalid_packets: u64,
    pub refused_handshakes: u64,
    pub total_aoi_enters: u64,
    pub total_aoi_exits: u64,
}

type AvatarSpawner = Box<dyn FnMut(&mut World, u32, &str) -> EntityId>;

/// Authoritative chunk-AOI multiplayer server (`NET-3`, `NET-4`, `NET-5`, `NET-7`, `NET-8`).
pub struct NetServer {
    io: Box<dyn ServerIo>,
    config: NetServerConfig,
    sessions: FxHashMap<ConnectionId, ClientSession>,
    session_order: Vec<ConnectionId>,
    next_player_id: u32,
    avatar_spawner: Option<AvatarSpawner>,
    spatial_index: AoiSpatialIndex,
    aoi_scratch: AoiScratch,
    last_sound_seq: u64,
    sound_scratch: Vec<PlaySoundEvent>,
    client_sound_scratch: Vec<PlaySoundEvent>,
    telemetry: NetServerTelemetry,
}

impl NetServer {
    #[must_use]
    pub fn new(io: Box<dyn ServerIo>, config: NetServerConfig) -> Self {
        Self {
            io,
            config,
            sessions: FxHashMap::default(),
            session_order: Vec::new(),
            next_player_id: 1,
            avatar_spawner: None,
            spatial_index: AoiSpatialIndex::default(),
            aoi_scratch: AoiScratch::default(),
            last_sound_seq: 0,
            sound_scratch: Vec::new(),
            client_sound_scratch: Vec::new(),
            telemetry: NetServerTelemetry::default(),
        }
    }

    pub fn set_avatar_spawner(
        &mut self,
        spawner: impl FnMut(&mut World, u32, &str) -> EntityId + 'static,
    ) {
        self.avatar_spawner = Some(Box::new(spawner));
    }

    #[must_use]
    pub fn telemetry(&self) -> &NetServerTelemetry {
        &self.telemetry
    }

    #[must_use]
    pub fn io(&self) -> &dyn ServerIo {
        &*self.io
    }

    pub fn io_mut(&mut self) -> &mut dyn ServerIo {
        &mut *self.io
    }

    #[must_use]
    pub fn avatar_for_connection(&self, conn: ConnectionId) -> Option<EntityId> {
        self.sessions.get(&conn).and_then(|s| s.avatar_entity)
    }

    #[must_use]
    pub fn player_for_connection(&self, conn: ConnectionId) -> Option<u32> {
        self.sessions
            .get(&conn)
            .filter(|s| s.joined)
            .map(|s| s.player_id)
    }

    /// Append the avatar [`EntityId`] of every joined client session to `out`.
    pub fn collect_player_avatars(&self, out: &mut Vec<EntityId>) {
        for &conn in &self.session_order {
            if let Some(sess) = self.sessions.get(&conn)
                && sess.joined
                && let Some(avatar) = sess.avatar_entity
            {
                out.push(avatar);
            }
        }
    }

    /// Execute one authoritative server tick: poll transport, validate inputs/intents, step simulation,
    /// update per-client chunk AOIs, pack priority-ordered delta datagrams, and flush transport.
    pub fn step_tick(
        &mut self,
        now_ms: u64,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) {
        self.poll_network(now_ms, world, spatial.chunk_size());
        self.apply_queued_inputs(world);
        sim.step_tick(world, spatial, nav, false);

        let chunk_size = spatial.chunk_size();
        self.spatial_index.rebuild(world);
        self.replicate_all_clients(world, chunk_size);
        self.replicate_sound_events(world);
        self.flush_reliable_queues();
        self.io.flush(now_ms);
        self.telemetry.connected_players = self.sessions.values().filter(|s| s.joined).count();
    }

    fn replicate_sound_events(&mut self, world: &World) {
        self.sound_scratch.clear();
        self.last_sound_seq = world.read_sounds_since(self.last_sound_seq, |ev| {
            if ev.replicated && !ev.clip.is_none() {
                self.sound_scratch.push(ev);
            }
        });
        if self.sound_scratch.is_empty() {
            return;
        }
        let radius = self.config.net_aoi_radius.max(0);
        for &conn in &self.session_order {
            let Some(session) = self.sessions.get_mut(&conn) else {
                continue;
            };
            if !session.joined {
                continue;
            }
            self.client_sound_scratch.clear();
            for &ev in &self.sound_scratch {
                if ev.spatial && ev.range.is_nan() {
                    continue;
                }
                let in_aoi = !ev.spatial
                    || ev.range <= 0.0
                    || !ev.range.is_finite()
                    || (ev.chunk.to_ivec3() - session.anchor_chunk.to_ivec3())
                        .abs()
                        .max_element()
                        <= radius;
                if in_aoi {
                    self.client_sound_scratch.push(ev);
                }
            }
            if !self.client_sound_scratch.is_empty()
                && let Ok(bytes) = encode_server_msg(&ServerWireMsg::SoundEvents(
                    self.client_sound_scratch.clone(),
                ))
            {
                queue_or_send_reliable(
                    &mut *self.io,
                    session,
                    LANE_WORLD_STATE,
                    bytes,
                    &mut self.telemetry.bytes_sent_per_client,
                );
            }
        }
    }

    /// Broadcast a dynamic chunk/region delta on `Reliable(LANE_BULK)` to every joined client
    /// whose chunk AOI currently covers `chunk` (`NET-8`).
    pub fn broadcast_bulk_chunk_delta(
        &mut self,
        chunk: ChunkCoord,
        revision: u64,
        payload: Vec<u8>,
    ) {
        let msg = ServerWireMsg::BulkChunkDelta {
            chunk,
            revision,
            payload,
        };
        let Ok(bytes) = encode_server_msg(&msg) else {
            return;
        };
        let radius = self.config.net_aoi_radius.max(0);
        for &conn in &self.session_order {
            let Some(session) = self.sessions.get_mut(&conn) else {
                continue;
            };
            if !session.joined {
                continue;
            }
            let d = (chunk.to_ivec3() - session.anchor_chunk.to_ivec3()).abs();
            if d.x <= radius && d.y <= radius && d.z <= radius {
                queue_or_send_reliable(
                    &mut *self.io,
                    session,
                    LANE_BULK,
                    bytes.clone(),
                    &mut self.telemetry.bytes_sent_per_client,
                );
            }
        }
    }

    fn poll_network(&mut self, now_ms: u64, world: &mut World, chunk_size: f32) {
        for event in self.io.poll(now_ms) {
            match event {
                ServerEvent::Connected { conn } => {
                    if !self.sessions.contains_key(&conn) {
                        self.sessions.insert(
                            conn,
                            ClientSession::new_pending(
                                conn,
                                self.config.input_queue_capacity,
                                world.tick() + 1,
                            ),
                        );
                        self.session_order.push(conn);
                    }
                }
                ServerEvent::Message { conn, payload, .. } => {
                    self.handle_client_message(conn, &payload, world, chunk_size);
                }
                ServerEvent::Disconnected { conn, .. } => {
                    if let Some(session) = self.sessions.remove(&conn) {
                        self.session_order.retain(|&c| c != conn);
                        if let Some(avatar) = session.avatar_entity {
                            world.despawn_immediate(avatar);
                        }
                        if session.joined {
                            sync_world_players(world, &self.sessions);
                        }
                    }
                }
            }
        }
    }

    fn handle_client_message(
        &mut self,
        conn: ConnectionId,
        payload: &[u8],
        world: &mut World,
        chunk_size: f32,
    ) {
        let Ok(msg) = decode_client_msg(payload) else {
            self.telemetry.rejected_invalid_packets += 1;
            return;
        };
        let Some(session) = self.sessions.get_mut(&conn) else {
            self.telemetry.rejected_invalid_packets += 1;
            return;
        };
        if !session.joined {
            if let ClientWireMsg::Hello(hello) = msg {
                self.handle_hello(conn, hello, world, chunk_size);
            } else {
                self.telemetry.rejected_invalid_packets += 1;
            }
            return;
        }

        match msg {
            ClientWireMsg::Hello(hello) => {
                let server_digest = world.replication_schema_digest();
                if hello.protocol_version != MYCELIUM_NET_PROTOCOL_VERSION
                    || hello.content_manifest_hash != self.config.content_manifest_hash
                    || hello.schema_digest != server_digest
                {
                    self.send_refused(conn, "protocol or schema mismatch".into(), server_digest);
                }
            }
            ClientWireMsg::Inputs(frames) => {
                for frame in frames {
                    if let Err(QueueFull {
                        tick,
                        next_tick,
                        capacity,
                    }) = session.input_queue.push(frame.tick, frame)
                    {
                        let max_lead = (capacity as u64).saturating_mul(4);
                        if tick > next_tick && tick - next_tick <= max_lead {
                            session
                                .input_queue
                                .skip_to(tick.saturating_sub((capacity as u64) / 2));
                        } else {
                            self.telemetry.rejected_invalid_packets += 1;
                        }
                    }
                }
            }
            ClientWireMsg::Intent {
                slug_hash, payload, ..
            } => {
                if world
                    .push_validated_client_intent(session.player_id, slug_hash, &payload)
                    .is_err()
                {
                    self.telemetry.rejected_invalid_packets += 1;
                }
            }
            ClientWireMsg::ClientAck {
                baseline_tick,
                anchor_chunk,
            } => {
                session.acked_baseline_tick = session.acked_baseline_tick.max(baseline_tick);
                if session.avatar_entity.is_none() {
                    session.anchor_chunk = anchor_chunk;
                }
            }
        }
    }

    fn send_refused(&mut self, conn: ConnectionId, reason: String, server_digest: [u8; 32]) {
        self.telemetry.refused_handshakes += 1;
        let refused = ServerWireMsg::Refused(ServerRefused {
            reason,
            server_protocol_version: MYCELIUM_NET_PROTOCOL_VERSION,
            server_schema_digest: server_digest,
            server_content_manifest_hash: self.config.content_manifest_hash,
        });
        if let Ok(bytes) = encode_server_msg(&refused)
            && let Some(session) = self.sessions.get_mut(&conn)
        {
            queue_or_send_reliable(
                &mut *self.io,
                session,
                LANE_CONTROL,
                bytes,
                &mut self.telemetry.bytes_sent_per_client,
            );
        }
    }

    fn handle_hello(
        &mut self,
        conn: ConnectionId,
        hello: ClientHello,
        world: &mut World,
        chunk_size: f32,
    ) {
        let server_digest = world.replication_schema_digest();
        let mismatch_reason = if hello.protocol_version != MYCELIUM_NET_PROTOCOL_VERSION {
            Some(format!(
                "protocol version mismatch: server={}, client={}",
                MYCELIUM_NET_PROTOCOL_VERSION, hello.protocol_version
            ))
        } else if hello.content_manifest_hash != self.config.content_manifest_hash {
            Some("content manifest hash mismatch".into())
        } else if hello.schema_digest != server_digest {
            Some("replication schema digest mismatch".into())
        } else {
            None
        };
        if let Some(reason) = mismatch_reason {
            self.send_refused(conn, reason, server_digest);
            return;
        }

        let player_id = self.next_player_id;
        self.next_player_id = self.next_player_id.saturating_add(1);
        let spawn_chunk = self.config.default_spawn_chunk;
        let spawn_local = self.config.default_spawn_local;
        let avatar_entity = if let Some(spawner) = self.avatar_spawner.as_mut() {
            spawner(world, player_id, &hello.player_name)
        } else {
            default_spawn_avatar(world, &hello.player_name, spawn_chunk, spawn_local)
        };
        let avatar_chunk = world
            .get_component::<WorldTransform3d>(avatar_entity)
            .map_or(spawn_chunk, |wt| wt.chunk);

        if let Some(session) = self.sessions.get_mut(&conn) {
            session.joined = true;
            session.player_id = player_id;
            session.avatar_entity = Some(avatar_entity);
            session.anchor_chunk = avatar_chunk;
            session.input_queue =
                InputQueue::new(world.tick() + 1, self.config.input_queue_capacity.max(1));
            session.last_acked_input_tick = world.tick();

            let welcome = ServerWireMsg::Welcome(ServerWelcome {
                protocol_version: MYCELIUM_NET_PROTOCOL_VERSION,
                player_id,
                avatar_entity,
                server_tick: world.tick(),
                tick_hz: world.tick_hz(),
                chunk_size,
                schema_digest: server_digest,
            });
            if let Ok(bytes) = encode_server_msg(&welcome) {
                queue_or_send_reliable(
                    &mut *self.io,
                    session,
                    LANE_CONTROL,
                    bytes,
                    &mut self.telemetry.bytes_sent_per_client,
                );
            }
        }
        sync_world_players(world, &self.sessions);
    }

    fn apply_queued_inputs(&mut self, world: &mut World) {
        for &conn in &self.session_order {
            let Some(session) = self.sessions.get_mut(&conn) else {
                continue;
            };
            if !session.joined {
                continue;
            }
            let (tick, tick_input) = session.input_queue.take();
            session.last_acked_input_tick = tick;
            if let TickInput::Received(frame) | TickInput::Repeated(frame) = tick_input {
                frame.apply_to_world(world, session.player_id);
            }
        }
    }

    fn replicate_all_clients(&mut self, world: &World, chunk_size: f32) {
        let server_tick = world.tick();
        let wt_id = resolve_component_id::<WorldTransform3d>(world);
        let mv_id = resolve_component_id::<Mover3d>(world);
        let radius = self.config.net_aoi_radius.max(0);
        let max_datagrams = self.config.max_datagrams_per_client_per_tick.max(1);

        for idx in 0..self.session_order.len() {
            let conn = self.session_order[idx];
            let Some(session) = self.sessions.get_mut(&conn) else {
                continue;
            };
            if !session.joined {
                continue;
            }
            if let Some(avatar) = session.avatar_entity
                && let Some(wt) = world.get_component::<WorldTransform3d>(avatar)
            {
                session.anchor_chunk = wt.chunk;
            }
            self.spatial_index.collect_interest(
                session.anchor_chunk,
                radius,
                session.avatar_entity,
                world,
                &mut self.aoi_scratch,
            );
            diff_and_send_aoi(
                world,
                session,
                &mut *self.io,
                &mut self.aoi_scratch,
                server_tick,
                &mut self.telemetry,
            );
            pack_and_send_deltas(
                world,
                session,
                &mut *self.io,
                &self.spatial_index,
                &mut self.aoi_scratch,
                DeltaPackConfig {
                    server_tick,
                    wt_id,
                    mv_id,
                    chunk_size,
                    max_datagrams,
                },
                &mut self.telemetry,
            );
        }
    }

    fn flush_reliable_queues(&mut self) {
        for &conn in &self.session_order {
            let Some(session) = self.sessions.get_mut(&conn) else {
                continue;
            };
            while let Some((lane, payload)) = session.pending_reliable.front() {
                match self.io.send(conn, Delivery::Reliable(*lane), payload) {
                    Ok(()) => {
                        *self
                            .telemetry
                            .bytes_sent_per_client
                            .entry(conn)
                            .or_insert(0) += payload.len() as u64;
                        session.pending_reliable.pop_front();
                    }
                    Err(SendError::WouldBlock) => break,
                    Err(_) => {
                        session.pending_reliable.clear();
                        break;
                    }
                }
            }
        }
    }
}

fn sync_world_players(world: &mut World, sessions: &FxHashMap<ConnectionId, ClientSession>) {
    let mut players: Vec<u32> = sessions
        .values()
        .filter(|s| s.joined)
        .map(|s| s.player_id)
        .collect();
    players.sort_unstable();
    world.set_players(&players);
}

fn default_spawn_avatar(
    world: &mut World,
    player_name: &str,
    chunk: ChunkCoord,
    local_position: Vec3,
) -> EntityId {
    let name_opt = (!player_name.is_empty()).then_some(player_name);
    let entity = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            name_opt,
            LineageId::DYNAMIC,
        )
        .expect("server avatar spawn must succeed");
    let _ = world.insert_component(
        entity,
        WorldTransform3d {
            chunk,
            local_position,
            ..Default::default()
        },
    );
    let _ = world.insert_component(entity, Mover3d::default());
    entity
}
