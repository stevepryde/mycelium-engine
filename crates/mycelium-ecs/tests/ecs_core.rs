//! Core ECS integration tests: generational EntityId, hierarchy despawn, BLAKE3 digest determinism,
//! CoW `<1 ms` fork isolation, double-buffered events, ultra-large components, and MCP reflection.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use mycelium_api::prelude::*;
use mycelium_api::{ComponentBinding, LogicModuleHeader, LogicVTable, WorldHost};
use mycelium_ecs::{EntityQueryFilter, PageBacking, World};
use serde_json::json;

#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "pos_marker", replicated)]
#[repr(C)]
struct PosMarker {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Event)]
#[event(slug = "ping_event")]
#[repr(C)]
struct PingEvent {
    pub value: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "giant_payload")]
#[repr(C)]
struct GiantPayload {
    pub tag: u32,
    pub data: [u8; 70_000],
}

impl Default for GiantPayload {
    fn default() -> Self {
        Self {
            tag: 0,
            data: [0u8; 70_000],
        }
    }
}

fn step_pos_sys(ctx: &mut SystemCtx<'_>) {
    let dt = ctx.dt();
    let r = ctx.random_f32();
    ctx.for_each_pod_slice_mut::<PosMarker>(|_ids, slice| {
        for p in slice {
            p.x += dt + r * 0.001;
            p.y += 1.0;
        }
    });
}

fn emit_in_gameplay(ctx: &mut SystemCtx<'_>) {
    ctx.emit(PingEvent {
        value: ctx.tick() as i32,
    });
}

fn read_in_postsim(ctx: &mut SystemCtx<'_>) {
    let mut sum = 0i32;
    ctx.read_events::<PingEvent>(|ev| {
        sum += ev.value;
    });
    if sum > 0 {
        ctx.for_each_mut::<PosMarker>(|_id, p| {
            p.y += sum as f32;
        });
    }
}

static TEST_COMPONENTS: &[ComponentBinding] = &[
    ComponentBinding::of::<PosMarker>(),
    ComponentBinding::of::<GiantPayload>(),
];
static TEST_EVENTS: &[mycelium_api::schema::SchemaDescriptor] = &[PingEvent::SCHEMA];
static TEST_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("step_pos", step_pos_sys).in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("emit_ping", emit_in_gameplay).in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("read_ping", read_in_postsim).in_phase(SystemPhase::PostSim),
];

