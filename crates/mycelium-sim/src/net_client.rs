//! Client-side `Predictor` reconciliation, `Correction` smoothing, `SnapshotBuffer` remote
//! interpolation, and `dev_auto_rejoin` hot-reload skew recovery (`NET-3`..`NET-6`, `NET-10`).

use std::collections::VecDeque;
use std::time::Duration;

use glam::Vec3;
use mycelium_api::{
    ClientIntent, NavQueryBackend, SpatialQueryBackend, WorldHost, WorldTransform3d,
};
use mycelium_ecs::{RawClientIntent, World};
use mycelium_schema::{ChunkCoord, EntityId};
use sgl_core::prediction::{PredictError, Predictor, SnapshotBuffer};
use sgl_net::{ClientEvent, ClientIo, Delivery, DisconnectReason, MAX_UNRELIABLE_BYTES, SendError};

use crate::net_prediction::ClientReplicationState;
pub use crate::net_prediction::{
    BulkChunkDelta, NetClientConfig, NetClientState, PredictedAvatarState, RemoteEntityPose,
};
use crate::net_wire::{
    ClientHello, ClientWireMsg, LANE_CONTROL, MYCELIUM_NET_PROTOCOL_VERSION, NetInputFrame,
    ServerWelcome, ServerWireMsg, decode_server_msg, encode_client_msg,
    encode_client_msg_into_slice,
};
use crate::runner::SimRunner;

const MAX_REDUNDANT_INPUT_TAIL: usize = 16;

/// Multiplayer client driving local `Predictor` + `Correction` and remote `SnapshotBuffer` (`NET-3`..`NET-6`, `NET-10`).
pub struct NetClient {
    io: Box<dyn ClientIo>,
    config: NetClientConfig,
    state: NetClientState,
    hello_sent_ms: Option<u64>,
    last_refused_digest: [u8; 32],
    next_schema_retry_ms: u64,
    rep: ClientReplicationState,
    bulk_inbox: Vec<BulkChunkDelta>,
    pending_reliable: VecDeque<Vec<u8>>,
    outbound_intents_scratch: Vec<RawClientIntent>,
}

impl NetClient {
    #[must_use]
    pub fn new(io: Box<dyn ClientIo>, config: NetClientConfig) -> Self {
        let rep = ClientReplicationState::new(config.correction_fade);
        Self {
            io,
            config,
            state: NetClientState::Connecting,
            hello_sent_ms: None,
            last_refused_digest: [0u8; 32],
            next_schema_retry_ms: 0,
            rep,
            bulk_inbox: Vec::new(),
            pending_reliable: VecDeque::new(),
            outbound_intents_scratch: Vec::new(),
        }
    }

    #[must_use]
    pub fn state(&self) -> &NetClientState {
        &self.state
    }

    #[must_use]
    pub fn is_joined(&self) -> bool {
        matches!(self.state, NetClientState::Joined)
    }

    #[must_use]
    pub fn player_id(&self) -> Option<u32> {
        self.rep.player_id
    }

    #[must_use]
    pub fn avatar_entity(&self) -> Option<EntityId> {
        self.rep.avatar_entity
    }

    #[must_use]
    pub fn visual_correction_offset(&self) -> Vec3 {
        self.rep.correction.offset()
    }

    #[must_use]
    pub fn predictor_corrections(&self) -> u64 {
        self.rep
            .predictor
            .as_ref()
            .map_or(0, Predictor::corrections)
    }

    #[must_use]
    pub fn last_server_tick(&self) -> u64 {
        self.rep.last_server_tick
    }

    #[must_use]
    pub fn remote_buffer(&self, entity: EntityId) -> Option<&SnapshotBuffer<RemoteEntityPose>> {
        self.rep.remote_buffers.get(&entity)
    }

    pub fn drain_bulk_chunk_deltas(&mut self) -> Vec<BulkChunkDelta> {
        std::mem::take(&mut self.bulk_inbox)
    }

