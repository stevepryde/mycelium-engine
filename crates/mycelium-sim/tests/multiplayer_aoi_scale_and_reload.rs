//! Scale, AOI, DRR lane isolation, handshake mismatch, `dev_auto_rejoin` hot-reload skew,
//! and state-spoof packet rejection tests (`NET-3`, `NET-4`, `NET-7`, `NET-8`, `NET-10`).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

use glam::Vec3;
use mycelium_api::prelude::*;
use mycelium_api::{EmptySpatialNavBackend, LogicModuleHeader, LogicVTable};
use mycelium_ecs::World;
use mycelium_sim::{
    ClientHello, ClientWireMsg, LANE_CONTROL, MYCELIUM_NET_PROTOCOL_VERSION, NetClient,
    NetClientConfig, NetClientState, NetInputFrame, NetServer, NetServerConfig,
    QuantizedDeltaBatch, ServerWireMsg, SimRunner, decode_server_msg, encode_client_msg,
    encode_server_msg, memory_pair, simulated_udp_client, simulated_udp_server,
};
use rustc_hash::FxHashSet;
use sgl_net::udp::ClientEndpoint;
use sgl_net::udp::simulated::{SimulatedConfig, SimulatedNetwork, SimulatedTransport};
use sgl_net::{ClientEvent, ClientIo, Delivery, MAX_UNRELIABLE_BYTES};

const CHUNK_SIZE: f32 = 32.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "hot_v2_tag", replicated)]
#[repr(C)]
struct HotV2Tag {
    pub generation: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ClientIntent)]
#[client_intent(slug = "scale_control_intent")]
#[repr(C)]
struct ScaleControlIntent {
    pub tag: u32,
}

static SCALE_INTENT_HITS: AtomicUsize = AtomicUsize::new(0);

fn scale_intent_system(ctx: &mut SystemCtx<'_>) {
    ctx.read_intents::<ScaleControlIntent>(|_player, _intent| {
        SCALE_INTENT_HITS.fetch_add(1, Ordering::Relaxed);
    });
}

static SCALE_SYSTEMS: &[SystemDescriptor] =
    &[SystemDescriptor::new("scale_intent", scale_intent_system)
        .in_phase(SystemPhase::Gameplay)
        .in_domain(SystemDomain::Authority)];

static SCALE_INTENTS: &[mycelium_api::schema::SchemaDescriptor] = &[ScaleControlIntent::SCHEMA];
static V2_COMPONENTS: &[mycelium_api::ComponentBinding] =
    &[mycelium_api::ComponentBinding::of::<HotV2Tag>()];

static V1_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: SCALE_INTENTS,
    systems: SCALE_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

static V2_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: V2_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: SCALE_INTENTS,
    systems: SCALE_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

/// Lightweight simulated peer verifying wire AOI bounds & datagram sizes without cloning 64
/// full `World` slot tables when testing 50,000-entity / 64-player scale.
struct WirePeer {
    io: ClientEndpoint<SimulatedTransport>,
    joined: bool,
    anchor: ChunkCoord,
    aoi_entities: FxHashSet<EntityId>,
    max_delta_bytes: usize,
    schema_digest: [u8; 32],
    name: String,
}

