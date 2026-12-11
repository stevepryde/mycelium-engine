//! Hot-reload 3-way schema migration (`HOT-3`) and transactional `catch_unwind` panic rollback (`HOT-4`).

use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use mycelium_api::glam::Vec3;
use mycelium_api::schema::{
    ComponentFlags, ComponentId, EntityFlags, EntityId, FieldDescriptor, FieldKind, LineageId,
    SchemaDescriptor,
};
use mycelium_api::{
    Component, ComponentBinding, LogicModuleHeader, LogicVTable, SimRole, SystemCtx,
    SystemDescriptor, SystemDomain, SystemPhase, WorldHost, WorldTransform3d,
};
use mycelium_ecs::{StepOutcome, TraceFilter, TraceKind, World};

// --- Health v1: { hp: i32, alive: bool } ---

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct HealthV1 {
    pub hp: i32,
    pub alive: bool,
}

impl Default for HealthV1 {
    fn default() -> Self {
        Self {
            hp: 100,
            alive: true,
        }
    }
}

static HEALTH_V1_ID: AtomicU16 = AtomicU16::new(u16::MAX);
static HEALTH_V1_FIELDS: &[FieldDescriptor] = &[
    FieldDescriptor {
        name: "hp",
        kind: FieldKind::I32,
        offset: 0,
        size: 4,
        tune: None,
    },
    FieldDescriptor {
        name: "alive",
        kind: FieldKind::Bool,
        offset: 4,
        size: 1,
        tune: None,
    },
];

fn health_v1_default(buf: &mut [u8]) {
    buf.fill(0);
    buf[0..4].copy_from_slice(&100_i32.to_le_bytes());
    buf[4] = 1;
}

impl Component for HealthV1 {
    const SCHEMA: SchemaDescriptor = SchemaDescriptor::new(
        "health",
        8,
        4,
        ComponentFlags::REPLICATED,
        HEALTH_V1_FIELDS,
        health_v1_default,
        false,
    );
    fn cached_id() -> ComponentId {
        ComponentId(HEALTH_V1_ID.load(Ordering::Relaxed))
    }
    fn bind_id(id: ComponentId) {
        HEALTH_V1_ID.store(id.0, Ordering::Relaxed);
    }
    fn read_component_bytes(bytes: &[u8]) -> Self {
        Self {
            hp: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            alive: bytes[4] != 0,
        }
    }
    fn write_component_bytes(&self, bytes: &mut [u8]) {
        bytes.fill(0);
        bytes[0..4].copy_from_slice(&self.hp.to_le_bytes());
        bytes[4] = u8::from(self.alive);
    }
}

// --- Health v2: widened `hp: i64` (default 150) + added `armor: f32` (default 25.0) + `alive: bool` ---

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct HealthV2 {
    pub hp: i64,
    pub armor: f32,
    pub alive: bool,
}

impl Default for HealthV2 {
    fn default() -> Self {
        Self {
            hp: 150,
            armor: 25.0,
            alive: true,
        }
    }
}

static HEALTH_V2_ID: AtomicU16 = AtomicU16::new(u16::MAX);
static HEALTH_V2_FIELDS: &[FieldDescriptor] = &[
    FieldDescriptor {
        name: "hp",
        kind: FieldKind::I64,
        offset: 0,
        size: 8,
        tune: None,
    },
    FieldDescriptor {
        name: "armor",
        kind: FieldKind::F32,
        offset: 8,
        size: 4,
        tune: None,
    },
    FieldDescriptor {
        name: "alive",
        kind: FieldKind::Bool,
        offset: 12,
        size: 1,
        tune: None,
    },
];

fn health_v2_default(buf: &mut [u8]) {
    buf.fill(0);
    buf[0..8].copy_from_slice(&150_i64.to_le_bytes());
    buf[8..12].copy_from_slice(&25.0_f32.to_le_bytes());
    buf[12] = 1;
}