static TEST_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: TEST_COMPONENTS,
    events: TEST_EVENTS,
    tuners: &[],
    intents: &[],
    systems: TEST_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn fresh_world_registration_cannot_redirect_a_migrated_world_query() {
    static REORDERED: LogicVTable = LogicVTable {
        components: &[
            ComponentBinding::of::<GiantPayload>(),
            ComponentBinding::of::<PosMarker>(),
        ],
        ..TEST_VTABLE
    };
    let mut live = World::new(7, 60, SimRole::Standalone);
    live.apply_logic_module(&TEST_VTABLE).unwrap();
    let actor = live
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    live.insert_component(actor, PosMarker::default()).unwrap();
    live.apply_logic_module(&REORDERED).unwrap();
    let mut uninterrupted = live.fork();
    uninterrupted.step();
    let mut fresh = World::new(8, 60, SimRole::Standalone);
    fresh.apply_logic_module(&REORDERED).unwrap();

    live.step();
    assert_eq!(live.state_digest(), uninterrupted.state_digest());
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn world_is_send_sync() {
    assert_send_sync::<World>();
}

#[test]
fn generational_entity_reuse_and_recursive_hierarchy_despawn() {
    let mut world = World::new(7, 60, SimRole::Standalone);
    world.apply_logic_module(&TEST_VTABLE).unwrap();

    let root = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("root"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    let child_a = world
        .spawn_immediate(
            Some(root),
            EntityFlags::DEFAULT_ACTOR,
            Some("child_a"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    let child_b = world
        .spawn_immediate(
            Some(root),
            EntityFlags::DEFAULT_ACTOR,
            Some("child_b"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    let grandchild = world
        .spawn_immediate(
            Some(child_a),
            EntityFlags::DEFAULT_ACTOR,
            Some("grandchild"),
            LineageId::DYNAMIC,
        )
        .unwrap();

    world
        .insert_component(grandchild, PosMarker { x: 1.0, y: 2.0 })
        .unwrap();
    assert_eq!(world.entities().live_count(), 4);

    // Despawning root recursively removes all 4 entities.
    assert!(world.despawn_immediate(root));
    assert!(!world.is_alive(root));
    assert!(!world.is_alive(child_a));
    assert!(!world.is_alive(child_b));
    assert!(!world.is_alive(grandchild));
    assert!(!world.despawn_immediate(root));
    assert_eq!(world.entities().live_count(), 0);

    // Reusing freed slots bumps generation (> 1) so stale EntityIds remain invalid.
    let reused = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    assert!(reused.generation() > 1);
    assert!(!world.is_alive(root));
    assert!(!world.is_alive(grandchild));
    assert!(world.is_alive(reused));
}

#[test]
fn blake3_digest_determinism_and_cow_fork_isolation() {
    let build_world = || {
        let mut w = World::new(12345, 60, SimRole::Standalone);
        w.apply_logic_module(&TEST_VTABLE).unwrap();
        let mut ids = Vec::with_capacity(10_000);
        for i in 0..10_000 {
            let e = w
                .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
                .unwrap();
            w.insert_component(
                e,
                PosMarker {
                    x: i as f32,
                    y: (i * 2) as f32,
                },
            )
            .unwrap();
            ids.push(e);
        }
        (w, ids)
    };

    let (mut w1, _) = build_world();
    let (mut w2, ids2) = build_world();
    assert_eq!(w1.state_digest(), w2.state_digest());

    for _ in 0..10 {
        w1.step();
        w2.step();
    }
    assert_eq!(w1.state_digest(), w2.state_digest());

    // Fork w1 and verify page sharing before mutation, then CoW detachment of only touched pages.
    let parent_digest_before = w1.state_digest();
    let mut fork = w1.fork();
    assert_eq!(fork.state_digest(), parent_digest_before);

    // Count shared pages immediately after fork.
    let shared_pages_before: usize = fork
        .archetypes()
        .archetypes
        .iter()
        .flat_map(|a| a.pages.iter())
        .filter(|p| matches!(&p.data, PageBacking::Standard(arc) if Arc::strong_count(arc) > 1))
        .count();
    assert!(shared_pages_before > 0);

    // Mutate only 1 entity in the fork (first entity on first page).
    let target = ids2[0];
    fork.insert_component(
        target,
        PosMarker {
            x: 9999.0,
            y: -500.0,
        },
    )
    .unwrap();

    // Parent remains completely unaffected!
    assert_eq!(w1.state_digest(), parent_digest_before);
    assert_ne!(fork.state_digest(), parent_digest_before);

    // Other untouched pages in the fork still share their Arc<PageData> with the parent.
    let still_shared: usize = fork
        .archetypes()
        .archetypes
        .iter()
        .flat_map(|a| a.pages.iter())
        .filter(|p| matches!(&p.data, PageBacking::Standard(arc) if Arc::strong_count(arc) > 1))
        .count();
    assert!(still_shared > 0);
    assert!(still_shared < shared_pages_before);

    fork.step();
    assert_eq!(w1.state_digest(), parent_digest_before);
}

#[test]
fn events_clear_after_postsim_and_giant_components_work() {
    let mut world = World::new(9, 60, SimRole::Standalone);
    world.apply_logic_module(&TEST_VTABLE).unwrap();

    let e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("giant"),
            LineageId(7),
        )
        .unwrap();
    let mut giant = GiantPayload {
        tag: 77,
        ..Default::default()
    };
    giant.data[69_999] = 0xAB;
    world.insert_component(e, giant).unwrap();
    world
        .insert_component(e, PosMarker { x: 0.0, y: 0.0 })
        .unwrap();

    world.step();
    // Gameplay emitted PingEvent { value: 1 }, PostSim read it and added 1.0 to PosMarker.y!
    let pos = world.get_component::<PosMarker>(e).unwrap();
    assert!((pos.y - 2.0).abs() < 1e-5);

    // After PostSim, Gameplay-emitted PingEvent is cleared.
    let mut count = 0;
    world.read_events_raw(PingEvent::SCHEMA.slug_hash, &mut |_| count += 1);
    assert_eq!(count, 0);

    let loaded_giant = world.get_component::<GiantPayload>(e).unwrap();
    assert_eq!(loaded_giant.tag, 77);
    assert_eq!(loaded_giant.data[69_999], 0xAB);
}

#[test]
fn reflection_inspect_query_and_patch_rejects_nan() {
    let mut world = World::new(1, 60, SimRole::Standalone);
    world.apply_logic_module(&TEST_VTABLE).unwrap();

    let e = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("hero_1"),
            LineageId(42),
        )
        .unwrap();
    world
        .insert_component(e, PosMarker { x: 3.0, y: 4.0 })
        .unwrap();

    let found = world
        .query_entities_filtered(&EntityQueryFilter {
            required_components: vec!["pos_marker".into()],
            name: Some("hero_1".into()),
            lineage: Some(LineageId(42)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].entity, e.raw());

    world
        .patch_component_json(e, "pos_marker", &json!({ "x": 12.5 }))
        .unwrap();
    let pos = world.get_component::<PosMarker>(e).unwrap();
    assert_eq!(pos, PosMarker { x: 12.5, y: 4.0 });

    // Non-finite float / unknown field rejected cleanly.
    assert!(
        world
            .patch_component_json(e, "pos_marker", &json!({ "nonexistent": 1.0 }))
            .is_err()
    );
    assert!(
        world
            .patch_component_json(e, "pos_marker", &json!({ "x": null }))
            .is_err()
    );

    let inspected = world.inspect_entity_json(e).unwrap();
    assert_eq!(inspected["name"], json!("hero_1"));
    assert_eq!(inspected["components"]["pos_marker"]["x"], json!(12.5));
}
