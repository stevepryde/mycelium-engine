//! Multiplayer `PlaySoundEvent` replication tests (`CAP-4`, `NET-7`, `NET-8`):
//! - `replicated: true` spatial sound inside client AOI replicates once to `NetClient`'s `World`
//! - `replicated: true` spatial sound outside client AOI is culled
//! - `replicated: true` global 2D cue replicates regardless of position
//! - `replicated: false` cues stay local on client and are never sent by server
//! - `Predictor::reconcile` (`is_prediction_step == true`) neither double-triggers local cues nor
//!   erases newly received server sound cues.

use std::sync::atomic::{AtomicBool, Ordering};

use glam::Vec3;
use mycelium_api::prelude::*;
use mycelium_api::{EmptySpatialNavBackend, LogicModuleHeader, LogicVTable};
use mycelium_ecs::World;
use mycelium_sim::{
    NetClient, NetClientConfig, NetInputFrame, NetServer, NetServerConfig, SimRunner, memory_pair,
};

const CLIP_NEAR: AssetId = AssetId::from_path("assets/sfx/near_hit.wav");
const CLIP_FAR: AssetId = AssetId::from_path("assets/sfx/far_boom.wav");
const CLIP_GLOBAL: AssetId = AssetId::from_path("assets/sfx/round_start.wav");
const CLIP_SERVER_LOCAL: AssetId = AssetId::from_path("assets/sfx/server_debug.wav");
const CLIP_CLIENT_LOCAL: AssetId = AssetId::from_path("assets/sfx/ui_click.wav");
const CLIP_PREDICTED_STEP: AssetId = AssetId::from_path("assets/sfx/predicted_footstep.wav");

static SERVER_EMIT_BURST: AtomicBool = AtomicBool::new(false);
static CLIENT_EMIT_LOCAL: AtomicBool = AtomicBool::new(false);
static PREDICTED_EMIT_LOCAL: AtomicBool = AtomicBool::new(false);

fn authority_sound_system(ctx: &mut SystemCtx<'_>) {
    if SERVER_EMIT_BURST.swap(false, Ordering::SeqCst) {
        // 1. Inside client AOI (chunk 0,0,0) -> must replicate.
        ctx.emit(PlaySoundEvent::spatial(
            CLIP_NEAR,
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(18.0, 1.0, 16.0)),
            30.0,
            0.9,
        ));
        // 2. Outside client AOI (chunk 50,0,0, radius=1) -> must be culled.
        ctx.emit(PlaySoundEvent::spatial(
            CLIP_FAR,
            WorldPos3d::new(ChunkCoord::new(50, 0, 0), Vec3::new(4.0, 1.0, 4.0)),
            30.0,
            0.9,
        ));
        // 3. Global 2D replicated cue -> must replicate.
        ctx.emit(PlaySoundEvent::global_2d(CLIP_GLOBAL, 0.75).with_replicated(true));
        // 4. Local-only server cue -> must never replicate.
        ctx.emit(PlaySoundEvent::global_2d(CLIP_SERVER_LOCAL, 0.5));
    }
}

fn predicted_step_system(ctx: &mut SystemCtx<'_>) {
    // Move avatar gently and emit a local footstep once when toggled; during rollback replay
    // (`is_prediction_step == true`), `WorldHost::emit_event_raw` must suppress duplicate sounds.
    if PREDICTED_EMIT_LOCAL.load(Ordering::Relaxed) {
        ctx.emit(PlaySoundEvent::local_spatial(
            CLIP_PREDICTED_STEP,
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(16.0, 1.0, 16.0)),
            15.0,
            0.5,
        ));
    }
}

fn client_presentation_sound_system(ctx: &mut SystemCtx<'_>) {
    if CLIENT_EMIT_LOCAL.swap(false, Ordering::SeqCst) {
        // Local UI sound (replicated: false) -> plays immediately on client.
        ctx.emit(PlaySoundEvent::global_2d(CLIP_CLIENT_LOCAL, 0.6));
        // Mistakenly emitting `replicated: true` on client -> ignored locally so server owns it.
        ctx.emit(PlaySoundEvent::spatial(
            CLIP_FAR,
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::ZERO),
            10.0,
            0.5,
        ));
    }
}

static SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("authority_sound", authority_sound_system)
        .in_phase(SystemPhase::Gameplay)
        .in_domain(SystemDomain::Authority),
    SystemDescriptor::new("predicted_step", predicted_step_system)
        .in_phase(SystemPhase::PreSim)
        .in_domain(SystemDomain::Predicted),
    SystemDescriptor::new("client_pres_sound", client_presentation_sound_system)
        .in_phase(SystemPhase::PostSim)
        .in_domain(SystemDomain::Presentation),
];

static VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn server_replicates_in_aoi_and_global_sounds_and_culls_out_of_aoi_and_local_cues() {
    SERVER_EMIT_BURST.store(false, Ordering::SeqCst);
    CLIENT_EMIT_LOCAL.store(false, Ordering::SeqCst);
    PREDICTED_EMIT_LOCAL.store(false, Ordering::SeqCst);

    let (client_io, server_io) = memory_pair();
    let mut server = NetServer::new(
        Box::new(server_io),
        NetServerConfig {
            net_aoi_radius: 1,
            ..NetServerConfig::default()
        },
    );
    let mut client = NetClient::new(Box::new(client_io), NetClientConfig::default());

    let mut server_world = World::new(42, 60, SimRole::Server);
    let mut client_world = World::new(42, 60, SimRole::Client);
    server_world.apply_logic_module(&VTABLE).unwrap();
    client_world.apply_logic_module(&VTABLE).unwrap();

    let mut server_sim = SimRunner::new(60.0);
    let mut client_sim = SimRunner::new(60.0);
    let empty = EmptySpatialNavBackend::default();

    // Complete handshake + initial AOI enter so client avatar spawns at chunk (0,0,0).
    let mut now_ms = 0u64;
    for _ in 0..10 {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &empty, &empty);
        client.step_tick(
            now_ms,
            NetInputFrame::default(),
            &mut client_sim,
            &mut client_world,
            &empty,
            &empty,
        );
    }
    assert!(client.is_joined());
    assert!(client.avatar_entity().is_some());

    let mut client_cursor = client_world.sound_head_seq();

    // Trigger server burst + one client local UI cue.
    SERVER_EMIT_BURST.store(true, Ordering::SeqCst);
    CLIENT_EMIT_LOCAL.store(true, Ordering::SeqCst);

    for _ in 0..4 {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &empty, &empty);
        client.step_tick(
            now_ms,
            NetInputFrame::default(),
            &mut client_sim,
            &mut client_world,
            &empty,
            &empty,
        );
    }

    let mut received = Vec::new();
    client_cursor = client_world.read_sounds_since(client_cursor, |ev| received.push(ev));

    let clips: Vec<AssetId> = received.iter().map(|e| e.clip).collect();
    assert!(
        clips.contains(&CLIP_NEAR),
        "in-AOI replicated spatial sound must reach client, got {clips:?}"
    );
    assert!(
        clips.contains(&CLIP_GLOBAL),
        "replicated global 2D sound must reach client, got {clips:?}"
    );
    assert!(
        clips.contains(&CLIP_CLIENT_LOCAL),
        "local client Presentation cue must play locally, got {clips:?}"
    );
    assert!(
        !clips.contains(&CLIP_FAR),
        "out-of-AOI spatial sound (and client-emitted replicated sound) must be culled, got {clips:?}"
    );
    assert!(
        !clips.contains(&CLIP_SERVER_LOCAL),
        "non-replicated server cue must never replicate, got {clips:?}"
    );
    // Each sound plays exactly once.
    assert_eq!(clips.iter().filter(|&&c| c == CLIP_NEAR).count(), 1);
    assert_eq!(clips.iter().filter(|&&c| c == CLIP_GLOBAL).count(), 1);
    assert_eq!(clips.iter().filter(|&&c| c == CLIP_CLIENT_LOCAL).count(), 1);

    // Force a server-side avatar position correction (misprediction) while a server sound arrives
    // AND predicted system emits local cues -> verify reconciliation neither drops the server cue
    // nor double-triggers predicted cues during rollback replay.
    let server_avatar = server
        .collect_player_avatars_single()
        .expect("server avatar");
    let mut wt = server_world
        .get_component::<WorldTransform3d>(server_avatar)
        .unwrap();
    wt.local_position.x += 2.5;
    server_world.insert_component(server_avatar, wt).unwrap();

    SERVER_EMIT_BURST.store(true, Ordering::SeqCst);
    PREDICTED_EMIT_LOCAL.store(true, Ordering::Relaxed);

    let ticks = 3usize;
    for _ in 0..ticks {
        now_ms += 16;
        server.step_tick(now_ms, &mut server_sim, &mut server_world, &empty, &empty);
        client.step_tick(
            now_ms,
            NetInputFrame::default(),
            &mut client_sim,
            &mut client_world,
            &empty,
            &empty,
        );
    }
    PREDICTED_EMIT_LOCAL.store(false, Ordering::Relaxed);

    let mut post_reconcile = Vec::new();
    client_world.read_sounds_since(client_cursor, |ev| post_reconcile.push(ev.clip));

    assert_eq!(
        post_reconcile.iter().filter(|&&c| c == CLIP_NEAR).count(),
        1,
        "server sound arriving alongside misprediction reconciliation must survive restore_snapshot"
    );
    // Predicted step ran once per forward client tick (3 ticks), NOT extra times during rollback replay!
    let predicted_count = post_reconcile
        .iter()
        .filter(|&&c| c == CLIP_PREDICTED_STEP)
        .count();
    assert_eq!(
        predicted_count, ticks,
        "rollback prediction replay must emit 0 duplicate sounds (expected {ticks}, got {predicted_count})"
    );
}

trait NetServerTestExt {
    fn collect_player_avatars_single(&self) -> Option<EntityId>;
}

impl NetServerTestExt for NetServer {
    fn collect_player_avatars_single(&self) -> Option<EntityId> {
        let mut out = Vec::new();
        self.collect_player_avatars(&mut out);
        out.into_iter().next()
    }
}
