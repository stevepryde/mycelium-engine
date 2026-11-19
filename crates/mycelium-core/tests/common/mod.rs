//! Helpers shared by the integration tests.
#![allow(dead_code)]

use mycelium_core::{Diagnostic, DiagnosticKind, EntityId, MemorySource, Value, World};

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
