//! Tests for `PlaySoundEvent` schema roundtrip, `SoundEventRing` multi-phase / multi-tick capture,
//! transactional panic rollback, wrap-around & rewind cursors, and role / prediction routing (`CAP-4`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use glam::Vec3;
use mycelium_api::WorldHost;
use mycelium_api::prelude::*;
use mycelium_api::schema::{RawSymbolResolver, encode_component_json};
use mycelium_ecs::{SOUND_EVENT_RING_CAP, StepOutcome, World};
use serde_json::json;

static PANIC_IN_POST_SIM: AtomicBool = AtomicBool::new(false);
static INTRA_TICK_SEEN: AtomicUsize = AtomicUsize::new(0);

fn emit_pre_sim(ctx: &mut SystemCtx<'_>) {
    ctx.emit(PlaySoundEvent::global_2d(AssetId(10), 0.4));
}

fn emit_gameplay(ctx: &mut SystemCtx<'_>) {
    let pos = WorldPos3d::new(ChunkCoord::new(1, 0, -1), Vec3::new(3.0, 2.0, 1.0));
    ctx.emit(PlaySoundEvent::spatial(AssetId(20), pos, 25.0, 0.9));
}

fn emit_physics(ctx: &mut SystemCtx<'_>) {
    let pos = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(1.0, 0.0, 0.0));
    ctx.emit(PlaySoundEvent::local_spatial(AssetId(30), pos, 15.0, 0.7));
}

fn emit_post_sim(ctx: &mut SystemCtx<'_>) {
    let mut seen = 0usize;
    ctx.read_events::<PlaySoundEvent>(|_ev| {
        seen += 1;
    });
    INTRA_TICK_SEEN.store(seen, Ordering::Relaxed);
    ctx.emit(PlaySoundEvent::global_2d(AssetId(40), 0.5).with_replicated(true));
    if PANIC_IN_POST_SIM.load(Ordering::Relaxed) {
        panic!("simulated post_sim fault");
    }
}

export_game!(
    components: [],
    events: [],
    tuners: [],
    systems: [
        SystemDescriptor::new("emit_pre_sim", emit_pre_sim).in_phase(SystemPhase::PreSim),
        SystemDescriptor::new("emit_gameplay", emit_gameplay).in_phase(SystemPhase::Gameplay),
        SystemDescriptor::new("emit_physics", emit_physics).in_phase(SystemPhase::Physics),
        SystemDescriptor::new("emit_post_sim", emit_post_sim).in_phase(SystemPhase::PostSim),
    ],
    procgen: [],
    probes: [],
);

#[test]
fn play_sound_event_roundtrips_bytes_and_json_and_preregisters_in_world() {
    let world = World::new(1, 60, SimRole::Standalone);
    assert!(
        world
            .events()
            .schema_by_hash(PlaySoundEvent::SCHEMA.slug_hash)
            .is_some(),
        "PlaySoundEvent must be pre-registered in World::new"
    );

    let pos = WorldPos3d::new(ChunkCoord::new(5, -2, 9), Vec3::new(1.5, 2.5, 3.5));
    let ev = PlaySoundEvent::spatial(AssetId::from_path("assets/sfx/boom.wav"), pos, 32.0, 0.85);
    assert_eq!(ev.world_pos(), Some(pos));
    assert!(ev.spatial);
    assert!(ev.replicated);

    let local_2d = PlaySoundEvent::global_2d(AssetId(7), 0.6);
    assert_eq!(local_2d.world_pos(), None);
    assert!(!local_2d.spatial);
    assert!(!local_2d.replicated);

    let mut bytes = vec![0u8; PlaySoundEvent::SCHEMA.size];
    ev.write_event_bytes(&mut bytes);
    let decoded = PlaySoundEvent::read_event_bytes(&bytes);
    assert_eq!(decoded, ev);

    let encoded_json = encode_component_json(&PlaySoundEvent::SCHEMA, &bytes, &RawSymbolResolver);
    assert_eq!(
        encoded_json,
        json!({
            "clip": AssetId::from_path("assets/sfx/boom.wav").0,
            "chunk": [5, -2, 9],
            "local_position": [1.5, 2.5, 3.5],
            "volume": 0.85_f32,
            "range": 32.0_f32,
            "spatial": true,
            "replicated": true,
        })
    );
}

