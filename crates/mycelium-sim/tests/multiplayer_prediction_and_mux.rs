//! Integration tests for `Predictor` + `Correction` reconciliation across chunk boundaries
//! and raised steps under `80 ms` RTT / `2%` loss, remote `SnapshotBuffer` interpolation,
//! `ServerIoMux` multi-transport sessions (`36` clients + `110` moving entities), and
//! `#[derive(ClientIntent)]` RPCs (`NET-1`..`NET-6`).

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use glam::Vec3;
use mycelium_api::prelude::*;
use mycelium_api::{
    EmptySpatialNavBackend, GroundHit3d, LogicModuleHeader, LogicVTable, OverlapHit3d, RayHit3d,
    SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::fnv1a_64;
use mycelium_sim::{
    NetActionInput, NetClient, NetClientConfig, NetInputFrame, NetServer, NetServerConfig,
    SimRunner, bind_ws_server, connect_ws_client, memory_pair, simulated_udp_client,
    simulated_udp_server,
};
use sgl_net::ServerIoMux;
use sgl_net::udp::simulated::{SimulatedConfig, SimulatedNetwork};
use sgl_physics::{
    Collider, ColliderSet, Contacts, MoverConfig, MoverOptions, MoverSettings, MoverState, Shape,
    Unanswered, move_and_slide,
};

const CHUNK_SIZE: f32 = 32.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "player_owner", replicated, predicted)]
#[repr(C)]
struct PlayerOwner {
    pub player_id: u32,
    pub apply_gravity: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ClientIntent)]
#[client_intent(slug = "test_ping_intent")]
#[repr(C)]
struct TestPingIntent {
    pub seq: u32,
    pub boost: f32,
}

static RECEIVED_INTENT_COUNT: AtomicUsize = AtomicUsize::new(0);
static RECEIVED_INTENT_SUM: AtomicUsize = AtomicUsize::new(0);

fn predicted_walk_system(ctx: &mut SystemCtx<'_>) {
    let mut walk_held = [false; 64];
    let mut walk_speed = [0.0f32; 64];
    let mut active = [false; 64];
    for &p in ctx.players() {
        let idx = p as usize;
        if idx < 64 {
            active[idx] = true;
            walk_held[idx] = ctx.action_held(p, "walk");
            walk_speed[idx] = ctx.action_value(p, "walk");
        }
    }
    ctx.for_each_mut_with1::<Mover3d, PlayerOwner>(|_eid, mover, owner| {
        let idx = owner.player_id as usize;
        if idx >= 64 || !active[idx] {
            return;
        }
        mover.velocity.x = if walk_held[idx] {
            6.0 * walk_speed[idx]
        } else {
            0.0
        };
        mover.velocity.y = if owner.apply_gravity { -1.0 } else { 0.0 };
    });
}

fn authority_intent_system(ctx: &mut SystemCtx<'_>) {
    ctx.read_intents::<TestPingIntent>(|_player, intent| {
        RECEIVED_INTENT_COUNT.fetch_add(1, Ordering::Relaxed);
        RECEIVED_INTENT_SUM.fetch_add(intent.seq as usize, Ordering::Relaxed);
    });
}

static TEST_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("predicted_walk", predicted_walk_system)
        .in_phase(SystemPhase::PreSim)
        .in_domain(SystemDomain::Predicted),
    SystemDescriptor::new("authority_intent", authority_intent_system)
        .in_phase(SystemPhase::Gameplay)
        .in_domain(SystemDomain::Authority),
];

static TEST_COMPONENTS: &[mycelium_api::ComponentBinding] =
    &[mycelium_api::ComponentBinding::of::<PlayerOwner>()];
static TEST_INTENTS: &[mycelium_api::schema::SchemaDescriptor] = &[TestPingIntent::SCHEMA];

static TEST_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: TEST_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: TEST_INTENTS,
    systems: TEST_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

