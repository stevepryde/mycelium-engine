//! The core of Mycelium Engine: the world, its definitions, project loading
//! and hot reload, Nybl behaviour hosting and the fixed step.
//!
//! A game is content: RON definitions and Nybl behaviour scripts. This crate
//! loads it through a [`ContentSource`], holds persistent game state
//! in a [`World`], and advances that world one fixed
//! [`World::step`] at a time. It has no window, renderer, clock or socket,
//! and builds for `wasm32-unknown-unknown`.
//!
//! A world runs in one [`Role`]. An authoritative one turns its replicated
//! state into bytes ([`World::replicate`]) and a client world holds a copy
//! of it ([`World::apply_snapshot`]); [`wire`] holds the messages the two
//! exchange. No transport is named here.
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
mod codec;
mod defs;
mod diagnostics;
mod eval;
mod play_script;
mod players;
mod project;
mod reload;
mod replication;
pub mod ron;
mod script;
mod snapshot;
mod source;
mod step;
mod testing;
mod trace;
mod value;
pub mod wire;
mod wiring;
mod world;

pub use builtins::motion::Contact2d;
pub use builtins::spatial3d::{
    COLLIDER3D, GroundHit, MoveCapsuleResult, Raycast3dHit, WALK_SURFACE,
};
pub use bundle::{BUNDLE_FILE, content_hash, pack_bundle, unpack_bundle};
pub use defs::{
    ACTION_PRESSED, ACTION_RELEASED, AskDef, BehaviourDef, Definitions, ExportDef, FieldDef,
    FileKind, ModuleDef, Overrides, PLAYER_JOINED, PLAYER_LEFT, PrefabDef, PrefabNode, REMOVED,
    RecordDef, Role, SCENE_LOADED, SPAWNED, Settings, Side, TICK, TRANSFORM, TRANSFORM3D,
};
pub use diagnostics::{Diagnostic, DiagnosticKind};
pub use eval::{EvalError, Evaluated};
pub use play_script::{PLAY_SCRIPT_API, PlayScript, PlayTick};
pub use reload::{ReloadReport, Reloaded};
pub use replication::Update;
pub use script::{HOST_API, HostFunction};
#[cfg(not(target_arch = "wasm32"))]
pub use source::DiskSource;
pub use source::{ContentSource, MemorySource};
pub use step::Target;
pub use testing::{TEST_API, TestFailure, TestReport, TestResult, run_tests};
pub use trace::{
    TRACE_CAPACITY, TraceCause, TraceChange, TraceEvent, TraceHandler, TraceSend, TraceSpawn,
};
pub use value::{EntityId, FieldType, PlayerId, Value};
pub use wiring::{AskWiring, EventWiring, Wiring, WiringCycle, WiringStep};
pub use world::{
    Component, EntityInfo, MAX_SOUND_CUES, SoundCue, System, Transform, Transform3d, World,
};