#[test]
fn sound_event_ring_captures_all_phases_across_ticks_while_event_queue_clears() {
    PANIC_IN_POST_SIM.store(false, Ordering::Relaxed);
    INTRA_TICK_SEEN.store(0, Ordering::Relaxed);

    let mut world = World::new(7, 60, SimRole::Standalone);
    world.apply_logic_module(logic_vtable()).unwrap();

    world.step();
    assert_eq!(
        INTRA_TICK_SEEN.load(Ordering::Relaxed),
        3,
        "PostSim must see PreSim + Gameplay + Physics events intra-tick"
    );

    // After PostSim finishes, intra-tick PreSim/Gameplay/Physics events were cleared; only PostSim's
    // event remains in prev for the next tick's PreSim, and after a silent tick it clears too.
    let mut raw_after_tick1 = 0usize;
    world.read_events_raw(PlaySoundEvent::SCHEMA.slug_hash, &mut |_| {
        raw_after_tick1 += 1;
    });
    assert_eq!(raw_after_tick1, 1);

    world.step();

    // Two independent consumers read all 8 sounds across 2 ticks without stealing from each other.
    let mut consumer_a = Vec::new();
    let cursor_a = world.read_sounds_since(0, |ev| consumer_a.push(ev.clip));
    assert_eq!(
        consumer_a,
        vec![
            AssetId(10),
            AssetId(20),
            AssetId(30),
            AssetId(40),
            AssetId(10),
            AssetId(20),
            AssetId(30),
            AssetId(40),
        ]
    );
    assert_eq!(cursor_a, 8);

    let mut consumer_b = Vec::new();
    let cursor_b = world.read_sounds_since(0, |ev| consumer_b.push(ev.clip));
    assert_eq!(consumer_b, consumer_a);
    assert_eq!(cursor_b, 8);

    // Calling again at cursor yields zero duplicates.
    let mut again = 0usize;
    assert_eq!(world.read_sounds_since(cursor_a, |_| again += 1), 8);
    assert_eq!(again, 0);

    // Transactional panic rolls back emitted sounds from the failed tick.
    PANIC_IN_POST_SIM.store(true, Ordering::Relaxed);
    let outcome = world.step_transactional();
    assert!(matches!(outcome, StepOutcome::Panicked { .. }));
    PANIC_IN_POST_SIM.store(false, Ordering::Relaxed);
    assert_eq!(world.sound_head_seq(), 8);
    let mut after_panic = 0usize;
    assert_eq!(world.read_sounds_since(cursor_a, |_| after_panic += 1), 8);
    assert_eq!(after_panic, 0);
}

#[test]
fn sound_event_ring_handles_role_routing_prediction_suppression_wrap_and_rewind() {
    // 1. Server role records only `replicated: true`.
    let mut server = World::new(1, 60, SimRole::Server);
    {
        let mut ctx = SystemCtx::new(&mut server);
        ctx.emit(PlaySoundEvent::global_2d(AssetId(1), 1.0)); // local -> ignored
        ctx.emit(PlaySoundEvent::global_2d(AssetId(2), 1.0).with_replicated(true));
        ctx.emit(PlaySoundEvent::spatial(
            AssetId(3),
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::X),
            20.0,
            0.8,
        ));
        ctx.emit(PlaySoundEvent::global_2d(AssetId::NONE, 1.0).with_replicated(true));
    }
    let mut server_clips = Vec::new();
    server.read_sounds_since(0, |ev| server_clips.push(ev.clip));
    assert_eq!(server_clips, vec![AssetId(2), AssetId(3)]);

    // 2. Client role records only `replicated: false`, and suppresses everything during prediction rollback.
    let mut client = World::new(1, 60, SimRole::Client);
    {
        let mut ctx = SystemCtx::new(&mut client);
        ctx.emit(PlaySoundEvent::global_2d(AssetId(10), 1.0)); // local -> recorded
        ctx.emit(PlaySoundEvent::spatial(
            AssetId(11),
            WorldPos3d::new(ChunkCoord::ZERO, Vec3::X),
            20.0,
            0.8,
        )); // replicated -> ignored locally on client
    }
    client.set_prediction_step(true);
    {
        let mut ctx = SystemCtx::new(&mut client);
        ctx.emit(PlaySoundEvent::global_2d(AssetId(12), 1.0)); // suppressed during prediction!
    }
    client.set_prediction_step(false);
    let mut client_clips = Vec::new();
    let c_head = client.read_sounds_since(0, |ev| client_clips.push(ev.clip));
    assert_eq!(client_clips, vec![AssetId(10)]);
    assert_eq!(c_head, 1);

    // 3. Rewind snapshot pulls cursor back when `after_seq > head_seq`.
    let snap_early = client.snapshot();
    for i in 100..110_u64 {
        client.push_replicated_sound(PlaySoundEvent::global_2d(AssetId(i), 0.5));
    }
    let late_cursor = client.sound_head_seq();
    assert_eq!(late_cursor, 11);

    client.restore_snapshot(&snap_early);
    assert_eq!(client.sound_head_seq(), 1);
    let mut visited = 0usize;
    let rewound_cursor = client.read_sounds_since(late_cursor, |_| visited += 1);
    assert_eq!(visited, 0);
    assert_eq!(rewound_cursor, 1);

    // New sound after rewind is visible from the resynchronized cursor.
    client.push_replicated_sound(PlaySoundEvent::global_2d(AssetId(999), 0.7));
    let mut post_rewind = Vec::new();
    client.read_sounds_since(rewound_cursor, |ev| post_rewind.push(ev.clip));
    assert_eq!(post_rewind, vec![AssetId(999)]);

    // 4. Wrap-around beyond SOUND_EVENT_RING_CAP retains only the newest SOUND_EVENT_RING_CAP items.
    let mut burst = World::new(2, 60, SimRole::Standalone);
    let total = (SOUND_EVENT_RING_CAP as u64) + 25;
    for i in 1..=total {
        burst.push_replicated_sound(PlaySoundEvent::global_2d(AssetId(i), 0.5));
    }
    let mut drained = Vec::new();
    let head = burst.read_sounds_since(0, |ev| drained.push(ev.clip.0));
    assert_eq!(head, total);
    assert_eq!(drained.len(), SOUND_EVENT_RING_CAP);
    assert_eq!(drained[0], 26);
    assert_eq!(*drained.last().unwrap(), total);
}