struct StepArenaBackend {
    chunk_size: f32,
    colliders: Vec<(ChunkCoord, Collider<Vec3>)>,
}

impl StepArenaBackend {
    fn new_with_step() -> Self {
        let colliders = vec![
            // Flat floor spanning chunk (0,0,0) -> (1,0,0)
            (
                ChunkCoord::ZERO,
                Collider::new(
                    1,
                    Shape::Box {
                        half: Vec3::new(24.0, 0.5, 16.0),
                    },
                    Vec3::new(32.0, -0.5, 16.0),
                ),
            ),
            // Raised 0.25 m step inside chunk (1,0,0) (within Mover3d::step_height = 0.35 m)
            (
                ChunkCoord::ZERO,
                Collider::new(
                    2,
                    Shape::Box {
                        half: Vec3::new(4.0, 0.125, 4.0),
                    },
                    Vec3::new(36.5, 0.125, 16.0),
                ),
            ),
        ];
        Self {
            chunk_size: CHUNK_SIZE,
            colliders,
        }
    }
}

impl SpatialQueryBackend for StepArenaBackend {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        let mut set = ColliderSet::new(4.0);
        for (chunk, col) in &self.colliders {
            if col.id == ignore_collider_id {
                continue;
            }
            let rel = (chunk.to_ivec3() - base_chunk.to_ivec3()).as_vec3() * self.chunk_size
                + col.position;
            set.insert(Collider {
                position: rel,
                ..*col
            });
        }
        let mut state = MoverState {
            position: local_pos,
            velocity: mover.velocity,
            floor: mover.grounded.then(|| sgl_physics::Floor {
                normal: mover.floor_normal,
                id: mover.floor_entity.get().map_or(0, EntityId::raw),
            }),
        };
        let body = Shape::Capsule {
            half_axis: Vec3::new(0.0, mover.half_height, 0.0),
            radius: mover.radius,
        };
        let config = MoverConfig::new(MoverSettings {
            up: Vec3::Y,
            skin: mover.skin,
            snap_distance: mover.snap_distance,
            normal_threshold: mover.normal_threshold,
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height,
            ledge_drop: (mover.ledge_drop > 0.0).then_some(mover.ledge_drop),
            drop_through: mover.drop_through,
            mask: mover.collision_mask,
        };
        let contacts = move_and_slide(&mut state, &body, dt, &set, &config, &options)?;
        *out_contacts = contacts;
        Ok(state)
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn pick_ray3d(&self, _: WorldPos3d, _: Vec3, _: f32, _: u32) -> Option<RayHit3d> {
        None
    }

    fn cast_sphere3d(
        &self,
        _: WorldPos3d,
        _: f32,
        _: Vec3,
        _: f32,
        _: u32,
        _: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(&self, _: WorldPos3d, _: f32, _: f32, _: u32) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _: WorldPos3d,
        _: f32,
        _: u32,
        _: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(&self, _: WorldPos3d, _: f32, _: u32, out_ids: &mut Vec<u64>) {
        out_ids.clear();
    }
}

fn make_input(walk: bool, speed_scale: f32) -> NetInputFrame {
    NetInputFrame {
        tick: 0,
        yaw_q16: 0,
        pitch_q16: 0,
        actions: vec![NetActionInput {
            action_hash: fnv1a_64(b"walk"),
            held: walk,
            value_q16: if walk {
                NetInputFrame::quantize_axis(speed_scale)
            } else {
                0
            },
        }],
    }
}

#[test]
fn predicted_chunk_crossing_and_step_up_converge_under_80ms_rtt_and_2pct_loss() {
    let sim_cfg = SimulatedConfig {
        one_way_latency_ms: 40,
        jitter_ms: 5,
        loss_per_10k: 200, // 2% packet loss
        duplicate_per_10k: 0,
        reorder_per_10k: 0,
        reorder_extra_ms: 0,
        max_in_flight_datagrams: 4096,
        lane_loss_per_10k: [0; sgl_net::RELIABLE_LANES],
    };
    let network = SimulatedNetwork::new(sim_cfg, 0xBEEF_1234).unwrap();
    let server_addr = SocketAddr::from(([127, 0, 0, 1], 32_500));
    let client_a_addr = SocketAddr::from(([127, 0, 0, 1], 40_501));
    let client_b_addr = SocketAddr::from(([127, 0, 0, 1], 40_502));
    let cookie_key = [7u8; 32];

    let server_io = simulated_udp_server(&network, server_addr, 8, cookie_key).unwrap();
    let client_a_io = simulated_udp_client(&network, client_a_addr, server_addr, 0, 101).unwrap();
    let client_b_io = simulated_udp_client(&network, client_b_addr, server_addr, 0, 102).unwrap();

    let mut server = NetServer::new(Box::new(server_io), NetServerConfig::default());
    server.set_avatar_spawner(|world, player_id, name| {
        let e = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some(name),
                LineageId::DYNAMIC,
            )
            .unwrap();
        let x = if player_id == 1 { 30.0 } else { 26.0 };
        world
            .insert_component(
                e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(x, 0.91, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(e, Mover3d::default()).unwrap();
        world
            .insert_component(
                e,
                PlayerOwner {
                    player_id,
                    apply_gravity: true,
                },
            )
            .unwrap();
        e
    });

    let mut client_a = NetClient::new(
        Box::new(client_a_io),
        NetClientConfig {
            player_name: "Walker".into(),
            correction_fade: Duration::from_millis(100),
            ..Default::default()
        },
    );
    let mut client_b = NetClient::new(
        Box::new(client_b_io),
        NetClientConfig {
            player_name: "Observer".into(),
            ..Default::default()
        },
    );

    let mut server_world = World::new(1, 60, SimRole::Server);
    let mut client_a_world = World::new(1, 60, SimRole::Client);
    let mut client_b_world = World::new(1, 60, SimRole::Client);
    server_world.apply_logic_module(&TEST_VTABLE).unwrap();
    client_a_world.apply_logic_module(&TEST_VTABLE).unwrap();
    client_b_world.apply_logic_module(&TEST_VTABLE).unwrap();

    let mut server_sim = SimRunner::new(60.0);
    let mut client_a_sim = SimRunner::new(60.0);
    let mut client_b_sim = SimRunner::new(60.0);
    let backend = StepArenaBackend::new_with_step();
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    let mut now_ms = 0u64;
    for _ in 0..120 {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &backend, &nav);
        client_a.step_tick(
            now_ms,
            make_input(false, 1.0),
            &mut client_a_sim,
            &mut client_a_world,
            &backend,
            &nav,
        );
        client_b.step_tick(
            now_ms,
            make_input(false, 1.0),
            &mut client_b_sim,
            &mut client_b_world,
            &backend,
            &nav,
        );
        if client_a.is_joined()
            && client_b.is_joined()
            && client_a.avatar_entity().is_some()
            && client_b.avatar_entity().is_some()
        {
            break;
        }
    }
    assert!(client_a.is_joined());
    assert!(client_b.is_joined());
    let avatar_a = client_a.avatar_entity().expect("avatar A spawned");

    // Walk across chunk boundary x = 32.0 and up the 0.25 m step for 55 ticks (~5.5 m)
    for _ in 0..55 {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &backend, &nav);
        client_a.step_tick(
            now_ms,
            make_input(true, 1.0),
            &mut client_a_sim,
            &mut client_a_world,
            &backend,
            &nav,
        );
        client_b.step_tick(
            now_ms,
            make_input(false, 1.0),
            &mut client_b_sim,
            &mut client_b_world,
            &backend,
            &nav,
        );
    }

    // Inject an authoritative perturbation (knockback 0.8 m) to verify Predictor::reconcile
    // triggers Correction smoothing and decays smoothly back to zero.
    {
        let mut wt = server_world
            .get_component::<WorldTransform3d>(avatar_a)
            .unwrap();
        wt.local_position.x -= 0.8;
        server_world.insert_component(avatar_a, wt).unwrap();
    }

    let mut saw_nonzero_correction = false;
    for _ in 0..60 {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &backend, &nav);
        client_a.step_tick(
            now_ms,
            make_input(false, 1.0),
            &mut client_a_sim,
            &mut client_a_world,
            &backend,
            &nav,
        );
        client_b.step_tick(
            now_ms,
            make_input(false, 1.0),
            &mut client_b_sim,
            &mut client_b_world,
            &backend,
            &nav,
        );
        if client_a.visual_correction_offset().length() > 0.05 {
            saw_nonzero_correction = true;
        }
    }