    /// Queue a typed `#[derive(ClientIntent)]` RPC directly for transmission on `Reliable(LANE_CONTROL)`.
    pub fn send_intent<I: ClientIntent>(&mut self, tick: u64, intent: I) {
        let mut payload = vec![0u8; core::mem::size_of::<I>()];
        intent.write_intent_bytes(&mut payload);
        self.queue_raw_intent(tick, I::SCHEMA.slug_hash, payload);
    }

    /// Queue a raw client intent payload for transmission on `Reliable(LANE_CONTROL)`.
    pub fn queue_raw_intent(&mut self, tick: u64, slug_hash: u64, payload: Vec<u8>) {
        if let Ok(bytes) = encode_client_msg(&ClientWireMsg::Intent {
            tick,
            slug_hash,
            payload,
        }) {
            self.queue_or_send_reliable(bytes);
        }
    }

    /// Poll inbound handshake/AOI packets and flush outbound control frames without advancing
    /// gameplay prediction ticks (used during startup shader compilation loading gates).
    pub fn poll_handshake_and_flush(
        &mut self,
        now_ms: u64,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) {
        let _ = self.poll_network(now_ms, sim, world, spatial, nav);
        self.maybe_retry_schema_sync(now_ms, world);
        if self.is_joined() {
            self.send_redundant_inputs_and_ack(world);
        }
        self.flush_reliable_queue();
        self.io.flush(now_ms);
    }

    /// Poll server events, reconcile local prediction, step the client world (`Predicted` +
    /// `Presentation`), interpolate remote entities, and transmit redundant inputs & intents.
    pub fn step_tick(
        &mut self,
        now_ms: u64,
        mut local_input: NetInputFrame,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) {
        let received_delta = self.poll_network(now_ms, sim, world, spatial, nav);
        self.maybe_retry_schema_sync(now_ms, world);

        let dt = WorldHost::fixed_dt(world);
        self.rep
            .correction
            .advance(Duration::from_secs_f32(dt.max(1e-5)));

        if self.is_joined() {
            if received_delta {
                self.rep.estimated_server_tick = self.rep.last_server_tick;
            } else {
                self.rep.estimated_server_tick = self
                    .rep
                    .estimated_server_tick
                    .saturating_add(1)
                    .min(self.rep.last_server_tick + self.config.max_extrapolate_ticks);
            }

            if let (Some(player_id), Some(avatar), Some(mut predictor)) = (
                self.rep.player_id,
                self.rep.avatar_entity,
                self.rep.predictor.take(),
            ) && world.entities().is_alive(avatar)
            {
                local_input.tick = predictor.next_tick();
                world.set_prediction_step(false);
                world.set_suppress_intent_outbound(false);
                let cs = self.rep.chunk_size;
                let res = predictor.predict(local_input.clone(), |state, _tick, input| {
                    state.apply_to_world(world, avatar);
                    input.apply_to_world(world, player_id);
                    sim.step_tick(world, spatial, nav, false);
                    *state = PredictedAvatarState::capture(world, avatar, cs);
                });
                if let Err(PredictError::HistoryFull { .. }) = res {
                    let current = predictor.state().clone();
                    predictor.reset(current, self.rep.last_server_tick + 1);
                    local_input.tick = predictor.next_tick();
                    let _ = predictor.predict(local_input, |state, _tick, input| {
                        state.apply_to_world(world, avatar);
                        input.apply_to_world(world, player_id);
                        sim.step_tick(world, spatial, nav, false);
                        *state = PredictedAvatarState::capture(world, avatar, cs);
                    });
                }
                self.rep.predictor = Some(predictor);
            } else {
                world.set_prediction_step(false);
                sim.step_tick(world, spatial, nav, false);
            }

            self.rep.sample_remote_entities(world, dt);
            self.send_outbound_intents(world);
            self.send_redundant_inputs_and_ack(world);
        }

        self.flush_reliable_queue();
        self.io.flush(now_ms);
    }