impl Component for HealthV2 {
    const SCHEMA: SchemaDescriptor = SchemaDescriptor::new(
        "health",
        16,
        8,
        ComponentFlags::REPLICATED,
        HEALTH_V2_FIELDS,
        health_v2_default,
        false,
    );
    fn cached_id() -> ComponentId {
        ComponentId(HEALTH_V2_ID.load(Ordering::Relaxed))
    }
    fn bind_id(id: ComponentId) {
        HEALTH_V2_ID.store(id.0, Ordering::Relaxed);
    }
    fn read_component_bytes(bytes: &[u8]) -> Self {
        let mut hp_arr = [0u8; 8];
        hp_arr.copy_from_slice(&bytes[0..8]);
        Self {
            hp: i64::from_le_bytes(hp_arr),
            armor: f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            alive: bytes[12] != 0,
        }
    }
    fn write_component_bytes(&self, bytes: &mut [u8]) {
        bytes.fill(0);
        bytes[0..8].copy_from_slice(&self.hp.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.armor.to_le_bytes());
        bytes[12] = u8::from(self.alive);
    }
}

// --- Temporary marker component to test removal detachment ---

#[derive(Clone, Copy, Debug, Default, PartialEq, mycelium_api::Component)]
#[component(slug = "temp_tag")]
#[repr(C)]
struct TempTag {
    pub code: u32,
}

fn mutate_before_panic_sys(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut::<HealthV1>(|_id, h| {
        h.hp -= 10;
    });
}

fn panicking_sys(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 2 {
        panic!("bad index in gameplay");
    }
}

fn fixed_sys(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut::<HealthV2>(|_id, h| {
        h.hp += 1;
    });
}

static V1_COMPONENTS: &[ComponentBinding] = &[
    ComponentBinding::of::<HealthV1>(),
    ComponentBinding::of::<TempTag>(),
];
static V1_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("mutate_before_panic", mutate_before_panic_sys)
        .in_phase(SystemPhase::Gameplay)
        .before(&["panicking_sys"]),
    SystemDescriptor::new("panicking_sys", panicking_sys).in_phase(SystemPhase::Gameplay),
];
static V1_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: V1_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: V1_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

static V2_COMPONENTS: &[ComponentBinding] = &[ComponentBinding::of::<HealthV2>()];
static V2_SYSTEMS: &[SystemDescriptor] =
    &[SystemDescriptor::new("fixed_sys", fixed_sys).in_phase(SystemPhase::Gameplay)];
