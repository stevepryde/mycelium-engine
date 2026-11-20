//! Helpers shared by the integration tests.
#![allow(dead_code)]

use mycelium_core::{
    ContentSource, Diagnostic, DiagnosticKind, DiskSource, EntityId, MemorySource, Role, Value,
    World,
};

/// In-memory content. A `game.ron` of all defaults is added unless one is
/// given.
pub fn source(files: &[(&str, &str)]) -> MemorySource {
    let mut source = MemorySource::new();
    if !files.iter().any(|(path, _)| *path == "game.ron") {
        source = source.with("game.ron", "()");
    }
    for (path, content) in files {
        source = source.with(path, *content);
    }
    source
}

/// A world loaded from in-memory files, with whatever it reported while
/// loading.
pub fn load(files: &[(&str, &str)]) -> (World, Vec<Diagnostic>) {
    let mut world = World::new(1);
    world.load_project(&source(files));
    let diagnostics = world.drain_diagnostics();
    (world, diagnostics)
}

/// As [`load`], for content that must load without a single failure. A
/// cycle in the event wiring is a note, not a failure.
pub fn load_clean(files: &[(&str, &str)]) -> World {
    let (world, mut diagnostics) = load(files);
    diagnostics.retain(|report| report.kind != DiagnosticKind::Wiring);
    assert_eq!(diagnostics, [], "the content should load cleanly");
    world
}

pub fn int(world: &World, id: EntityId, component: &str, field: &str) -> i64 {
    match world.field(id, component, field) {
        Some(Value::Int(value)) => *value,
        other => panic!("{component}.{field} of entity {id} is {other:?}, not an Int"),
    }
}

pub fn float(world: &World, id: EntityId, component: &str, field: &str) -> f64 {
    match world.field(id, component, field) {
        Some(Value::Float(value)) => *value,
        other => panic!("{component}.{field} of entity {id} is {other:?}, not a Float"),
    }
}

/// The only entity with `component`.
pub fn only(world: &World, component: &str) -> EntityId {
    let found: Vec<EntityId> = world.entities_with(&[component]).collect();
    assert_eq!(
        found.len(),
        1,
        "expected one entity with `{component}`, found {found:?}"
    );
    found[0]
}

/// The fixture game `tests/fixtures/<name>`, held in memory so that a test
/// can edit it.
pub fn fixture(name: &str) -> MemorySource {
    let root = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let disk = DiskSource::new(root);
    let mut source = MemorySource::new();
    for path in disk.list().unwrap() {
        source = source.with(&path, disk.read(&path).unwrap());
    }
    source
}

/// A world in `role` with `source` loaded, which must load cleanly.
pub fn world_in(role: Role, source: &MemorySource) -> World {
    let mut world = World::with_role(7, role);
    world.load_project(source);
    assert_eq!(world.drain_diagnostics(), [], "the content should load");
    world
}

/// What a world holds of replicated state: the tick, root and scene, and
/// every entity with its parent, children, behaviours and the values of
/// its replicated components. Each entity is written out, so that two are
/// equal only when every float is the same to the bit: `==` would take
/// -0.0 for 0.0.
pub type Replicated = (u64, EntityId, Option<EntityId>, Option<String>, Vec<String>);

pub fn replicated(world: &World) -> Replicated {
    let defs = world.definitions();
    let entities = world.entities().map(|id| {
        let mut info = world.entity_info(id).unwrap();
        // The prefab an entity was built from is the authority's business.
        info.prefab = None;
        info.components
            .retain(|name, _| defs.components[name].replicated);
        format!("{info:?}")
    });
    (
        world.tick(),
        world.root(),
        world.scene(),
        world.scene_name().map(str::to_string),
        entities.collect(),
    )
}