    fn poll_network(
        &mut self,
        now_ms: u64,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) -> bool {
        let mut spawns = Vec::new();
        let mut deltas = Vec::new();
        let mut exits = Vec::new();
        let mut sounds = Vec::new();

        for event in self.io.poll(now_ms) {
            match event {
                ClientEvent::Connected => self.send_hello(now_ms, world),
                ClientEvent::Reconnecting { .. } => self.state = NetClientState::Connecting,
                ClientEvent::Denied { .. } => {
                    self.state = NetClientState::Disconnected {
                        reason: DisconnectReason::Peer,
                    };
                }
                ClientEvent::Disconnected { reason } => {
                    self.state = NetClientState::Disconnected { reason };
                }
                ClientEvent::Message { payload, .. } => {
                    let Ok(msg) = decode_server_msg(&payload) else {
                        continue;
                    };
                    match msg {
                        ServerWireMsg::Welcome(w) => self.handle_welcome(now_ms, w, world),
                        ServerWireMsg::Refused(r) => {
                            if self.config.dev_auto_rejoin {
                                self.last_refused_digest = world.replication_schema_digest();
                                self.next_schema_retry_ms = now_ms.saturating_add(50);
                                self.state =
                                    NetClientState::AwaitingSchemaSync { reason: r.reason };
                            } else {
                                self.state = NetClientState::Refused { reason: r.reason };
                            }
                        }
                        ServerWireMsg::AoiEnter(list) => spawns.extend(list),
                        ServerWireMsg::DeltaBatch(batch) => deltas.push(batch),
                        ServerWireMsg::AoiExit(list) => exits.extend(list),
                        ServerWireMsg::BulkChunkDelta {
                            chunk,
                            revision,
                            payload,
                        } => self.bulk_inbox.push(BulkChunkDelta {
                            chunk,
                            revision,
                            payload,
                        }),
                        ServerWireMsg::SoundEvents(list) => sounds.extend(list),
                    }
                }
            }
        }

        if !spawns.is_empty() {
            self.rep.apply_aoi_enter(spawns, world, &self.config);
        }
        let mut applied_delta = false;
        if !deltas.is_empty() {
            deltas.sort_unstable_by_key(|b| b.server_tick);
            for batch in deltas {
                applied_delta |=
                    self.rep
                        .apply_delta_batch(batch, sim, world, spatial, nav, &self.config);
            }
        }
        if !exits.is_empty() {
            self.rep.apply_aoi_exit(&exits, world);
        }
        // Push server-authoritative sound cues *after* delta reconciliation so `reconcile_avatar`'s
        // `restore_snapshot` cannot overwrite newly arrived network audio events.
        for ev in sounds {
            world.push_replicated_sound(ev);
        }
        applied_delta
    }

    fn send_hello(&mut self, now_ms: u64, world: &World) {
        let hello = ClientWireMsg::Hello(ClientHello {
            protocol_version: MYCELIUM_NET_PROTOCOL_VERSION,
            content_manifest_hash: self.config.content_manifest_hash,
            schema_digest: world.replication_schema_digest(),
            player_name: self.config.player_name.clone(),
        });
        if let Ok(bytes) = encode_client_msg(&hello) {
            self.hello_sent_ms = Some(now_ms);
            self.state = NetClientState::Handshaking;
            self.queue_or_send_reliable(bytes);
        }
    }

    fn maybe_retry_schema_sync(&mut self, now_ms: u64, world: &World) {
        if let NetClientState::AwaitingSchemaSync { .. } = self.state {
            let current_digest = world.replication_schema_digest();
            if current_digest != self.last_refused_digest || now_ms >= self.next_schema_retry_ms {
                self.send_hello(now_ms, world);
            }
        }
    }