static V2_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: V2_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: V2_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn three_way_migration_and_panic_rollback_recovery() {
    let mut world = World::new(11, 60, mycelium_api::SimRole::Standalone);
    world.trace_mut().set_enabled(true);
    world.apply_logic_module(&V1_VTABLE).unwrap();

    // Entity A: authored with default hp=100, untouched during gameplay -> upgrades to new default hp=150!
    let ent_untouched = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("untouched"),
            LineageId(1),
        )
        .unwrap();
    world
        .insert_authored_component(ent_untouched, HealthV1::default())
        .unwrap();
    world
        .insert_component(ent_untouched, TempTag { code: 5 })
        .unwrap();

    // Entity B: authored with default hp=100, then mutated in gameplay -> keeps mutated hp!
    let ent_mutated = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("mutated"),
            LineageId(1),
        )
        .unwrap();
    world
        .insert_authored_component(ent_mutated, HealthV1::default())
        .unwrap();

    // Tick 1: succeeds (both drop from 100 -> 90; restore ent_untouched back to 100 to test untouched rule).
    assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 1 });
    assert_eq!(world.get_component::<HealthV1>(ent_mutated).unwrap().hp, 90);
    world
        .insert_component(ent_untouched, HealthV1::default())
        .unwrap();

    // Tick 2: `mutate_before_panic` mutates HP, then `panicking_sys` panics!
    // Pre-tick digest MUST be restored exactly, and `panicking_sys` quarantined.
    let pre_panic_digest = world.state_digest();
    let outcome = world.step_transactional();
    match outcome {
        StepOutcome::Panicked {
            system_slug,
            message,
        } => {
            assert_eq!(system_slug, "panicking_sys");
            assert!(message.contains("bad index"));
        }
        other => panic!("expected panic rollback, got {other:?}"),
    }
    assert_eq!(world.tick(), 1);
    assert_eq!(world.state_digest(), pre_panic_digest);
    assert!(world.faulted_systems().contains("panicking_sys"));

    let panic_traces = world.trace().query(
        &TraceFilter {
            kind: Some(TraceKind::SystemPanicked),
            ..Default::default()
        },
        world.arena(),
    );
    assert_eq!(panic_traces.len(), 1);

    // Tick 3: quarantined `panicking_sys` is skipped so simulation keeps running cleanly!
    assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 2 });
    // `mutate_before_panic` ran on tick 2: ent_mutated 90 -> 80, ent_untouched 100 -> 90.
    // Restore ent_untouched back to its authored baseline (100) before V2 hot reload.
    world
        .insert_component(ent_untouched, HealthV1::default())
        .unwrap();
    assert_eq!(world.get_component::<HealthV1>(ent_mutated).unwrap().hp, 80);

    // Hot-swap V2: widens hp (i32 -> i64), adds armor=25.0, removes TempTag, clears fault quarantine!
    let report = world.apply_logic_module(&V2_VTABLE).unwrap();
    assert_eq!(report.migrated_components, vec!["health".to_string()]);
    assert_eq!(report.removed_components, vec!["temp_tag".to_string()]);
    assert!(world.faulted_systems().is_empty());

    let a_v2 = world.get_component::<HealthV2>(ent_untouched).unwrap();
    assert_eq!(a_v2.hp, 150);
    assert!((a_v2.armor - 25.0).abs() < 1e-6);
    assert!(a_v2.alive);

    let b_v2 = world.get_component::<HealthV2>(ent_mutated).unwrap();
    assert_eq!(b_v2.hp, 80);
    assert!((b_v2.armor - 25.0).abs() < 1e-6);
    assert!(b_v2.alive);

    // TempTag was detached from ent_untouched.
    assert!(world.component_id_by_slug("temp_tag").is_none());
    let inspected = world.inspect_entity_json(ent_untouched).unwrap();
    assert!(inspected["components"].get("temp_tag").is_none());

    // Fixed V2 system executes cleanly.
    assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 3 });
    assert_eq!(
        world.get_component::<HealthV2>(ent_untouched).unwrap().hp,
        151
    );
    assert_eq!(world.get_component::<HealthV2>(ent_mutated).unwrap().hp, 81);
}

// --- Imperative `ctx.spawn().with(...)` 3-way migration, prefab override hook,
//     ECS-12 query mutation tracing, and NET-9 Presentation domain write-trap regression tests ---

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct ActorStatsV1 {
    pub hp: i32,
    pub speed: f32,
}

impl Default for ActorStatsV1 {
    fn default() -> Self {
        Self {
            hp: 100,
            speed: 5.0,
        }
    }
}

static ACTOR_STATS_V1_ID: AtomicU16 = AtomicU16::new(u16::MAX);
static ACTOR_STATS_V1_FIELDS: &[FieldDescriptor] = &[
    FieldDescriptor {
        name: "hp",
        kind: FieldKind::I32,
        offset: 0,
        size: 4,
        tune: None,
    },
    FieldDescriptor {
        name: "speed",
        kind: FieldKind::F32,
        offset: 4,
        size: 4,
        tune: None,
    },
];

fn actor_stats_v1_default(buf: &mut [u8]) {
    buf.fill(0);
    buf[0..4].copy_from_slice(&100_i32.to_le_bytes());
    buf[4..8].copy_from_slice(&5.0_f32.to_le_bytes());
}

