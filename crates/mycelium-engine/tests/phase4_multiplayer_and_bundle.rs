//! Phase 4 Exit-Gate Integration Test (`NET-1`..`NET-9`, `PROJ-6`, `PROJ-7`):
//! 1. Shared deterministic gameplay module running unchanged across `Standalone`, `Server`,
//!    a native UDP `EngineRuntime` client, a native WebSocket `EngineRuntime` client, and
//!    32 `SimulatedNetwork` UDP clients (`34` connected players + `105` moving world entities)
//!    over one unified `sgl_net::ServerIoMux`.
//! 2. `#[derive(ClientIntent)]` RPC command validation & execution + `SystemDomain::Presentation`
//!    local VFX entities (`LOCAL_SLOT_BIT`) isolated from server entity IDs.
//! 3. Standalone `EngineRuntime` booting from an isolated directory containing ONLY `game.bundle`
//!    (zero `engine.ron` and zero `world/` source files on disk).

use std::net::SocketAddr;

use glam::Vec3;
use mycelium_api::EmptySpatialNavBackend;
use mycelium_api::TerrainSample;
use mycelium_api::WorldPos3d;
use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_sim::sgl_net::ServerIoMux;
use mycelium_sim::sgl_net::udp::simulated::{SimulatedConfig, SimulatedNetwork};
use mycelium_sim::{
    NetClient, NetClientConfig, NetInputFrame, NetServerConfig, bind_udp_server, bind_ws_server,
    simulated_udp_client, simulated_udp_server,
};
use mycelium_world::{BUNDLE_ALIGNMENT, BUNDLE_FILENAME, BUNDLE_MAGIC, BUNDLE_VERSION};

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "beacon_counter", replicated)]
#[repr(C)]
struct BeaconCounter {
    pub activations: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "player_tag", replicated, predicted)]
#[repr(C)]
struct PlayerTag {
    pub player_id: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "drone_velocity", replicated)]
#[repr(C)]
struct DroneVelocity {
    pub vx: f32,
    pub vz: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ClientIntent)]
#[client_intent(slug = "trigger_beacon")]
#[repr(C)]
struct TriggerBeaconIntent {
    pub power: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "local_spark")]
#[repr(C)]
struct LocalSpark {
    pub age_ticks: u32,
}

fn authority_drone_drift_sys(ctx: &mut SystemCtx<'_>) {
    let dt = ctx.dt();
    ctx.for_each_mut_with1::<WorldTransform3d, DroneVelocity>(|_id, wt, vel| {
        wt.local_position.x += vel.vx * dt;
        wt.local_position.z += vel.vz * dt;
        wt.normalize(32.0);
    });
}

fn predicted_walk_sys(ctx: &mut SystemCtx<'_>) {
    let mut active_moves: Vec<(u32, f32)> = Vec::new();
    for &p in ctx.players() {
        let v = ctx.action_value(p, "move_x");
        active_moves.push((p, v));
    }
    ctx.for_each_mut_with1::<Mover3d, PlayerTag>(|_id, mv, tag| {
        if let Some(&(_, vx)) = active_moves.iter().find(|&&(p, _)| p == tag.player_id) {
            mv.velocity.x = vx * 6.0;
        }
    });
}

fn authority_beacon_sys(ctx: &mut SystemCtx<'_>) {
    let mut sum = 0u32;
    ctx.read_intents::<TriggerBeaconIntent>(|_player, intent| {
        sum = sum.saturating_add(intent.power);
    });
    if sum > 0 {
        ctx.for_each_mut::<BeaconCounter>(|_id, counter| {
            counter.activations = counter.activations.saturating_add(sum);
        });
    }
}

fn flat_world_procgen(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    if ctx.chunk.y != 0 {
        return;
    }
    let res = 5u32;
    out.height_grid_resolution = res;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 1,
        };
        (res * res) as usize
    ];
}

fn presentation_spark_sys(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 2 {
        let e = ctx.spawn().with(LocalSpark { age_ticks: 0 }).id();
        assert!(e.is_local());
    }
    ctx.for_each_mut::<LocalSpark>(|_id, spark| {
        spark.age_ticks += 1;
    });
}