    fn handle_welcome(&mut self, now_ms: u64, welcome: ServerWelcome, world: &mut World) {
        self.rep.player_id = Some(welcome.player_id);
        self.rep.avatar_entity = Some(welcome.avatar_entity);
        self.rep.chunk_size = welcome.chunk_size;
        self.rep.server_tick_hz = welcome.tick_hz.max(1);
        self.rep.last_server_tick = welcome.server_tick;
        self.rep.estimated_server_tick = welcome.server_tick;
        self.rep.last_delta_server_tick = 0;
        self.rep.received_delta_entities.clear();
        self.rep.has_reconciled = false;
        self.rep.predictor = None;
        self.rep.last_server_avatar_state = None;

        let measured_rtt = now_ms
            .saturating_sub(self.hello_sent_ms.unwrap_or(now_ms))
            .max(u64::from(self.io.rtt().srtt_ms));
        let lead_ticks = if measured_rtt == 0 {
            0
        } else {
            ((measured_rtt as f64 * f64::from(self.rep.server_tick_hz)) / 1000.0).ceil() as u64 + 2
        };
        self.rep.initial_next_tick = welcome.server_tick + 1 + lead_ticks;
        world.remap_local_player(0, welcome.player_id);
        world.set_players(&[welcome.player_id]);
        self.rep.last_acked_aim = (0.0, 0.0);
        self.state = NetClientState::Joined;
    }

    fn send_outbound_intents(&mut self, world: &mut World) {
        self.outbound_intents_scratch.clear();
        world.drain_outbound_intents(&mut self.outbound_intents_scratch);
        let tick = world.tick();
        for intent in self.outbound_intents_scratch.drain(..) {
            if let Ok(bytes) = encode_client_msg(&ClientWireMsg::Intent {
                tick,
                slug_hash: intent.slug_hash,
                payload: intent.payload,
            }) {
                self.pending_reliable.push_back(bytes);
            }
        }
    }

    fn send_redundant_inputs_and_ack(&mut self, world: &World) {
        let mut buf = [0u8; MAX_UNRELIABLE_BYTES + 64];
        if let Some(predictor) = &self.rep.predictor {
            let total = predictor.pending().len();
            if total > 0 {
                let skip = total.saturating_sub(MAX_REDUNDANT_INPUT_TAIL);
                let mut frames: Vec<NetInputFrame> = predictor
                    .pending()
                    .skip(skip)
                    .map(|(_, f)| f.clone())
                    .collect();
                while !frames.is_empty() {
                    if let Ok(encoded) = encode_client_msg_into_slice(
                        &ClientWireMsg::Inputs(frames.clone()),
                        &mut buf,
                    ) && encoded.len() <= MAX_UNRELIABLE_BYTES
                    {
                        let _ = self.io.send(Delivery::Unreliable(LANE_CONTROL), encoded);
                        break;
                    }
                    frames.remove(0);
                }
            }
        }
        let anchor_chunk = self
            .rep
            .avatar_entity
            .and_then(|e| world.get_component::<WorldTransform3d>(e))
            .map_or(ChunkCoord::ZERO, |wt| wt.chunk);
        if let Ok(encoded) = encode_client_msg_into_slice(
            &ClientWireMsg::ClientAck {
                baseline_tick: self.rep.last_delta_server_tick,
                anchor_chunk,
            },
            &mut buf,
        ) && encoded.len() <= MAX_UNRELIABLE_BYTES
        {
            let _ = self.io.send(Delivery::Unreliable(LANE_CONTROL), encoded);
        }
    }

    fn queue_or_send_reliable(&mut self, bytes: Vec<u8>) {
        if self.pending_reliable.is_empty() {
            match self.io.send(Delivery::Reliable(LANE_CONTROL), &bytes) {
                Ok(()) => return,
                Err(SendError::WouldBlock) => {}
                Err(_) => return,
            }
        }
        self.pending_reliable.push_back(bytes);
    }

    fn flush_reliable_queue(&mut self) {
        while let Some(payload) = self.pending_reliable.front() {
            match self.io.send(Delivery::Reliable(LANE_CONTROL), payload) {
                Ok(()) => {
                    self.pending_reliable.pop_front();
                }
                Err(SendError::WouldBlock) => break,
                Err(_) => {
                    self.pending_reliable.clear();
                    break;
                }
            }
        }
    }
}