impl Component for ActorStatsV1 {
    const SCHEMA: SchemaDescriptor = SchemaDescriptor::new(
        "actor_stats",
        8,
        4,
        ComponentFlags::REPLICATED,
        ACTOR_STATS_V1_FIELDS,
        actor_stats_v1_default,
        false,
    );
    fn cached_id() -> ComponentId {
        ComponentId(ACTOR_STATS_V1_ID.load(Ordering::Relaxed))
    }
    fn bind_id(id: ComponentId) {
        ACTOR_STATS_V1_ID.store(id.0, Ordering::Relaxed);
    }
    fn read_component_bytes(bytes: &[u8]) -> Self {
        Self {
            hp: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            speed: f32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        }
    }
    fn write_component_bytes(&self, bytes: &mut [u8]) {
        bytes[0..4].copy_from_slice(&self.hp.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.speed.to_le_bytes());
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
struct ActorStatsV2 {
    pub hp: i64,
    pub speed: f32,
    pub shield: f32,
}

impl Default for ActorStatsV2 {
    fn default() -> Self {
        Self {
            hp: 200,
            speed: 7.5,
            shield: 10.0,
        }
    }
}

static ACTOR_STATS_V2_ID: AtomicU16 = AtomicU16::new(u16::MAX);
static ACTOR_STATS_V2_FIELDS: &[FieldDescriptor] = &[
    FieldDescriptor {
        name: "hp",
        kind: FieldKind::I64,
        offset: 0,
        size: 8,
        tune: None,
    },
    FieldDescriptor {
        name: "speed",
        kind: FieldKind::F32,
        offset: 8,
        size: 4,
        tune: None,
    },
    FieldDescriptor {
        name: "shield",
        kind: FieldKind::F32,
        offset: 12,
        size: 4,
        tune: None,
    },
];

fn actor_stats_v2_default(buf: &mut [u8]) {
    buf.fill(0);
    buf[0..8].copy_from_slice(&200_i64.to_le_bytes());
    buf[8..12].copy_from_slice(&7.5_f32.to_le_bytes());
    buf[12..16].copy_from_slice(&10.0_f32.to_le_bytes());
}

impl Component for ActorStatsV2 {
    const SCHEMA: SchemaDescriptor = SchemaDescriptor::new(
        "actor_stats",
        16,
        8,
        ComponentFlags::REPLICATED,
        ACTOR_STATS_V2_FIELDS,
        actor_stats_v2_default,
        false,
    );
    fn cached_id() -> ComponentId {
        ComponentId(ACTOR_STATS_V2_ID.load(Ordering::Relaxed))
    }
    fn bind_id(id: ComponentId) {
        ACTOR_STATS_V2_ID.store(id.0, Ordering::Relaxed);
    }
    fn read_component_bytes(bytes: &[u8]) -> Self {
        let mut hp_arr = [0u8; 8];
        hp_arr.copy_from_slice(&bytes[0..8]);
        Self {
            hp: i64::from_le_bytes(hp_arr),
            speed: f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            shield: f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
        }
    }
    fn write_component_bytes(&self, bytes: &mut [u8]) {
        bytes[0..8].copy_from_slice(&self.hp.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.speed.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.shield.to_le_bytes());
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, mycelium_api::Component)]
#[component(slug = "local_spark")]
#[repr(C)]
struct LocalSpark {
    pub drift_x: f32,
}

static SPAWNED_UNTOUCHED_RAW: AtomicU64 = AtomicU64::new(0);
static SPAWNED_MUTATED_RAW: AtomicU64 = AtomicU64::new(0);

fn imperative_spawn_and_damage_sys(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 1 {
        let e1 = ctx.spawn().with(ActorStatsV1::default()).id();
        let e2 = ctx.spawn().with(ActorStatsV1::default()).id();
        SPAWNED_UNTOUCHED_RAW.store(e1.raw(), Ordering::Relaxed);
        SPAWNED_MUTATED_RAW.store(e2.raw(), Ordering::Relaxed);
    } else if ctx.tick() == 2 {
        let target = EntityId::from_raw(SPAWNED_MUTATED_RAW.load(Ordering::Relaxed)).unwrap();
        ctx.for_each_mut::<ActorStatsV1>(|id, stats| {
            if id == target {
                stats.hp = 65;
            }
        });
    }
}

static STATS_V1_COMPONENTS: &[ComponentBinding] = &[ComponentBinding::of::<ActorStatsV1>()];
static STATS_V1_SYSTEMS: &[SystemDescriptor] = &[SystemDescriptor::new(
    "imperative_spawn_and_damage_sys",
    imperative_spawn_and_damage_sys,
)
.in_phase(SystemPhase::Gameplay)];
static STATS_V1_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: STATS_V1_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: STATS_V1_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

static STATS_V2_COMPONENTS: &[ComponentBinding] = &[ComponentBinding::of::<ActorStatsV2>()];
static STATS_V2_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: STATS_V2_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: &[],
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn imperative_spawn_migration_authored_override_hook_and_query_mutation_tracing() {
    SPAWNED_UNTOUCHED_RAW.store(0, Ordering::Relaxed);
    SPAWNED_MUTATED_RAW.store(0, Ordering::Relaxed);

    let mut world = World::new(23, 60, SimRole::Standalone);
    world.trace_mut().set_enabled(true);
    world.apply_logic_module(&STATS_V1_VTABLE).unwrap();

    // Also spawn a prefab-backed entity carrying LineageId(77) to verify `apply_logic_module_with_authored`.
    let boss_lineage = LineageId(77);
    let prefab_ent = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("boss"), boss_lineage)
        .unwrap();
    world
        .insert_authored_component(prefab_ent, ActorStatsV1::default())
        .unwrap();

    // Tick 1: imperatively spawns two entities via `ctx.spawn().with(ActorStatsV1::default())` (`old_authored == None`).
    assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 1 });
    let ent_untouched =
        EntityId::from_raw(SPAWNED_UNTOUCHED_RAW.load(Ordering::Relaxed)).expect("spawned e1");
    let ent_mutated =
        EntityId::from_raw(SPAWNED_MUTATED_RAW.load(Ordering::Relaxed)).expect("spawned e2");

    // Clear trace ring before tick 2 so we isolate `for_each_mut` query mutation tracing (`ECS-12`).
    world.trace_mut().clear();

    // Tick 2: `for_each_mut::<ActorStatsV1>` visits all 3 entities, mutating ONLY `ent_mutated.hp = 65`.
    assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 2 });
    assert_eq!(
        world.get_component::<ActorStatsV1>(ent_untouched).unwrap(),
        ActorStatsV1 {
            hp: 100,
            speed: 5.0
        }
    );
    assert_eq!(
        world.get_component::<ActorStatsV1>(ent_mutated).unwrap(),
        ActorStatsV1 { hp: 65, speed: 5.0 }
    );

    let mut_traces = world.trace().query(
        &TraceFilter {
            kind: Some(TraceKind::ComponentMutated),
            system: Some("imperative_spawn_and_damage_sys".into()),
            component: Some("actor_stats".into()),
            ..Default::default()
        },
        world.arena(),
    );
    assert_eq!(
        mut_traces.len(),
        1,
        "only the row whose bytes changed in for_each_mut should be traced: {mut_traces:?}"
    );
    assert_eq!(mut_traces[0].entity, Some(ent_mutated.raw()));
    assert_eq!(mut_traces[0].tick, 2);
    assert_eq!(mut_traces[0].phase, Some(SystemPhase::Gameplay));
    assert_ne!(mut_traces[0].old_sample_hex, mut_traces[0].new_sample_hex);

    // Hot-swap V2 using `apply_logic_module_with_authored`, overriding added `shield` to 95.0 on `boss_lineage`.
    let report = world
        .apply_logic_module_with_authored(&STATS_V2_VTABLE, |_entity, lineage, schema| {
            if lineage == boss_lineage && schema.slug == "actor_stats" {
                let mut bytes = vec![0u8; schema.size];
                ActorStatsV2 {
                    hp: 200,
                    speed: 7.5,
                    shield: 95.0,
                }
                .write_component_bytes(&mut bytes);
                Some(bytes)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(report.migrated_components, vec!["actor_stats".to_string()]);

    // 1. Imperatively spawned untouched entity upgrades BOTH default fields to V2 defaults!
    assert_eq!(
        world.get_component::<ActorStatsV2>(ent_untouched).unwrap(),
        ActorStatsV2 {
            hp: 200,
            speed: 7.5,
            shield: 10.0,
        }
    );
    // 2. Imperatively spawned partially-mutated entity preserves mutated `hp = 65` while upgrading untouched `speed` to 7.5!
    assert_eq!(
        world.get_component::<ActorStatsV2>(ent_mutated).unwrap(),
        ActorStatsV2 {
            hp: 65,
            speed: 7.5,
            shield: 10.0,
        }
    );
    // 3. Prefab entity receives the prefab override `shield = 95.0` on the newly added field!
    assert_eq!(
        world.get_component::<ActorStatsV2>(prefab_ent).unwrap(),
        ActorStatsV2 {
            hp: 200,
            speed: 7.5,
            shield: 95.0,
        }
    );
}

fn step_local_sparks_presentation_sys(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut_with1::<WorldTransform3d, LocalSpark>(|_id, wt, spark| {
        wt.local_position.x += spark.drift_x;
    });
}

static SPARK_COMPONENTS: &[ComponentBinding] = &[ComponentBinding::of::<LocalSpark>()];
static SPARK_SYSTEMS: &[SystemDescriptor] = &[SystemDescriptor::new(
    "step_local_sparks_presentation_sys",
    step_local_sparks_presentation_sys,
)
.in_phase(SystemPhase::PostSim)
.in_domain(SystemDomain::Presentation)];
static SPARK_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: SPARK_COMPONENTS,
    events: &[],
    tuners: &[],
    intents: &[],
    systems: SPARK_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn presentation_domain_mutates_world_transform3d_on_local_entities_and_traps_server_entities() {
    for role in [SimRole::Standalone, SimRole::Client] {
        let mut world = World::new(31, 60, role);
        world.apply_logic_module(&SPARK_VTABLE).unwrap();

        // Authoritative server entity with REPLICATED `WorldTransform3d` (no `LocalSpark`).
        let server_ent = EntityId::new(4, 1).unwrap();
        world
            .spawn_replicated_with_id(
                server_ent,
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("server_actor"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                server_ent,
                WorldTransform3d {
                    local_position: Vec3::new(10.0, 0.0, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();

        // Client-local (`LOCAL_SLOT_BIT`) spark entity with `WorldTransform3d` + `LocalSpark`.
        let local_spark =
            world.spawn_local_immediate(None, EntityFlags::DEFAULT_ACTOR, Some("spark"));
        assert!(local_spark.is_local());
        world
            .insert_component(
                local_spark,
                WorldTransform3d {
                    local_position: Vec3::new(1.0, 2.0, 3.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(local_spark, LocalSpark { drift_x: 4.5 })
            .unwrap();

        // Tick 1: `for_each_mut_with1::<WorldTransform3d, LocalSpark>` freely mutates `local_spark`
        // without falsely tripping on `server_ent`!
        assert_eq!(world.step_transactional(), StepOutcome::Ok { tick: 1 });
        assert_eq!(
            world
                .get_component::<WorldTransform3d>(local_spark)
                .unwrap()
                .local_position,
            Vec3::new(5.5, 2.0, 3.0)
        );
        assert_eq!(
            world
                .get_component::<WorldTransform3d>(server_ent)
                .unwrap()
                .local_position,
            Vec3::new(10.0, 0.0, 0.0)
        );

        // Now attach `LocalSpark` to `server_ent` so the Presentation write query matches a server entity:
        // must immediately trap with `NET-9 violation` and roll back!
        world
            .insert_component(server_ent, LocalSpark { drift_x: 99.0 })
            .unwrap();
        match world.step_transactional() {
            StepOutcome::Panicked {
                system_slug,
                message,
            } => {
                assert_eq!(system_slug, "step_local_sparks_presentation_sys");
                assert!(message.contains("NET-9 violation"), "got: {message}");
            }
            other => panic!("expected NET-9 trap in {role:?}, got {other:?}"),
        }
        assert_eq!(
            world
                .get_component::<WorldTransform3d>(server_ent)
                .unwrap()
                .local_position,
            Vec3::new(10.0, 0.0, 0.0)
        );
    }
}