export_game!(
    components: [BeaconCounter, PlayerTag, DroneVelocity, LocalSpark],
    events: [],
    tuners: [],
    intents: [TriggerBeaconIntent],
    systems: [
        SystemDescriptor::new("predicted_walk_sys", predicted_walk_sys)
            .in_phase(SystemPhase::PreSim)
            .in_domain(SystemDomain::Predicted),
        SystemDescriptor::new("authority_beacon_sys", authority_beacon_sys)
            .in_phase(SystemPhase::Gameplay)
            .in_domain(SystemDomain::Authority),
        SystemDescriptor::new("authority_drone_drift_sys", authority_drone_drift_sys)
            .in_phase(SystemPhase::Gameplay)
            .in_domain(SystemDomain::Authority),
        SystemDescriptor::new("presentation_spark_sys", presentation_spark_sys)
            .in_phase(SystemPhase::PostSim)
            .in_domain(SystemDomain::Presentation),
    ],
    procgen: [ProcGenDescriptor {
        slug: "flat_world",
        priority: 0,
        generate: flat_world_procgen,
    }],
    probes: [],
);

#[test]
fn phase4_exit_gate_34_players_105_entities_dual_udp_ws_and_simulated_net() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = RuntimeManifest {
        title: "Phase4Multiplayer".into(),
        chunk_size: 32,
        tick_hz: 60,
        sim_radius: 1,
        render_radius: 1,
        world_seed: 404,
        ..RuntimeManifest::default()
    };

    // 1. Build unified `ServerIoMux`: Native UDP + Native WebSocket + SimulatedNetwork (50ms RTT, 1% loss)
    let mut server_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Server,
        tmp.path().to_path_buf(),
        manifest.clone(),
    )
    .expect("server runtime");

    server_rt.world_manager.update(
        &mut server_rt.world,
        &[ChunkCoord::ZERO, ChunkCoord::new(1, 0, 0)],
    );
    server_rt
        .world_manager
        .flush_all_pending_for_tests(&mut server_rt.world);

    // Global replicated beacon entity + 105 moving NPC entities across chunks (0,0,0)..(2,0,0)
    let beacon = server_rt
        .world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR.with(EntityFlags::PERSISTENT, true),
            Some("global_beacon"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    server_rt
        .world
        .insert_component(beacon, BeaconCounter { activations: 0 })
        .unwrap();

    for i in 0..105u32 {
        let npc = server_rt
            .world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let cx = (i % 3) as i32;
        server_rt
            .world
            .insert_component(
                npc,
                WorldTransform3d {
                    chunk: ChunkCoord::new(cx, 0, 0),
                    local_position: Vec3::new(
                        4.0 + ((i % 20) as f32),
                        0.9,
                        6.0 + ((i / 20) as f32) * 3.0,
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
        server_rt
            .world
            .insert_component(npc, DroneVelocity { vx: 1.5, vz: 0.5 })
            .unwrap();
    }

    let udp_srv = bind_udp_server(SocketAddr::from(([127, 0, 0, 1], 0)), [0x22; 32]).unwrap();
    let udp_addr = udp_srv.local_addr().unwrap();
    let ws_srv = bind_ws_server(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
    let ws_addr = ws_srv.local_addr();

    let sim_cfg = SimulatedConfig {
        one_way_latency_ms: 25, // 50 ms RTT
        jitter_ms: 3,
        loss_per_10k: 100, // 1% packet loss
        ..SimulatedConfig::default()
    };
    let sim_net = SimulatedNetwork::new(sim_cfg, 0xCAFE_2026).unwrap();
    let sim_srv_addr = SocketAddr::from(([127, 0, 0, 1], 39_000));
    let sim_srv = simulated_udp_server(&sim_net, sim_srv_addr, 64, [0x33; 32]).unwrap();

    let mut mux = ServerIoMux::new();
    mux.push(udp_srv);
    mux.push(ws_srv);
    mux.push(sim_srv);

    server_rt.attach_net_server(
        Box::new(mux),
        NetServerConfig {
            net_aoi_radius: 1,
            max_datagrams_per_client_per_tick: 3,
            default_spawn_chunk: ChunkCoord::ZERO,
            default_spawn_local: Vec3::new(28.0, 0.9, 16.0), // 4m from chunk (1,0,0) boundary!
            ..NetServerConfig::default()
        },
    );
    if let Some(ref mut srv) = server_rt.net_server {
        srv.set_avatar_spawner(|world, player_id, _name| {
            let e = world
                .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
                .unwrap();
            world
                .insert_component(
                    e,
                    WorldTransform3d {
                        chunk: ChunkCoord::ZERO,
                        local_position: Vec3::new(28.0, 0.9, 10.0 + (player_id as f32) * 0.25),
                        ..Default::default()
                    },
                )
                .unwrap();
            world
                .insert_component(
                    e,
                    Mover3d {
                        grounded: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            world.insert_component(e, PlayerTag { player_id }).unwrap();
            e
        });
    }

    // 2. Connect 1 Native UDP EngineRuntime + 1 WebSocket EngineRuntime + 32 SimulatedNetwork UDP clients!
    let mut udp_client_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Client,
        tmp.path().to_path_buf(),
        manifest.clone(),
    )
    .unwrap();
    udp_client_rt.world_manager.update(
        &mut udp_client_rt.world,
        &[ChunkCoord::ZERO, ChunkCoord::new(1, 0, 0)],
    );
    udp_client_rt
        .world_manager
        .flush_all_pending_for_tests(&mut udp_client_rt.world);
    udp_client_rt
        .connect_net_client(&udp_addr.to_string(), "native-udp-hero")
        .unwrap();

    let mut ws_client_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Client,
        tmp.path().to_path_buf(),
        manifest.clone(),
    )
    .unwrap();
    ws_client_rt.world_manager.update(
        &mut ws_client_rt.world,
        &[ChunkCoord::ZERO, ChunkCoord::new(1, 0, 0)],
    );
    ws_client_rt
        .world_manager
        .flush_all_pending_for_tests(&mut ws_client_rt.world);
    ws_client_rt
        .connect_net_client(&format!("ws://{ws_addr}/game/ws"), "web-ws-hero")
        .unwrap();

    let mut sim_bots: Vec<(NetClient, mycelium_ecs::World, mycelium_sim::SimRunner)> =
        Vec::with_capacity(32);
    for idx in 0..32u16 {
        let cli_addr = SocketAddr::from(([127, 0, 0, 1], 45_000 + idx));
        let ep = simulated_udp_client(&sim_net, cli_addr, sim_srv_addr, 0, u64::from(idx + 100))
            .unwrap();
        let net_cli = NetClient::new(
            Box::new(ep),
            NetClientConfig {
                content_manifest_hash: server_rt.content_manifest_hash,
                player_name: format!("bot-{idx}"),
                ..NetClientConfig::default()
            },
        );
        let mut w = mycelium_ecs::World::new(manifest.world_seed, 60, SimRole::Client);
        w.apply_logic_module(logic_vtable()).unwrap();
        sim_bots.push((net_cli, w, mycelium_sim::SimRunner::new(60.0)));
    }

    // 3. Drive session: handshake -> walk across chunk (0,0,0) -> (1,0,0) -> send ClientIntents -> settle!
    let mut intents_sent = false;
    for tick in 0..160u64 {
        let walking = (35..95).contains(&tick);
        let walk_val = if walking { 1.0 } else { 0.0 };

        if let Some(pid) = udp_client_rt
            .net_client
            .as_ref()
            .and_then(NetClient::player_id)
        {
            udp_client_rt.world.set_players(&[pid]);
            udp_client_rt
                .world
                .set_player_action(pid, "move_x", walking, walk_val);
        }
        if let Some(pid) = ws_client_rt
            .net_client
            .as_ref()
            .and_then(NetClient::player_id)
        {
            ws_client_rt.world.set_players(&[pid]);
            ws_client_rt
                .world
                .set_player_action(pid, "move_x", walking, walk_val);
        }

        if !intents_sent
            && udp_client_rt
                .net_client
                .as_ref()
                .is_some_and(NetClient::is_joined)
            && ws_client_rt
                .net_client
                .as_ref()
                .is_some_and(NetClient::is_joined)
        {
            udp_client_rt
                .net_client
                .as_mut()
                .unwrap()
                .send_intent(tick, TriggerBeaconIntent { power: 3 });
            ws_client_rt
                .net_client
                .as_mut()
                .unwrap()
                .send_intent(tick, TriggerBeaconIntent { power: 4 });
            intents_sent = true;
        }

        let _ = server_rt.step_once();
        let _ = udp_client_rt.step_once();
        let _ = ws_client_rt.step_once();

        let now_ms = server_rt.net_now_ms;
        let fast_bot_spatial = EmptySpatialNavBackend { chunk_size: 32.0 };
        for (bot_cli, bot_world, bot_sim) in &mut sim_bots {
            bot_cli.step_tick(
                now_ms,
                NetInputFrame {
                    tick: bot_world.tick() + 1,
                    ..NetInputFrame::default()
                },
                bot_sim,
                bot_world,
                &fast_bot_spatial,
                &fast_bot_spatial,
            );
        }

        // Allow loopback OS sockets (UDP + TCP WebSocket) to deliver non-blocking frames
        if !(45..=130).contains(&tick) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    let connected = server_rt
        .net_server
        .as_ref()
        .unwrap()
        .telemetry()
        .connected_players;
    assert_eq!(
        connected, 34,
        "expected all 34 peers (UDP + WS + 32 sim) joined"
    );
    assert!(
        intents_sent,
        "UDP and WS clients must both complete handshake"
    );

    // Verify `ClientIntent` RPCs from both UDP (3) and WS (4) executed on authoritative server AND replicated back!
    assert_eq!(
        server_rt.world.get_component::<BeaconCounter>(beacon),
        Some(BeaconCounter { activations: 7 })
    );
    assert_eq!(
        udp_client_rt.world.get_component::<BeaconCounter>(beacon),
        Some(BeaconCounter { activations: 7 })
    );
    assert_eq!(
        ws_client_rt.world.get_component::<BeaconCounter>(beacon),
        Some(BeaconCounter { activations: 7 })
    );

    // Verify both UDP and WS predicted avatars crossed from chunk (0,0,0) into chunk (1,0,0) and match server!
    for (label, cli_rt) in [("udp", &udp_client_rt), ("ws", &ws_client_rt)] {
        let avatar = cli_rt
            .net_client
            .as_ref()
            .and_then(NetClient::avatar_entity)
            .expect("avatar assigned");
        let srv_wt = server_rt
            .world
            .get_component::<WorldTransform3d>(avatar)
            .expect("server avatar transform");
        let cli_wt = cli_rt
            .world
            .get_component::<WorldTransform3d>(avatar)
            .expect("client avatar transform");
        assert_eq!(
            srv_wt.chunk,
            ChunkCoord::new(1, 0, 0),
            "{label} avatar should have walked across chunk boundary into (1,0,0), got {srv_wt:?}"
        );
        let srv_pos = WorldPos3d::new(srv_wt.chunk, srv_wt.local_position);
        let cli_pos = WorldPos3d::new(cli_wt.chunk, cli_wt.local_position);
        let err_m = srv_pos.delta_to(cli_pos, 32.0).length();
        assert!(
            err_m < 0.01,
            "{label} client predicted avatar diverged from server by {err_m}m"
        );
    }

    // Verify client-local Presentation VFX entity exists on client with LOCAL_SLOT_BIT, never on server!
    let mut server_has_local = false;
    for (id, _) in collect_all_entities(&server_rt.world) {
        if id.is_local() {
            server_has_local = true;
        }
    }
    assert!(
        !server_has_local,
        "server must never hold LOCAL_SLOT_BIT entities"
    );
    assert!(
        collect_all_entities(&udp_client_rt.world)
            .iter()
            .any(|(id, _)| id.is_local()),
        "client must hold Presentation LOCAL_SLOT_BIT spark entity"
    );
}

#[test]
fn standalone_runtime_boots_from_game_bundle_with_zero_source_files() {
    let isolated_dir = tempfile::tempdir().unwrap();

    let engine_ron = r#"(
    title: "BundledStandaloneGame",
    chunk_size: 32,
    tick_hz: 60,
    sim_radius: 1,
    render_radius: 1,
    world_seed: 777,
)"#;
    let prefab_ron = r#"(
    slug: "obelisk",
    components: {
        "beacon_counter": (activations: 42),
    },
)"#;
    let region_ron = r#"(
    slug: "sanctuary",
    stamps: [
        (
            key: "plaza_pad",
            priority: 10,
            shape: Box3d(center: (16.0, 0.0, 16.0), half_extents: (8.0, 4.0, 8.0)),
            op: Flatten(target_y: 0.75, falloff: 1.0),
        ),
    ],
)"#;

    let bundle_bytes = build_test_bundle(&[
        ("engine.ron", engine_ron.as_bytes()),
        ("world/prefabs/obelisk.prefab.ron", prefab_ron.as_bytes()),
        ("world/regions/sanctuary.region.ron", region_ron.as_bytes()),
    ]);
    std::fs::write(isolated_dir.path().join(BUNDLE_FILENAME), &bundle_bytes).unwrap();

    // Directory has ONLY `game.bundle` — zero `engine.ron` and zero `world/` folder!
    assert!(!isolated_dir.path().join("engine.ron").exists());
    assert!(!isolated_dir.path().join("world").exists());

    let mut rt = EngineRuntime::new(
        logic_vtable(),
        SimRole::Standalone,
        isolated_dir.path().to_path_buf(),
    )
    .expect("boot standalone runtime solely from game.bundle");

    assert_eq!(rt.manifest.title, "BundledStandaloneGame");
    assert_eq!(rt.manifest.world_seed, 777);

    // Stream chunk (0,0,0) and verify bundled `.region.ron` Flatten(0.75) & `.prefab.ron` loaded cleanly!
    rt.world_manager.update(&mut rt.world, &[ChunkCoord::ZERO]);
    rt.world_manager.flush_all_pending_for_tests(&mut rt.world);

    let obelisk = rt
        .world_manager
        .prefabs
        .spawn_prefab("obelisk", &mut rt.world, &mut rt.world_manager.lineage)
        .expect("spawn bundled obelisk prefab");
    assert_eq!(
        rt.world.get_component::<BeaconCounter>(obelisk),
        Some(BeaconCounter { activations: 42 })
    );

    use mycelium_api::SpatialQueryBackend;
    let ground = rt
        .world_manager
        .ground_under3d(
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(16.0, 4.0, 16.0)),
            0.3,
            10.0,
            u32::MAX,
        )
        .expect("ground under bundled region stamp");
    assert!(
        (ground.point.local.y - 0.75).abs() < 0.05,
        "expected bundled sanctuary Flatten(0.75), got {}",
        ground.point.local.y
    );
}

#[test]
fn bare_ws_url_without_game_ws_suffix_joins_dual_net_server() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = RuntimeManifest {
        title: "BareWsConnect".into(),
        chunk_size: 32,
        tick_hz: 60,
        sim_radius: 1,
        render_radius: 1,
        world_seed: 69,
        ..RuntimeManifest::default()
    };

    let mut server_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Server,
        tmp.path().to_path_buf(),
        manifest.clone(),
    )
    .unwrap();
    let (_udp_addr, ws_addr) = server_rt
        .bind_dual_net_server(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            SocketAddr::from(([127, 0, 0, 1], 0)),
            [0x69; 32],
        )
        .unwrap();

    let mut client_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Client,
        tmp.path().to_path_buf(),
        manifest,
    )
    .unwrap();
    // Intentionally omit `/game/ws` suffix to verify `normalize_ws_url_for_protocol` appends it (`NET-2`).
    client_rt
        .connect_net_client(&format!("ws://{ws_addr}"), "web-sim")
        .unwrap();

    for _ in 0..80 {
        let _ = server_rt.step_once();
        let _ = client_rt.step_once();
        if client_rt
            .net_client
            .as_ref()
            .is_some_and(NetClient::is_joined)
            && client_rt
                .net_client
                .as_ref()
                .and_then(NetClient::avatar_entity)
                .is_some()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    assert!(
        client_rt
            .net_client
            .as_ref()
            .is_some_and(NetClient::is_joined),
        "bare ws://host:port client must join bind_dual_net_server via normalized /game/ws"
    );
    assert!(
        client_rt
            .net_client
            .as_ref()
            .and_then(NetClient::avatar_entity)
            .is_some(),
        "joined WebSocket client must receive its replicated avatar entity"
    );
}