    assert!(
        saw_nonzero_correction && client_a.predictor_corrections() > 0,
        "Correction<Vec3> must absorb authoritative reconciliation discrepancy smoothly"
    );

    let srv_wt = server_world
        .get_component::<WorldTransform3d>(avatar_a)
        .unwrap();
    let srv_mv = server_world.get_component::<Mover3d>(avatar_a).unwrap();
    let cli_wt = client_a_world
        .get_component::<WorldTransform3d>(avatar_a)
        .unwrap();
    let cli_mv = client_a_world.get_component::<Mover3d>(avatar_a).unwrap();

    assert_eq!(srv_wt.chunk, ChunkCoord::new(1, 0, 0));
    assert_eq!(cli_wt.chunk, ChunkCoord::new(1, 0, 0));
    assert!(srv_mv.grounded);
    assert!(cli_mv.grounded);
    assert!(
        srv_wt.local_position.y > 1.10,
        "server avatar should climb 0.25m step, got y={}",
        srv_wt.local_position.y
    );

    let pos_diff = WorldPos3d::new(srv_wt.chunk, srv_wt.local_position).delta_to(
        WorldPos3d::new(cli_wt.chunk, cli_wt.local_position),
        CHUNK_SIZE,
    );
    assert!(
        pos_diff.length() < 1e-3,
        "client predicted position must converge within < 1 mm of server, diff = {:?}",
        pos_diff
    );
    assert!(
        (srv_mv.velocity - cli_mv.velocity).length() < 0.01,
        "mover velocity must match server"
    );
    assert!(
        client_a.visual_correction_offset().length() < 1e-5,
        "visual Correction offset must decay smoothly to zero, got {:?}",
        client_a.visual_correction_offset()
    );