impl WirePeer {
    fn step(&mut self, now_ms: u64) {
        for ev in self.io.poll(now_ms) {
            match ev {
                ClientEvent::Connected => {
                    let hello = encode_client_msg(&ClientWireMsg::Hello(ClientHello {
                        protocol_version: MYCELIUM_NET_PROTOCOL_VERSION,
                        content_manifest_hash: [0u8; 32],
                        schema_digest: self.schema_digest,
                        player_name: self.name.clone(),
                    }))
                    .unwrap();
                    let _ = self.io.send(Delivery::Reliable(LANE_CONTROL), &hello);
                }
                ClientEvent::Message { delivery, payload } => {
                    if matches!(delivery, Delivery::Unreliable(_)) {
                        self.max_delta_bytes = self.max_delta_bytes.max(payload.len());
                        assert!(
                            payload.len() <= MAX_UNRELIABLE_BYTES,
                            "unreliable packet exceeded cap: {}",
                            payload.len()
                        );
                    }
                    if let Ok(msg) = decode_server_msg(&payload) {
                        match msg {
                            ServerWireMsg::Welcome(w) => {
                                self.joined = true;
                                self.aoi_entities.insert(w.avatar_entity);
                            }
                            ServerWireMsg::AoiEnter(spawns) => {
                                for s in spawns {
                                    self.aoi_entities.insert(s.entity);
                                }
                            }
                            ServerWireMsg::AoiExit(exits) => {
                                for e in exits {
                                    self.aoi_entities.remove(&e);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if self.joined {
            let ack = encode_client_msg(&ClientWireMsg::ClientAck {
                baseline_tick: 0,
                anchor_chunk: self.anchor,
            })
            .unwrap();
            let _ = self.io.send(Delivery::Unreliable(LANE_CONTROL), &ack);
        }
        self.io.flush(now_ms);
    }
}

#[test]
fn aoi_scale_50000_entities_400_chunks_64_players_and_bulk_lane_isolation() {
    SCALE_INTENT_HITS.store(0, Ordering::Relaxed);

    let sim_cfg = SimulatedConfig {
        one_way_latency_ms: 2,
        jitter_ms: 0,
        loss_per_10k: 0,
        duplicate_per_10k: 0,
        reorder_per_10k: 0,
        reorder_extra_ms: 0,
        max_in_flight_datagrams: 65_536,
        lane_loss_per_10k: [0; sgl_net::RELIABLE_LANES],
    };
    let network = SimulatedNetwork::new(sim_cfg, 0xA01_5000).unwrap();
    let server_addr = SocketAddr::from(([127, 0, 0, 1], 33_100));
    let server_io = simulated_udp_server(&network, server_addr, 64, [3u8; 32]).unwrap();

    let mut server = NetServer::new(
        Box::new(server_io),
        NetServerConfig {
            net_aoi_radius: 2,
            max_datagrams_per_client_per_tick: 2,
            ..Default::default()
        },
    );
    server.set_avatar_spawner(|world, player_id, name| {
        let idx = (player_id - 1) as i32;
        let cx = (idx % 8) * 2 + 2;
        let cz = (idx / 8) * 2 + 2;
        let e = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some(name),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                e,
                WorldTransform3d {
                    chunk: ChunkCoord::new(cx, 0, cz),
                    local_position: Vec3::new(16.0, 1.0, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(e, Mover3d::default()).unwrap();
        e
    });

    let mut server_world = World::new(42, 60, SimRole::Server);
    server_world.apply_logic_module(&V1_VTABLE).unwrap();
    let schema_digest = server_world.replication_schema_digest();

    // Populate 50,000 entities across 400 chunks (20 x 1 x 20 = 125 entities/chunk)
    let mut far_corner_entity = None;
    let mut near_origin_entity = None;
    for cz in 0..20i32 {
        for cx in 0..20i32 {
            let chunk = ChunkCoord::new(cx, 0, cz);
            for i in 0..125u32 {
                let e = server_world
                    .spawn_immediate(None, EntityFlags::DEFAULT_STATIC, None, LineageId::DYNAMIC)
                    .unwrap();
                server_world
                    .insert_component(
                        e,
                        WorldTransform3d {
                            chunk,
                            local_position: Vec3::new(
                                (i % 16) as f32 * 1.5 + 1.0,
                                0.0,
                                (i / 16) as f32 * 1.5 + 1.0,
                            ),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                if cx == 0 && cz == 0 && near_origin_entity.is_none() {
                    near_origin_entity = Some(e);
                }
                if cx == 19 && cz == 19 && far_corner_entity.is_none() {
                    far_corner_entity = Some(e);
                }
            }
        }
    }
    assert_eq!(server_world.entities().live_count(), 50_000);
    let far_entity = far_corner_entity.unwrap();
    let near_entity = near_origin_entity.unwrap();

    // Full NetClient + ECS World for player 0 (Chunk 2,0,2) and 63 WirePeers across the 20x20 grid
    let mut full_clients: Vec<(NetClient, World, SimRunner)> = Vec::new();
    let mut wire_peers: Vec<WirePeer> = Vec::with_capacity(63);

    for i in 0..64u16 {
        let addr = SocketAddr::from(([127, 0, 0, 1], 42_000 + i));
        let io = simulated_udp_client(&network, addr, server_addr, 0, u64::from(i) + 1).unwrap();
        if i == 0 {
            let mut w = World::new(42, 60, SimRole::Client);
            w.apply_logic_module(&V1_VTABLE).unwrap();
            full_clients.push((
                NetClient::new(
                    Box::new(io),
                    NetClientConfig {
                        player_name: "P_0".into(),
                        ..Default::default()
                    },
                ),
                w,
                SimRunner::new(60.0),
            ));
        } else {
            let idx = i32::from(i);
            wire_peers.push(WirePeer {
                io,
                joined: false,
                anchor: ChunkCoord::new((idx % 8) * 2 + 2, 0, (idx / 8) * 2 + 2),
                aoi_entities: FxHashSet::default(),
                max_delta_bytes: 0,
                schema_digest,
                name: format!("P_{i}"),
            });
        }
    }

    let mut server_sim = SimRunner::new(60.0);
    let backend = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };
    let mut now_ms = 0u64;

    // Wait for all 64 players to join and settle initial AOI spawns
    for _ in 0..25 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        for (client, world, sim) in &mut full_clients {
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                sim,
                world,
                &backend,
                &backend,
            );
        }
        for peer in &mut wire_peers {
            peer.step(now_ms);
        }
    }
    assert_eq!(server.telemetry().connected_players, 64);
    assert!(full_clients[0].0.is_joined());
    assert!(wire_peers.iter().all(|p| p.joined));

    // Verify AOI scoping on both full client and all 63 wire peers
    let c0_world = &full_clients[0].1;
    assert!(
        c0_world.entities().is_alive(near_entity),
        "client 0 must replicate entities within its interest_chunks AOI"
    );
    assert!(
        !c0_world.entities().is_alive(far_entity),
        "client 0 must NOT replicate out-of-AOI chunk (19,0,19) entities"
    );
    assert!(c0_world.entities().live_count() <= 3_300);
    for (idx, peer) in wire_peers.iter().enumerate() {
        assert!(
            peer.aoi_entities.len() <= 3_300 && !peer.aoi_entities.is_empty(),
            "peer {idx} should only receive AOI subset (<= 3,300), got {}",
            peer.aoi_entities.len()
        );
    }

    // Measure steady-state delta bandwidth across 10 ticks
    let bytes_before = server.telemetry().bytes_sent_per_client.clone();
    for _ in 0..10 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        for (client, world, sim) in &mut full_clients {
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                sim,
                world,
                &backend,
                &backend,
            );
        }
        for peer in &mut wire_peers {
            peer.step(now_ms);
        }
    }
    for (conn, &after) in &server.telemetry().bytes_sent_per_client {
        let before = bytes_before.get(conn).copied().unwrap_or(0);
        let per_tick = (after - before) / 10;
        assert!(
            per_tick < 4096,
            "steady-state per-client bandwidth must stay < 4 KiB/tick, got {per_tick} B/tick"
        );
    }
    assert!(
        server.telemetry().last_datagram_max_bytes <= MAX_UNRELIABLE_BYTES,
        "unreliable delta datagrams must never exceed MAX_UNRELIABLE_BYTES ({MAX_UNRELIABLE_BYTES})"
    );

    // Broadcast a 256 KiB bulk chunk delta on LANE_BULK while sending a LANE_CONTROL ClientIntent!
    let bulk_payload = vec![0xAB; 256 * 1024];
    server.broadcast_bulk_chunk_delta(ChunkCoord::new(2, 0, 2), 1, bulk_payload.clone());
    full_clients[0]
        .0
        .send_intent(now_ms, ScaleControlIntent { tag: 77 });

    let mut intent_arrived_fast = false;
    let mut bulk_arrived = false;
    for tick in 0..60 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        for (client, world, sim) in &mut full_clients {
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                sim,
                world,
                &backend,
                &backend,
            );
        }
        for peer in &mut wire_peers {
            peer.step(now_ms);
        }
        if tick < 4 && SCALE_INTENT_HITS.load(Ordering::Relaxed) >= 1 {
            intent_arrived_fast = true;
        }
        let drained = full_clients[0].0.drain_bulk_chunk_deltas();
        if drained
            .iter()
            .any(|d| d.payload.len() == bulk_payload.len())
        {
            bulk_arrived = true;
        }
        if intent_arrived_fast && bulk_arrived {
            break;
        }
    }
    assert!(
        intent_arrived_fast,
        "LANE_CONTROL ClientIntent must not be head-of-line blocked by 256 KiB LANE_BULK transfer"
    );
    assert!(bulk_arrived, "256 KiB bulk chunk delta must arrive intact");
}

#[test]
fn handshake_mismatch_dev_auto_rejoin_and_spoof_rejection() {
    let backend = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    // 1. Handshake mismatch with dev_auto_rejoin = false -> Refused
    {
        let (c_io, s_io) = memory_pair();
        let mut server = NetServer::new(Box::new(s_io), NetServerConfig::default());
        let mut server_world = World::new(1, 60, SimRole::Server);
        server_world.apply_logic_module(&V2_VTABLE).unwrap();
        let mut server_sim = SimRunner::new(60.0);

        let mut client = NetClient::new(
            Box::new(c_io),
            NetClientConfig {
                dev_auto_rejoin: false,
                ..Default::default()
            },
        );
        let mut client_world = World::new(1, 60, SimRole::Client);
        client_world.apply_logic_module(&V1_VTABLE).unwrap();
        let mut client_sim = SimRunner::new(60.0);

        for tick in 0..6u64 {
            let now_ms = tick * 16;
            server.step_tick(
                now_ms,
                &mut server_sim,
                &mut server_world,
                &backend,
                &backend,
            );
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                &mut client_sim,
                &mut client_world,
                &backend,
                &backend,
            );
        }
        assert!(matches!(client.state(), NetClientState::Refused { .. }));
        assert_eq!(server.telemetry().refused_handshakes, 1);
        assert_eq!(server.telemetry().connected_players, 0);
    }

    // 2. Hot-reload 1-tick schema skew recovery with dev_auto_rejoin = true (NET-10)
    {
        let (c_io, s_io) = memory_pair();
        let mut server = NetServer::new(Box::new(s_io), NetServerConfig::default());
        let mut server_world = World::new(1, 60, SimRole::Server);
        server_world.apply_logic_module(&V2_VTABLE).unwrap();
        let mut server_sim = SimRunner::new(60.0);

        let mut client = NetClient::new(
            Box::new(c_io),
            NetClientConfig {
                dev_auto_rejoin: true,
                ..Default::default()
            },
        );
        let mut client_world = World::new(1, 60, SimRole::Client);
        client_world.apply_logic_module(&V1_VTABLE).unwrap();
        let mut client_sim = SimRunner::new(60.0);

        for tick in 0..4u64 {
            let now_ms = tick * 16;
            server.step_tick(
                now_ms,
                &mut server_sim,
                &mut server_world,
                &backend,
                &backend,
            );
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                &mut client_sim,
                &mut client_world,
                &backend,
                &backend,
            );
        }
        assert!(
            matches!(client.state(), NetClientState::AwaitingSchemaSync { .. }),
            "expected AwaitingSchemaSync on schema skew, got {:?}",
            client.state()
        );

        client_world.apply_logic_module(&V2_VTABLE).unwrap();
        for tick in 4..10u64 {
            let now_ms = tick * 16;
            server.step_tick(
                now_ms,
                &mut server_sim,
                &mut server_world,
                &backend,
                &backend,
            );
            client.step_tick(
                now_ms,
                NetInputFrame::default(),
                &mut client_sim,
                &mut client_world,
                &backend,
                &backend,
            );
        }
        assert!(
            client.is_joined(),
            "client must auto-rejoin once schema matches"
        );
        assert!(client.avatar_entity().is_some());
    }

    // 3. Reject malformed & state-spoofing packets sent by a rogue client (NET-4)
    {
        let (mut rogue_io, s_io) = memory_pair();
        let mut server = NetServer::new(Box::new(s_io), NetServerConfig::default());
        let mut server_world = World::new(1, 60, SimRole::Server);
        server_world.apply_logic_module(&V1_VTABLE).unwrap();
        let mut server_sim = SimRunner::new(60.0);

        let digest_before = server_world.replicated_state_digest();
        let _ = rogue_io.poll(0);
        let spoof_bytes = encode_server_msg(&ServerWireMsg::DeltaBatch(QuantizedDeltaBatch {
            server_tick: 99,
            acked_input_tick: 99,
            deltas: Vec::new(),
        }))
        .unwrap();
        rogue_io
            .send(Delivery::RELIABLE_ORDERED, &spoof_bytes)
            .unwrap();
        rogue_io
            .send(Delivery::RELIABLE_ORDERED, b"BAD!garbage")
            .unwrap();
        rogue_io.flush(16);

        server.step_tick(16, &mut server_sim, &mut server_world, &backend, &backend);
        assert!(server.telemetry().rejected_invalid_packets >= 2);
        assert_eq!(server_world.replicated_state_digest(), digest_before);
    }
}