fn collect_all_entities(world: &mycelium_ecs::World) -> Vec<(EntityId, mycelium_ecs::EntitySlot)> {
    let mut out = Vec::new();
    world.entities().collect_live_sorted(&mut out);
    out
}

fn align_up(v: u64, align: u64) -> u64 {
    let r = v % align;
    if r == 0 { v } else { v + (align - r) }
}

fn build_test_bundle(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|(p, _)| *p);

    let mut table_bytes = 16u64;
    for (p, _) in &sorted {
        table_bytes += 4 + (p.len() as u64) + 8 + 8 + 32;
    }
    let mut cursor = align_up(table_bytes, BUNDLE_ALIGNMENT);
    let mut offsets = Vec::with_capacity(sorted.len());
    for (_, data) in &sorted {
        let off = cursor;
        offsets.push(off);
        cursor = align_up(off + (data.len() as u64), BUNDLE_ALIGNMENT);
    }

    let mut out = Vec::with_capacity(cursor as usize);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    for ((path, data), &offset) in sorted.iter().zip(&offsets) {
        let pb = path.as_bytes();
        out.extend_from_slice(&(pb.len() as u32).to_le_bytes());
        out.extend_from_slice(pb);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(blake3::hash(data).as_bytes());
    }
    out.resize(align_up(table_bytes, BUNDLE_ALIGNMENT) as usize, 0);
    for (idx, (_, data)) in sorted.iter().enumerate() {
        assert_eq!(out.len() as u64, offsets[idx]);
        out.extend_from_slice(data);
        let next = align_up(out.len() as u64, BUNDLE_ALIGNMENT) as usize;
        out.resize(next, 0);
    }
    out
}
