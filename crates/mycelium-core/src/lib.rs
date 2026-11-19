//! The core of Mycelium Engine: the world, its definitions, project loading
//! and hot reload, Nybl behaviour hosting and the fixed step.
//!
//! A game is content: RON definitions and Nybl behaviour scripts. This crate
//! loads it through a [`ContentSource`], holds every bit of persistent state
//! as component data in a [`World`], and advances that world one fixed
//! [`World::step`] at a time. It has no window, renderer, clock or socket,
//! and builds for `wasm32-unknown-unknown`.
//!
//! Around the world sit the tools an agent checks its work with: snapshot
//! and restore ([`World::snapshot`]), game tests ([`run_tests`]), evaluating
//! a snippet against the live world ([`World::eval`]) and the trace of
//! recent events and handlers ([`World::trace`]).
//!
//! `README.md` beside this crate is the reference for file naming and
//! formats, the handler signature, the script host API, the step order,
//! what a reload does, and those tools.

pub mod builtins;
mod bundle;
mod defs;
mod diagnostics;
mod eval;
mod project;
mod reload;
pub mod ron;
mod script;
mod snapshot;
mod source;
mod step;
mod testing;
mod trace;
mod value;
mod wiring;
mod world;

pub use bundle::{BUNDLE_FILE, pack_bundle, unpack_bundle};
pub use defs::{
    ACTION_PRESSED, ACTION_RELEASED, AskDef, BehaviourDef, Definitions, FieldDef, FileKind,
    ModuleDef, Overrides, PrefabDef, PrefabNode, REMOVED, RecordDef, SCENE_LOADED, SPAWNED,
    Settings, TICK, TRANSFORM,
};
pub use diagnostics::{Diagnostic, DiagnosticKind};
pub use eval::{EvalError, Evaluated};
pub use reload::{ReloadReport, Reloaded};
pub use script::{HOST_API, HostFunction};
#[cfg(not(target_arch = "wasm32"))]
pub use source::DiskSource;
pub use source::{ContentSource, MemorySource};
pub use step::Target;
pub use testing::{TEST_API, TestFailure, TestReport, TestResult, run_tests};
pub use trace::{
    TRACE_CAPACITY, TraceCause, TraceChange, TraceEvent, TraceHandler, TraceSend, TraceSpawn,
};
pub use value::{EntityId, FieldType, Value};
pub use wiring::{AskWiring, EventWiring, Wiring, WiringCycle, WiringStep};
pub use world::{Component, EntityInfo, System, Transform, World};
