//! Hot-reload 3-way schema migration (`HOT-3`) and transactional `catch_unwind` panic rollback (`HOT-4`).

use std::sync::atomic::{AtomicU16, Ordering};

use mycelium_api::schema::{
    ComponentFlags, ComponentId, EntityFlags, FieldDescriptor, FieldKind, LineageId,
    SchemaDescriptor,
};
use mycelium_api::{
    Component, ComponentBinding, LogicModuleHeader, LogicVTable, SystemCtx, SystemDescriptor,
    SystemPhase, WorldHost,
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