    assert!(
        client_b.remote_buffer(avatar_a).is_some(),
        "observer must maintain SnapshotBuffer for remote avatar A"
    );
    let obs_wt = client_b_world
        .get_component::<WorldTransform3d>(avatar_a)
        .unwrap();
    let obs_diff = WorldPos3d::new(srv_wt.chunk, srv_wt.local_position).delta_to(
        WorldPos3d::new(obs_wt.chunk, obs_wt.local_position),
        CHUNK_SIZE,
    );
    assert!(
        obs_diff.length() < 0.05,
        "observer interpolated avatar A must converge to server, diff = {:?}",
        obs_diff
    );
}

#[test]
fn server_io_mux_36_clients_110_entities_and_client_intents() {
    RECEIVED_INTENT_COUNT.store(0, Ordering::Relaxed);
    RECEIVED_INTENT_SUM.store(0, Ordering::Relaxed);

    let sim_cfg = SimulatedConfig {
        one_way_latency_ms: 8,
        jitter_ms: 2,
        loss_per_10k: 0,
        duplicate_per_10k: 0,
        reorder_per_10k: 0,
        reorder_extra_ms: 0,
        max_in_flight_datagrams: 16_384,
        lane_loss_per_10k: [0; sgl_net::RELIABLE_LANES],
    };
    let network = SimulatedNetwork::new(sim_cfg, 0xCAFE_5678).unwrap();
    let udp_srv_addr = SocketAddr::from(([127, 0, 0, 1], 32_600));
    let udp_server_io = simulated_udp_server(&network, udp_srv_addr, 64, [9u8; 32]).unwrap();

    let ws_server_io = bind_ws_server(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
    let ws_addr = ws_server_io.local_addr();
    let ws_url = format!("ws://{ws_addr}/game/ws");

    let mut mux = ServerIoMux::new();
    mux.push(udp_server_io);
    mux.push(ws_server_io);

    let mut clients: Vec<(NetClient, World, SimRunner)> = Vec::with_capacity(36);

    for i in 0..30u16 {
        let addr = SocketAddr::from(([127, 0, 0, 1], 41_000 + i));
        let io = simulated_udp_client(&network, addr, udp_srv_addr, 0, u64::from(i) + 1).unwrap();
        let mut w = World::new(7, 60, SimRole::Client);
        w.apply_logic_module(&TEST_VTABLE).unwrap();
        clients.push((
            NetClient::new(
                Box::new(io),
                NetClientConfig {
                    player_name: format!("Udp_{i}"),
                    ..Default::default()
                },
            ),
            w,
            SimRunner::new(60.0),
        ));
    }

    for i in 0..4u16 {
        let (c_io, s_io) = memory_pair();
        mux.push(s_io);
        let mut w = World::new(7, 60, SimRole::Client);
        w.apply_logic_module(&TEST_VTABLE).unwrap();
        clients.push((
            NetClient::new(
                Box::new(c_io),
                NetClientConfig {
                    player_name: format!("Mem_{i}"),
                    ..Default::default()
                },
            ),
            w,
            SimRunner::new(60.0),
        ));
    }

    for i in 0..2u16 {
        let io = connect_ws_client(&ws_url, 0).unwrap();
        let mut w = World::new(7, 60, SimRole::Client);
        w.apply_logic_module(&TEST_VTABLE).unwrap();
        clients.push((
            NetClient::new(
                Box::new(io),
                NetClientConfig {
                    player_name: format!("Ws_{i}"),
                    ..Default::default()
                },
            ),
            w,
            SimRunner::new(60.0),
        ));
    }

    let mut server = NetServer::new(Box::new(mux), NetServerConfig::default());
    server.set_avatar_spawner(|world, player_id, name| {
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
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(10.0, 1.0, 10.0 + player_id as f32 * 0.1),
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(e, Mover3d::default()).unwrap();
        world
            .insert_component(
                e,
                PlayerOwner {
                    player_id,
                    apply_gravity: false,
                },
            )
            .unwrap();
        e
    });

    let mut server_world = World::new(7, 60, SimRole::Server);
    server_world.apply_logic_module(&TEST_VTABLE).unwrap();
    let mut server_sim = SimRunner::new(60.0);
    let backend = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    // Spawn 110 moving NPC entities on the server
    for i in 0..110u32 {
        let e = server_world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        server_world
            .insert_component(
                e,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(2.0 + (i % 20) as f32, 1.0, 2.0 + (i / 20) as f32),
                    ..Default::default()
                },
            )
            .unwrap();
        server_world
            .insert_component(
                e,
                Mover3d {
                    velocity: Vec3::new(0.5, 0.0, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    let mut now_ms = 0u64;
    for _ in 0..80 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        for (client, world, sim) in &mut clients {
            client.step_tick(
                now_ms,
                make_input(false, 1.0),
                sim,
                world,
                &backend,
                &backend,
            );
        }
        if clients
            .iter()
            .all(|(c, _, _)| c.is_joined() && c.avatar_entity().is_some())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(server.telemetry().connected_players, 36);
    assert!(
        clients
            .iter()
            .all(|(c, _, _)| c.is_joined() && c.avatar_entity().is_some())
    );

    for (idx, (client, _, _)) in clients.iter_mut().enumerate() {
        client.send_intent(
            now_ms,
            TestPingIntent {
                seq: (idx + 1) as u32,
                boost: 1.5,
            },
        );
    }

    for tick_idx in 0..30 {
        now_ms += 16;
        let walking = tick_idx < 12;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        for (idx, (client, world, sim)) in clients.iter_mut().enumerate() {
            let speed = if idx % 2 == 0 { 1.0 } else { 0.5 };
            client.step_tick(
                now_ms,
                make_input(walking, speed),
                sim,
                world,
                &backend,
                &backend,
            );
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(RECEIVED_INTENT_COUNT.load(Ordering::Relaxed), 36);
    assert_eq!(RECEIVED_INTENT_SUM.load(Ordering::Relaxed), (36 * 37) / 2);

    for (idx, (client, c_world, _)) in clients.iter().enumerate() {
        let av = client.avatar_entity().expect("avatar exists");
        let srv_wt = server_world.get_component::<WorldTransform3d>(av).unwrap();
        let cli_wt = c_world.get_component::<WorldTransform3d>(av).unwrap();
        let diff = WorldPos3d::new(srv_wt.chunk, srv_wt.local_position).delta_to(
            WorldPos3d::new(cli_wt.chunk, cli_wt.local_position),
            CHUNK_SIZE,
        );
        assert!(
            diff.length() < 1e-3,
            "client {idx} predicted avatar desynced by {:?}",
            diff
        );
        assert!(
            c_world.entities().live_count() >= 110,
            "client {idx} should see 110+ replicated entities, saw {}",
            c_world.entities().live_count()
        );
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "aim_driver", replicated, predicted)]
#[repr(C)]
struct AimDriver {
    pub player_id: u32,
    pub last_pitch: f32,
    pub last_delta_yaw: f32,
}

fn predicted_aim_steer_system(ctx: &mut SystemCtx<'_>) {
    let mut aims = [PlayerAim::default(); 64];
    let mut fwd = [0.0f32; 64];
    let mut strafe = [0.0f32; 64];
    let mut active = [false; 64];
    for &p in ctx.players() {
        let idx = p as usize;
        if idx < 64 {
            active[idx] = true;
            aims[idx] = ctx.player_aim(p);
            let f = f32::from(ctx.action_held(p, "move_forward"))
                - f32::from(ctx.action_held(p, "move_back"));
            let r = f32::from(ctx.action_held(p, "move_right"))
                - f32::from(ctx.action_held(p, "move_left"));
            fwd[idx] = f;
            strafe[idx] = r;
        }
    }
    ctx.for_each_mut_with1::<Mover3d, AimDriver>(|_eid, mover, driver| {
        let idx = driver.player_id as usize;
        if idx >= 64 || !active[idx] {
            return;
        }
        let aim = aims[idx];
        let dir = aim.flat_forward() * fwd[idx] + aim.flat_right() * strafe[idx];
        let vel_xz = if dir.length_squared() > 1e-6 {
            dir.normalize() * 6.0
        } else {
            Vec3::ZERO
        };
        mover.velocity.x = vel_xz.x;
        mover.velocity.y = 0.0;
        mover.velocity.z = vel_xz.z;
    });
    ctx.for_each_mut_with1::<WorldTransform3d, AimDriver>(|_eid, wt, driver| {
        let idx = driver.player_id as usize;
        if idx >= 64 || !active[idx] {
            return;
        }
        wt.rotation = aims[idx].yaw_quat();
    });
    ctx.for_each_mut::<AimDriver>(|_eid, driver| {
        let idx = driver.player_id as usize;
        if idx >= 64 || !active[idx] {
            return;
        }
        driver.last_pitch = aims[idx].pitch;
        driver.last_delta_yaw = aims[idx].delta_yaw;
    });
}

static AIM_SYSTEMS: &[SystemDescriptor] =
    &[
        SystemDescriptor::new("predicted_aim_steer", predicted_aim_steer_system)
            .in_phase(SystemPhase::PreSim)
            .in_domain(SystemDomain::Predicted),
    ];

static AIM_COMPONENTS: &[mycelium_api::ComponentBinding] =
    &[mycelium_api::ComponentBinding::of::<AimDriver>()];

static AIM_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: AIM_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: AIM_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

fn make_aim_input(forward: bool, right: bool, yaw: f32, pitch: f32) -> NetInputFrame {
    NetInputFrame {
        tick: 0,
        yaw_q16: NetInputFrame::quantize_angle_rad(yaw),
        pitch_q16: NetInputFrame::quantize_angle_rad(pitch),
        actions: vec![
            NetActionInput {
                action_hash: fnv1a_64(b"move_forward"),
                held: forward,
                value_q16: if forward {
                    NetInputFrame::quantize_axis(1.0)
                } else {
                    0
                },
            },
            NetActionInput {
                action_hash: fnv1a_64(b"move_right"),
                held: right,
                value_q16: if right {
                    NetInputFrame::quantize_axis(1.0)
                } else {
                    0
                },
            },
        ],
    }
}

#[test]
fn aim_steered_prediction_and_reconciliation_converge_across_chunks_under_80ms_rtt_and_2pct_loss() {
    let sim_cfg = SimulatedConfig {
        one_way_latency_ms: 40,
        jitter_ms: 5,
        loss_per_10k: 200, // 2% packet loss
        duplicate_per_10k: 0,
        reorder_per_10k: 0,
        reorder_extra_ms: 0,
        max_in_flight_datagrams: 4096,
        lane_loss_per_10k: [0; sgl_net::RELIABLE_LANES],
    };
    let network = SimulatedNetwork::new(sim_cfg, 0xA1B2_C3D4).unwrap();
    let server_addr = SocketAddr::from(([127, 0, 0, 1], 32_700));
    let client_addr = SocketAddr::from(([127, 0, 0, 1], 40_701));
    let server_io = simulated_udp_server(&network, server_addr, 4, [5u8; 32]).unwrap();
    let client_io = simulated_udp_client(&network, client_addr, server_addr, 0, 201).unwrap();

    let mut server = NetServer::new(Box::new(server_io), NetServerConfig::default());
    server.set_avatar_spawner(|world, player_id, name| {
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
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(30.5, 1.0, 2.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(e, Mover3d::default()).unwrap();
        world
            .insert_component(
                e,
                AimDriver {
                    player_id,
                    last_pitch: 0.0,
                    last_delta_yaw: 0.0,
                },
            )
            .unwrap();
        e
    });

    let mut client = NetClient::new(
        Box::new(client_io),
        NetClientConfig {
            player_name: "Aimer".into(),
            ..Default::default()
        },
    );

    let mut server_world = World::new(11, 60, SimRole::Server);
    let mut client_world = World::new(11, 60, SimRole::Client);
    server_world.apply_logic_module(&AIM_VTABLE).unwrap();
    client_world.apply_logic_module(&AIM_VTABLE).unwrap();

    let mut server_sim = SimRunner::new(60.0);
    let mut client_sim = SimRunner::new(60.0);
    let backend = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    let mut now_ms = 0u64;
    for _ in 0..120 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        client.step_tick(
            now_ms,
            make_aim_input(false, false, 0.0, 0.0),
            &mut client_sim,
            &mut client_world,
            &backend,
            &backend,
        );
        if client.is_joined() && client.avatar_entity().is_some() {
            break;
        }
    }
    assert!(client.is_joined());
    let avatar = client.avatar_entity().expect("avatar spawned");

    // Continuously rotate yaw and pitch while moving forward+right across chunk boundaries (+X and -Z).
    let mut yaw = -0.35_f32;
    let mut pitch = 0.0_f32;
    for t in 0..75u32 {
        now_ms += 16;
        yaw = PlayerAim::canonical_yaw(yaw - 0.025);
        pitch = PlayerAim::clamp_pitch((t as f32 * 0.06).sin() * 0.7);
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        client.step_tick(
            now_ms,
            make_aim_input(true, t % 3 == 0, yaw, pitch),
            &mut client_sim,
            &mut client_world,
            &backend,
            &backend,
        );
    }

    // Quantized NetInputFrame aim must produce zero false mispredictions before perturbation.
    assert_eq!(
        client.predictor_corrections(),
        0,
        "quantized NetInputFrame aim must produce zero false mispredictions before perturbation"
    );

    // Inject an authoritative perturbation while continuing to rotate aim so Predictor::reconcile
    // replays pending NetInputFrames from `last_acked_aim` via `seed_player_aim_baseline`.
    {
        let mut wt = server_world
            .get_component::<WorldTransform3d>(avatar)
            .unwrap();
        wt.local_position.x -= 0.75;
        server_world.insert_component(avatar, wt).unwrap();
    }
    for t in 75..95u32 {
        now_ms += 16;
        yaw = PlayerAim::canonical_yaw(yaw - 0.03);
        pitch = PlayerAim::clamp_pitch((t as f32 * 0.06).sin() * 0.7);
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        client.step_tick(
            now_ms,
            make_aim_input(true, false, yaw, pitch),
            &mut client_sim,
            &mut client_world,
            &backend,
            &backend,
        );
    }

    // Hold final aim steady and let all in-flight inputs/deltas settle so client and server converge.
    for _ in 0..45 {
        now_ms += 16;
        server.step_tick(
            now_ms,
            &mut server_sim,
            &mut server_world,
            &backend,
            &backend,
        );
        client.step_tick(
            now_ms,
            make_aim_input(false, false, yaw, pitch),
            &mut client_sim,
            &mut client_world,
            &backend,
            &backend,
        );
    }

    assert!(
        client.predictor_corrections() > 0,
        "authoritative perturbation must trigger Predictor::reconcile"
    );

    let srv_wt = server_world
        .get_component::<WorldTransform3d>(avatar)
        .unwrap();
    let cli_wt = client_world
        .get_component::<WorldTransform3d>(avatar)
        .unwrap();
    let srv_drv = server_world.get_component::<AimDriver>(avatar).unwrap();
    let cli_drv = client_world.get_component::<AimDriver>(avatar).unwrap();

    assert_ne!(
        srv_wt.chunk,
        ChunkCoord::ZERO,
        "aim-steered avatar must have crossed a chunk boundary"
    );
    assert_eq!(srv_wt.chunk, cli_wt.chunk);

    let pos_diff = WorldPos3d::new(srv_wt.chunk, srv_wt.local_position).delta_to(
        WorldPos3d::new(cli_wt.chunk, cli_wt.local_position),
        CHUNK_SIZE,
    );
    assert!(
        pos_diff.length() < 1e-3,
        "client predicted position must converge with server, diff={pos_diff:?}"
    );
    let rot_dot = srv_wt
        .rotation
        .normalize()
        .dot(cli_wt.rotation.normalize())
        .abs();
    assert!(
        rot_dot >= 0.9999,
        "client predicted yaw rotation must match server, dot={rot_dot}"
    );
    assert_eq!(
        srv_drv, cli_drv,
        "AimDriver pitch and delta_yaw must match bit-for-bit"
    );

    // Verify full `replicated_state_digest()` parity across all replicated components once both
    // worlds align on the wire-quantized transform (`QuantizedTransform3d`, <0.1 mm resolution).
    let mut aligned_server = server_world.fork();
    let mut aligned_client = client_world.fork();
    let wire_wt =
        mycelium_sim::QuantizedTransform3d::quantize(&srv_wt, CHUNK_SIZE).dequantize(CHUNK_SIZE);
    aligned_server.insert_component(avatar, wire_wt).unwrap();
    aligned_client.insert_component(avatar, wire_wt).unwrap();
    assert_eq!(
        aligned_server.replicated_state_digest(),
        aligned_client.replicated_state_digest(),
        "replicated_state_digest must match across all replicated components after aim reconciliation"
    );
}
