//! Hosting behaviour scripts on the Nybl tree-walker.
//!
//! One [`Script`] is one behaviour file and one Nybl instance, shared by
//! every entity the behaviour is attached to. A handler is a pure function
//! of what it is given: it receives its entity's components and the event
//! payload as values, returns the components, and asks for everything else
//! through host functions that only record a request. Nothing reaches the
//! world until the handler has returned normally.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use nybl::parser::StmtKind;
use nybl::{
    InstanceGroup, NyblError, NyblHost, NyblInstance, NyblLimits, PreparedEntry, ReplSession, Stmt,
    StructShape, Value as Nv,
};
use serde::Serialize;
use serde_json::Value as Json;
use sgl_core::SplitMix64;

use crate::defs::{
    AskDef, BehaviourDef, Definitions, ExportDef, FileKind, ModuleDef, Overrides, RecordDef, Role,
    Settings, Side,
};
use crate::diagnostics::Diagnostic;
use crate::project::Files;
use crate::step::{Queued, Target};
use crate::value::{EntityId, FieldType, PlayerId, Value};
use crate::wiring::{self, FileWiring, Program};
use crate::world::{SoundCue, State, WorldCaches, find_descendant_in};

/// The loaded behaviour scripts, by behaviour name. Each sits in a cell so
/// that a running script can put an ask that another script answers.
pub(crate) type Scripts = BTreeMap<String, RefCell<Script>>;

/// Tracked memory a world's scripts may hold together: what they keep
/// between calls, and what the running call and the answers nested in it
/// hold.
const MAX_MEMORY: usize = 16 * 1024 * 1024;

/// Bytes of printed text, requests and reports one top-level call may
/// queue. The host holds these as copies, outside Nybl's memory account.
pub(crate) const MAX_QUEUED: usize = MAX_MEMORY;

/// Nybl's budget for nested code, shared by a handler and the answers
/// nested in it. Each active function call charges the nesting depth of its
/// body, so this is what bounds how deep calls and asks may go, and with
/// them the native stack the scripts use. Nybl also stops at 64 active
/// calls across them, whatever the budget.
///
/// The costliest code measured was a chain of answers that each only ask
/// the next, about 15 KiB of stack per answer in an unoptimised build. At
/// 192 that took 0.5 MiB of a stepping world's stack unoptimised and
/// 0.2 MiB optimised, and a single script recursing through the shapes
/// Nybl finds costliest took 0.35 and 0.17 MiB (arm64 macOS). That leaves
/// half of a 1 MiB thread, the Windows main thread, to the app below.
const MAX_NESTING: u32 = 192;

/// The module path Nybl records for structs the engine makes.
const ENGINE_MODULE: &str = "mycelium";

/// Stands in `Host::running` for a caller that is not a behaviour: an eval
/// snippet or a game test.
const OUTSIDE: &str = "";

/// The host functions that would change the world, which a script may not
/// call while it answers an ask. The random stream's position is part of
/// the world.
const CHANGES_THE_WORLD: [&str; 15] = [
    "random",
    "random_range",
    "random_int",
    "spawn",
    "spawn_child",
    "remove",
    "send",
    "send_to",
    "set",
    "set_visible",
    "set_enabled",
    "load_scene",
    "set_var",
    "play_sound",
    "play_sound_at",
];

/// Whether `name` is a host function that would change the world.
pub(crate) fn changes_the_world(name: &str) -> bool {
    CHANGES_THE_WORLD.contains(&name)
}

/// One function a script can call.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct HostFunction {
    pub name: &'static str,
    pub signature: &'static str,
    pub description: &'static str,
}

/// The host API: everything a behaviour script can reach beyond the Nybl
/// language itself.
pub const HOST_API: &[HostFunction] = &[
    HostFunction {
        name: "components",
        signature: "components(name, ...)",
        description: "Declare the components this behaviour's handlers receive in `me`. Call once, at the top of the script.",
    },
    HostFunction {
        name: "side",
        signature: "side(name)",
        description: "Declare where this behaviour runs: \"authority\" (standalone and server; what a script that says nothing gets), \"presentation\" (standalone and client) or \"any\" (every role). Call once, at the top of the script.",
    },
    HostFunction {
        name: "export_var",
        signature: "export_var(name, type, default)",
        description: "Declare a typed engine variable at behaviour load, shared by its entities in this process. For example: export_var(\"speed\", \"Float\", 2.5).",
    },
    HostFunction {
        name: "get_var",
        signature: "get_var(name) -> value",
        description: "Read this behaviour's exported variable, including writes earlier in this handler.",
    },
    HostFunction {
        name: "set_var",
        signature: "set_var(name, value)",
        description: "Set this behaviour's exported variable. Writes commit when the handler succeeds.",
    },
    HostFunction {
        name: "time",
        signature: "time() -> Float",
        description: "Simulated seconds since the world began.",
    },
    HostFunction {
        name: "dt",
        signature: "dt() -> Float",
        description: "The length of one step, in seconds.",
    },
    HostFunction {
        name: "tick",
        signature: "tick() -> Int",
        description: "The number of the current step, starting at 1.",
    },
    HostFunction {
        name: "random",
        signature: "random() -> Float",
        description: "The next value of the world's seeded random stream, in [0, 1).",
    },
    HostFunction {
        name: "random_range",
        signature: "random_range(low, high) -> Float",
        description: "A random float in [low, high).",
    },
    HostFunction {
        name: "random_int",
        signature: "random_int(low, high) -> Int",
        description: "A random integer in [low, high): `high` is excluded.",
    },
    HostFunction {
        name: "vec2",
        signature: "vec2(x, y) -> Vec2",
        description: "A Vec2 value, with fields `x` and `y`.",
    },
    HostFunction {
        name: "vec3",
        signature: "vec3(x, y, z) -> Vec3",
        description: "A Vec3 value, with fields `x`, `y` and `z`.",
    },
    HostFunction {
        name: "root",
        signature: "root() -> Int",
        description: "The id of the root entity, which outlives scene changes.",
    },
    HostFunction {
        name: "scene",
        signature: "scene() -> Int or none",
        description: "The id of the entity the current scene was loaded as.",
    },
    HostFunction {
        name: "parent",
        signature: "parent(id) -> Int or none",
        description: "The id of an entity's parent.",
    },
    HostFunction {
        name: "children",
        signature: "children(id) -> [Int]",
        description: "The ids of an entity's children, in the order they were added, without any that have been removed.",
    },
    HostFunction {
        name: "get",
        signature: "get(id, component) -> component or none",
        description: "Another entity's component as it is now, or none if the entity is gone or lacks it. A copy: changing it changes nothing.",
    },
    HostFunction {
        name: "find",
        signature: "find(component, ...) -> [Int]",
        description: "The ids of every entity that has all the named components, in ascending order.",
    },
    HostFunction {
        name: "spawn",
        signature: "spawn(prefab, overrides?) -> Int",
        description: "Ask for a new entity from a prefab, as a child of the scene. Returns its id now; it exists once this handler returns. `overrides` is `{component: {field: value}}`.",
    },
    HostFunction {
        name: "spawn_child",
        signature: "spawn_child(parent_id, prefab, overrides?) -> Int",
        description: "As `spawn`, as a child of the given entity, which may be one this call has just spawned.",
    },
    HostFunction {
        name: "remove",
        signature: "remove(id)",
        description: "Ask for an entity and its children to be removed once this handler returns.",
    },
    HostFunction {
        name: "send",
        signature: "send(event, payload?)",
        description: "Queue an event for every entity. `payload` is `{field: value}`; fields left out take their declared defaults. Only an event the game declares can be sent, not one the engine declares.",
    },
    HostFunction {
        name: "send_to",
        signature: "send_to(id, event, payload?)",
        description: "Queue an event for one entity.",
    },
    HostFunction {
        name: "set",
        signature: "set(id, component, field, value)",
        description: "Ask for one field of another entity's component to change once this handler returns.",
    },
    HostFunction {
        name: "load_scene",
        signature: "load_scene(prefab)",
        description: "Ask for the scene to be replaced when the next step starts.",
    },
    HostFunction {
        name: "ask",
        signature: "ask(id, ask, params?) -> answer",
        description: "Put a declared ask to one entity and get its answer now. `params` is `{field: value}`. The declared default comes back when no behaviour on the entity answers. The ask name must be a string literal.",
    },
    HostFunction {
        name: "action_held",
        signature: "action_held(action, player?) -> Bool",
        description: "Whether a player holds an input action declared in game.ron. Without `player`, or with 0: whether any player does.",
    },
    HostFunction {
        name: "action_value",
        signature: "action_value(action, player?) -> Float",
        description: "The analog value of a player's input action, from 0 to 1: 1 or 0 for a key or button, the deflection for half a stick axis. Without `player`, or with 0: the largest value any player gives it.",
    },
    HostFunction {
        name: "players",
        signature: "players() -> [Int]",
        description: "The numbers of the players, ascending: the local player (1) in a standalone game, every connected player on a server, and on a client only its own.",
    },
    HostFunction {
        name: "child_named",
        signature: "child_named(id, name) -> Int or none",
        description: "The id of the first direct live child of `id` whose authored name is `name`, or none.",
    },
    HostFunction {
        name: "find_descendant",
        signature: "find_descendant(id, name) -> Int or none",
        description: "The id of the first live descendant of `id` (breadth-first, excluding `id`) whose authored name is `name`, or none.",
    },
    HostFunction {
        name: "entity_name",
        signature: "entity_name(id) -> Str",
        description: "The authored name of entity `id`, or \"\" if unnamed or gone.",
    },
    HostFunction {
        name: "singleton",
        signature: "singleton(name) -> Int or none",
        description: "The id of the live entity named `name` (preferring persistent, then lowest id), falling back to the lowest live entity carrying component `name`, or none.",
    },
    HostFunction {
        name: "world_position",
        signature: "world_position(id) -> Vec3",
        description: "World-space position of `id` as a Vec3 (with z = 0 for 2D entities).",
    },
    HostFunction {
        name: "world_rotation",
        signature: "world_rotation(id) -> Vec3",
        description: "World-space intrinsic XYZ Euler rotation of `id` in radians (or (0, 0, rot) for 2D entities).",
    },
    HostFunction {
        name: "is_visible",
        signature: "is_visible(id) -> Bool",
        description: "Effective visibility of `id`: true iff `id` and all its ancestors are visible, enabled and live.",
    },
    HostFunction {
        name: "is_enabled",
        signature: "is_enabled(id) -> Bool",
        description: "Effective enabled state of `id`: true iff `id` and all its ancestors are enabled and live.",
    },
    HostFunction {
        name: "set_visible",
        signature: "set_visible(id, visible)",
        description: "Ask for entity `id`'s local visibility flag to change once this handler returns.",
    },
    HostFunction {
        name: "set_enabled",
        signature: "set_enabled(id, enabled)",
        description: "Ask for entity `id`'s local enabled flag to change once this handler returns.",
    },
    HostFunction {
        name: "atan2",
        signature: "atan2(y, x) -> Float",
        description: "Four-quadrant arctangent of `y / x` in radians.",
    },
    HostFunction {
        name: "asin",
        signature: "asin(x) -> Float",
        description: "Arcsine of `x` in radians, for `x` in [-1, 1].",
    },
    HostFunction {
        name: "acos",
        signature: "acos(x) -> Float",
        description: "Arccosine of `x` in radians, for `x` in [-1, 1].",
    },
    HostFunction {
        name: "atan",
        signature: "atan(x) -> Float",
        description: "Arctangent of `x` in radians.",
    },
    HostFunction {
        name: "dot",
        signature: "dot(a, b) -> Float",
        description: "Dot product of two Vec2 or two Vec3 values.",
    },
    HostFunction {
        name: "cross",
        signature: "cross(a, b) -> Vec3",
        description: "Cross product of two Vec3 values.",
    },
    HostFunction {
        name: "length",
        signature: "length(v) -> Float",
        description: "Euclidean length of a Vec2 or Vec3.",
    },
    HostFunction {
        name: "length_sq",
        signature: "length_sq(v) -> Float",
        description: "Squared Euclidean length of a Vec2 or Vec3.",
    },
    HostFunction {
        name: "normalize",
        signature: "normalize(v) -> Vec2 | Vec3",
        description: "Unit vector in the direction of `v`, or the zero vector of the same dimension if length is 0.",
    },
    HostFunction {
        name: "distance",
        signature: "distance(a, b) -> Float",
        description: "Euclidean distance between two Vec2 or two Vec3 points.",
    },
    HostFunction {
        name: "lerp",
        signature: "lerp(a, b, t) -> Float | Vec2 | Vec3",
        description: "Linear interpolation `a + (b - a) * t` for two Float, Vec2, or Vec3 values.",
    },
    HostFunction {
        name: "contacts",
        signature: "contacts(id) -> [{other, normal, trigger}]",
        description: "Current 2D contacts for `id` after the latest movement step, sorted by ascending `other` entity id. Each entry has `other` (entity id), `normal` (unit Vec2 from `other` towards `id`, e.g. `(0, -1)` when standing on a floor), and `trigger` (whether `other` is a trigger collider).",
    },
    HostFunction {
        name: "raycast3d",
        signature: "raycast3d(origin, dir, max_dist, mask) -> {hit, entity, point, normal, distance}",
        description: "Cast a 3D ray from `origin` along `dir` up to `max_dist` against active solid `collider3d` and `walk_surface` entities matching `mask` (`mask <= 0` matches all layers).",
    },
    HostFunction {
        name: "ground_height",
        signature: "ground_height(x, y, z, radius, max_step_up) -> {supported, y, normal, material, entity, ceiling_y}",
        description: "Query active `walk_surface` entities overlapping `(x, z)` within `radius`, and the walkable faces of mesh `collider3d`s under `(x, z)` (else under the rim `radius` out), for the highest walkable surface at or below `y + max_step_up`. `ceiling_y` is the lower of a surface's own and the lowest mesh face above the ground point, or 0 for none.",
    },
    HostFunction {
        name: "move_capsule",
        signature: "move_capsule(pos, delta, radius, height, mask[, step_up]) -> {position, hit_wall, hit_floor, hit_ceiling, blocker}",
        description: "Sweep and slide a vertical capsule (foot at `pos`, `radius`, total `height`) by `delta` against active solid `collider3d` entities and `walk_surface` ceiling clearances matching `mask` (`mask <= 0` matches all layers). Optional `step_up` (> 0) lets a walking capsule climb risers up to that height.",
    },
    HostFunction {
        name: "overlap_sphere",
        signature: "overlap_sphere(center, radius, mask) -> [Int]",
        description: "Return sorted entity ids of active `collider3d` (including triggers) and `walk_surface` entities overlapping the sphere at `center` of `radius` matching `mask` (`mask <= 0` matches all layers).",
    },
    HostFunction {
        name: "play_sound",
        signature: "play_sound(clip, volume)",
        description: "Queue a non-positional one-shot sound clip at `volume` (>= 0).",
    },
    HostFunction {
        name: "play_sound_at",
        signature: "play_sound_at(clip, position, range, volume)",
        description: "Queue a 3D positional one-shot sound clip at `position` (Vec3) with attenuation `range` (> 0) and `volume` (>= 0).",
    },
];

/// What one top-level script call may use, with everything it runs: a
/// handler, an eval snippet or a test function, and the answers to the asks
/// it puts. Steps are counted here and not by Nybl, so that a test
/// function, which is not in the world's group, shares them with the
/// answers to its asks, and so that a changed `max_script_steps` holds from
/// the next call without loading any script again.
///
/// Whichever script is running is stopped at the step that goes over, at
/// the loop it is in, and every script that asked fails at its `ask`.
#[derive(Clone, Copy)]
pub(crate) struct Budget {
    /// Interpreter steps taken so far by every script the call has run.
    steps: u64,
    max_steps: u64,
    /// Bytes queued so far.
    queued: usize,
}

impl Budget {
    /// The budget of a call that has already taken `steps`.
    pub(crate) fn new(settings: &Settings, steps: u64) -> Self {
        Self {
            steps,
            max_steps: settings.max_script_steps,
            queued: 0,
        }
    }

    pub(crate) fn steps(&self) -> u64 {
        self.steps
    }

    pub(crate) fn set_steps(&mut self, steps: u64) {
        self.steps = steps;
    }

    /// Count one interpreter step.
    pub(crate) fn tick(&mut self) {
        self.steps = self.steps.saturating_add(1);
    }

    /// Count `bytes` queued on the host's side.
    pub(crate) fn queue(&mut self, bytes: usize) {
        self.queued = self.queued.saturating_add(bytes);
    }

    fn spent(&self) -> bool {
        self.steps > self.max_steps
    }

    /// Why the call must end now, if it has used more than it may.
    pub(crate) fn exceeded(&self) -> Option<String> {
        if self.spent() {
            Some(format!(
                "this call took more than max_script_steps ({}) interpreter steps, counting the answers to its asks (possible infinite loop)",
                self.max_steps
            ))
        } else if self.queued > MAX_QUEUED {
            Some(format!(
                "this call queued more than {} MiB of printed text and requests",
                MAX_QUEUED / (1024 * 1024)
            ))
        } else {
            None
        }
    }
}

/// The limits of a script instance outside a world's group: a test file
/// or a play script. `Budget` counts its steps too; Nybl also stops it at
/// the same number of its own.
fn limits(settings: &Settings) -> NyblLimits {
    NyblLimits {
        max_steps: settings.max_script_steps,
        ..group_limits()
    }
}

/// The limits a world's scripts share. `Budget` counts the steps.
fn group_limits() -> NyblLimits {
    NyblLimits {
        max_steps: u64::MAX,
        max_memory: MAX_MEMORY,
        // Randomness comes from the world's seeded stream, not from the
        // instance's own generator.
        disabled_builtins: BTreeSet::from(["rand".to_string()]),
        max_nesting: MAX_NESTING,
    }
}

/// A new group for a world's scripts: its behaviours and its eval
/// snippets. A handler and the answers nested in it then share one nesting
/// budget, one limit on active calls and one memory account.
pub(crate) fn group() -> InstanceGroup {
    InstanceGroup::new(&group_limits())
}

/// Draw the next word of the stream whose position is `state`.
fn random_word(state: &mut u64) -> u64 {
    let mut stream = SplitMix64::new(*state);
    let word = stream.next_u64();
    *state = stream.cursor();
    word
}

/// Draw a float in `[0, 1)`.
pub(crate) fn random_unit(state: &mut u64) -> f64 {
    (random_word(state) >> 11) as f64 / (1u64 << 53) as f64
}

/// Something a handler asked for, applied after it returns.
pub(crate) enum Effect {
    Spawn {
        id: EntityId,
        parent: EntityId,
        prefab: String,
        overrides: Overrides,
    },
    Remove(EntityId),
    Send {
        event: String,
        target: Target,
        payload: Vec<Value>,
    },
    Set {
        entity: EntityId,
        component: String,
        field: usize,
        value: Value,
    },
    SetVisible {
        entity: EntityId,
        visible: bool,
    },
    SetEnabled {
        entity: EntityId,
        enabled: bool,
    },
    LoadScene(String),
    PlaySound(SoundCue),
}

impl Effect {
    /// Roughly the bytes this request holds while it waits.
    fn bytes(&self) -> usize {
        let values = |values: &[Value]| values.iter().map(Value::bytes).sum::<usize>();
        size_of::<(Effect, u32)>()
            + match self {
                Effect::Spawn {
                    prefab, overrides, ..
                } => {
                    let fields = |(name, fields): &(String, Vec<(usize, Value)>)| {
                        name.len() + fields.iter().map(|(_, value)| value.bytes()).sum::<usize>()
                    };
                    prefab.len() + overrides.iter().map(fields).sum::<usize>()
                }
                Effect::Remove(_) | Effect::SetVisible { .. } | Effect::SetEnabled { .. } => 0,
                Effect::Send { event, payload, .. } => event.len() + values(payload),
                Effect::Set {
                    component, value, ..
                } => component.len() + value.bytes(),
                Effect::LoadScene(prefab) => prefab.len(),
                Effect::PlaySound(cue) => cue.clip.len(),
            }
    }
}

/// A script failure: where, and what.
pub(crate) struct Failure {
    /// The module the failure is in; empty for the behaviour's own file.
    pub module: String,
    pub line: Option<u32>,
    pub message: String,
}

impl Failure {
    pub(crate) fn from_nybl(error: &NyblError) -> Self {
        let module = error
            .source_context
            .as_ref()
            .map(|context| context.module_path.clone())
            .filter(|path| path != nybl::value::ROOT_MODULE_PATH)
            .unwrap_or_default();
        let message = match &error.friendly_hint {
            Some(hint) => format!("{} ({hint})", error.message),
            None => error.message.clone(),
        };
        Self {
            module,
            line: error.line,
            message,
        }
    }
}

/// Something to report about a behaviour other than the failure of the
/// handler that was called: an ask that was refused, or an answer that
/// failed.
pub(crate) struct Report {
    pub behaviour: String,
    /// The module the line is in; empty for the behaviour's own file.
    pub module: String,
    pub line: Option<u32>,
    pub message: String,
}

/// What one handler call came to.
pub(crate) struct Outcome {
    pub result: Result<Returned, Failure>,
    /// What the script printed.
    pub prints: Vec<String>,
    pub reports: Vec<Report>,
}

/// What a handler that returned normally produced.
pub(crate) struct Returned {
    pub writes: BTreeMap<String, Value>,
    /// The entity's declared components, as returned.
    pub components: Vec<(String, Vec<Value>)>,
    /// Requests, each with the script line that made it.
    pub effects: Vec<(Effect, u32)>,
    pub rng: u64,
    pub next_id: u64,
}

/// One loaded behaviour script.
pub(crate) struct Script {
    instance: NyblInstance,
    /// Event name to the handler's entry and the line it is declared on.
    handlers: BTreeMap<String, (PreparedEntry, u32)>,
    /// Ask name to the answering function's entry and its line.
    answers: BTreeMap<String, (PreparedEntry, u32)>,
    /// Failures already reported, so each source location is reported once
    /// for as long as this script is loaded.
    reported: BTreeSet<(String, u32)>,
}

impl Script {
    /// Load a behaviour script. Returns the script and what it declares, or
    /// every problem found.
    pub fn load(
        name: &str,
        file: &str,
        source: &str,
        defs: &Definitions,
        files: &Files,
        group: &InstanceGroup,
    ) -> Result<(Script, BehaviourDef), Vec<Diagnostic>> {
        let at = |line: Option<u32>, message: String| Diagnostic::content(file, line, message);
        let problem = |error: &NyblError| {
            let failure = Failure::from_nybl(error);
            vec![match defs.modules.get(&failure.module) {
                Some(module) => Diagnostic::content(
                    &module.file,
                    failure.line,
                    format!("{} (while loading behaviour `{name}`)", failure.message),
                ),
                None if failure.module.is_empty() => at(failure.line, failure.message),
                None => at(
                    failure.line,
                    format!("in module `{}`: {}", failure.module, failure.message),
                ),
            }]
        };
        let statements = nybl::parse(source).map_err(|error| problem(&error))?;
        let mut problems = Vec::new();
        for statement in &statements {
            if let StmtKind::Let {
                name,
                is_const: false,
                ..
            } = &statement.kind
            {
                problems.push(at(
                    Some(statement.line),
                    format!(
                        "top-level `let {name}` is not allowed in a behaviour: use components for entity state or `export_var` for state shared by this behaviour. Use `const` for a constant"
                    ),
                ));
            } else if let StmtKind::FnDecl { name: fn_name, .. } = &statement.kind
                && HOST_API.iter().any(|host_fn| host_fn.name == fn_name)
            {
                problems.push(at(
                    Some(statement.line),
                    format!(
                        "`fn {fn_name}` conflicts with the engine host function `{fn_name}` (host functions take precedence over script functions); rename this helper"
                    ),
                ));
            }
        }
        let lines = wiring::public_functions(&statements);
        let (read, unreadable) = wiring::read(&statements);
        let imports = check_imports(&read, defs, files);
        for (line, message) in unreadable.into_iter().chain(imports) {
            problems.push(at(Some(line), message));
        }
        if !problems.is_empty() {
            return Err(problems);
        }

        let mut host = Host::new(defs, None, None, Role::Standalone);
        let instance =
            NyblInstance::load_in(source, &mut host, group).map_err(|error| problem(&error))?;

        let mut side = Side::default();
        for (index, (name, line)) in host.sides.iter().enumerate() {
            match Side::named(name) {
                _ if index > 0 => problems.push(at(
                    Some(*line),
                    "`side` is declared twice: a behaviour has one side".to_string(),
                )),
                Some(named) => side = named,
                None => problems.push(at(
                    Some(*line),
                    format!(
                        "unknown side `{name}`: use \"authority\", \"presentation\" or \"any\""
                    ),
                )),
            }
        }
        let mut components = Vec::new();
        for (component, line) in host.declared {
            if !defs.components.contains_key(&component) {
                problems.push(at(Some(line), format!("unknown component `{component}`")));
            } else if components.contains(&component) {
                problems.push(at(
                    Some(line),
                    format!("component `{component}` is declared twice"),
                ));
            } else {
                components.push(component);
            }
        }

        let mut handlers = BTreeMap::new();
        let mut answers = BTreeMap::new();
        for entry in instance.entry_points() {
            let line = lines.get(entry.name()).copied();
            // What the function is for, and the two things it receives.
            let (into, key, second) = if let Some(event) = entry.name().strip_prefix("on_") {
                if !defs.events.contains_key(event) {
                    problems.push(at(
                        line,
                        format!(
                            "`{}` handles an event that is not declared: `{event}`",
                            entry.name()
                        ),
                    ));
                    continue;
                }
                (&mut handlers, event, "event")
            } else if let Some(ask) = entry.name().strip_prefix("answer_") {
                if !defs.asks.contains_key(ask) {
                    problems.push(at(
                        line,
                        format!(
                            "`{}` answers an ask that is not declared: `{ask}`",
                            entry.name()
                        ),
                    ));
                    continue;
                }
                (&mut answers, ask, "params")
            } else {
                problems.push(at(
                    line,
                    format!(
                        "`pub fn {}` is neither a handler, named `on_<event>`, nor an answer, named `answer_<ask>`. Drop `pub` from a helper function",
                        entry.name()
                    ),
                ));
                continue;
            };
            if entry.is_variadic() || entry.arity() != 2 {
                problems.push(at(
                    line,
                    format!(
                        "it takes two parameters: `pub fn {}(me, {second})`",
                        entry.name()
                    ),
                ));
                continue;
            }
            match instance.prepare_entry(entry.name()) {
                Ok(prepared) => {
                    into.insert(key.to_string(), (prepared, line.unwrap_or(0)));
                }
                Err(error) => problems.push(at(line, error.message)),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }

        let program = Program::new(&read, &defs.modules);
        let mut sends = BTreeMap::new();
        let mut puts = BTreeSet::new();
        for event in handlers.keys() {
            let (sent, put) = program.reach(&format!("on_{event}"));
            sends.insert(event.clone(), sent);
            puts.extend(put);
        }
        for ask in answers.keys() {
            puts.extend(program.reach(&format!("answer_{ask}")).1);
        }
        let def = BehaviourDef {
            name: name.to_string(),
            file: file.to_string(),
            side,
            components,
            exports: host.exports,
            events: handlers.keys().cloned().collect(),
            modules: program.modules,
            sends,
            answers: answers.keys().cloned().collect(),
            puts,
        };
        let script = Script {
            instance,
            handlers,
            answers,
            reported: BTreeSet::new(),
        };
        Ok((script, def))
    }

    /// The line `on_<event>` is declared on.
    pub fn handler_line(&self, event: &str) -> Option<u32> {
        self.handlers.get(event).map(|(_, line)| *line)
    }

    /// Whether this is the first report for a location since the script was
    /// loaded.
    pub fn first_report(&mut self, module: &str, line: u32) -> bool {
        self.reported.insert((module.to_string(), line))
    }

    /// Run the handler for `event` on `entity`, in a world of `role`.
    #[allow(clippy::too_many_arguments)]
    pub fn call<'a>(
        &mut self,
        defs: &'a Definitions,
        state: &'a State,
        caches: &'a RefCell<WorldCaches>,
        scripts: &'a Scripts,
        role: Role,
        behaviour: &'a BehaviourDef,
        entity: EntityId,
        event: &Queued,
    ) -> Outcome {
        let mut host = Host::new(
            defs,
            Some((state, caches, scripts)),
            Some(&behaviour.name),
            role,
        );
        let result = match self.handlers.get(&event.name) {
            None => Err(Failure {
                module: String::new(),
                line: None,
                message: format!("no handler for `{}`", event.name),
            }),
            Some((entry, line)) => handler_arguments(defs, state, behaviour, entity, event)
                .and_then(|arguments| self.instance.call_prepared(entry, &arguments, &mut host))
                .map_err(|error| Failure::from_nybl(&error))
                .and_then(|returned| {
                    returned_components(defs, behaviour, &returned).map_err(|message| Failure {
                        module: String::new(),
                        line: Some(*line),
                        message: format!("`on_{}` {message}", event.name),
                    })
                }),
        };
        Outcome {
            result: result.map(|components| Returned {
                components,
                writes: host.writes,
                effects: host.effects,
                rng: host.rng,
                next_id: host.next_id,
            }),
            prints: host.prints,
            reports: host.reports,
        }
    }

    /// Run `answer_<ask>` for `entity` inside the handler call `host`
    /// serves. Returns the answer, checked against the ask's declaration.
    fn answer(
        &mut self,
        host: &mut Host<'_>,
        state: &State,
        behaviour: &BehaviourDef,
        entity: EntityId,
        ask: &AskDef,
        params: &[Value],
    ) -> Result<Value, Failure> {
        let name = &ask.params.name;
        let Some((entry, line)) = self.answers.get(name) else {
            return Err(Failure {
                module: String::new(),
                line: None,
                message: format!("no answer for `{name}`"),
            });
        };
        let returned = me_value(host.defs, state, behaviour, entity)
            .and_then(|me| Ok([me, record_to_script(&ask.params, params)?]))
            .and_then(|arguments| self.instance.call_prepared(entry, &arguments, host))
            .map_err(|error| Failure::from_nybl(&error))?;
        from_script(&returned, &ask.answer).map_err(|problem| Failure {
            module: String::new(),
            line: Some(*line),
            message: format!("`answer_{name}` must return {}: {problem}", ask.answer),
        })
    }
}

/// Load a module: check that it holds no state and read its wiring.
pub(crate) fn load_module(
    name: &str,
    file: &str,
    source: &str,
    files: &Files,
) -> Result<ModuleDef, Vec<Diagnostic>> {
    let at = |line: Option<u32>, message: String| Diagnostic::content(file, line, message);
    let statements = nybl::parse(source).map_err(|error| {
        let failure = Failure::from_nybl(&error);
        vec![at(failure.line, failure.message)]
    })?;
    let mut problems = Vec::new();
    let stray = top_level_statements(
        &statements,
        "a module",
        "a module holds no state",
        "this statement would run in every behaviour that imports it",
    );
    for (line, message) in stray {
        problems.push(at(Some(line), message));
    }
    let (read, unreadable) = wiring::read(&statements);
    let mut imports = BTreeSet::new();
    for (path, line) in &read.uses {
        if nybl::stdlib::resolve(path).is_some() {
            continue;
        }
        match files.has(FileKind::Module, path) {
            true => {
                imports.insert(path.clone());
            }
            false => problems.push(at(Some(*line), no_module(path, files))),
        }
    }
    for (line, message) in unreadable {
        problems.push(at(Some(line), message));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(ModuleDef {
        name: name.to_string(),
        file: file.to_string(),
        imports,
        source: source.to_string(),
        wiring: read,
    })
}

/// The top-level statements of a file that may hold only functions,
/// constants and types, as (line, message). `what` names the kind of file;
/// `no_let` and `no_code` say why it holds nothing else.
pub(crate) fn top_level_statements(
    statements: &[Stmt],
    what: &str,
    no_let: &str,
    no_code: &str,
) -> Vec<(u32, String)> {
    let mut problems = Vec::new();
    for statement in statements {
        let message = match &statement.kind {
            StmtKind::FnDecl { .. }
            | StmtKind::MethodDecl { .. }
            | StmtKind::Let { is_const: true, .. }
            | StmtKind::Use { .. }
            | StmtKind::PublicSurface { .. }
            | StmtKind::StructDecl { .. }
            | StmtKind::EnumDecl { .. } => continue,
            StmtKind::Let { name, .. } => format!(
                "top-level `let {name}` is not allowed in {what}: {no_let}. Use `const` for a constant"
            ),
            _ => format!("{what} holds functions, constants and types only: {no_code}"),
        };
        problems.push((statement.line, message));
    }
    problems
}

/// Why `path` cannot be imported.
fn no_module(path: &str, files: &Files) -> String {
    if files.has(FileKind::Behaviour, path) {
        format!(
            "`{path}` is a behaviour, and a behaviour cannot be imported: behaviours reach each other through components, events and asks. Put shared functions in a module, a file named `<name>.module.nybl`"
        )
    } else {
        format!(
            "no module `{path}`: a module is a file named `{path}.module.nybl`. The engine provides std.math, std.iter, std.collections, std.string and std.json"
        )
    }
}

/// The imports of a behaviour script that cannot be followed, as (line,
/// message).
fn check_imports(read: &FileWiring, defs: &Definitions, files: &Files) -> Vec<(u32, String)> {
    let mut problems = Vec::new();
    for (path, line) in &read.uses {
        if nybl::stdlib::resolve(path).is_some() || defs.modules.contains_key(path) {
            continue;
        }
        let message = match files.path(FileKind::Module, path) {
            Some(file) => format!("module `{path}` did not load: see the report for {file}"),
            None => no_module(path, files),
        };
        problems.push((*line, message));
    }
    problems
}

/// The `me` and `event` values a handler receives.
fn handler_arguments(
    defs: &Definitions,
    state: &State,
    behaviour: &BehaviourDef,
    entity: EntityId,
    event: &Queued,
) -> Result<[Nv; 2], NyblError> {
    let me = me_value(defs, state, behaviour, entity)?;
    let payload = match defs.events.get(&event.name) {
        Some(def) => record_to_script(def, &event.payload)?,
        None => engine_struct(&event.name, &[] as &[&str], Vec::new(), 0)?,
    };
    Ok([me, payload])
}

/// The `me` value for `entity`: its id and the components `behaviour`
/// declares.
fn me_value(
    defs: &Definitions,
    state: &State,
    behaviour: &BehaviourDef,
    entity: EntityId,
) -> Result<Nv, NyblError> {
    let mut names = vec!["id"];
    let mut values = vec![Nv::Int(entity.0 as i64)];
    let components = state.entities.get(&entity).map(|entity| &entity.components);
    for name in &behaviour.components {
        let Some(def) = defs.components.get(name) else {
            continue;
        };
        let record = match components.and_then(|components| components.get(name)) {
            Some(values) => record_to_script(def, values)?,
            None => record_to_script(def, &def.defaults())?,
        };
        names.push(name);
        values.push(record);
    }
    engine_struct("me", &names, values, 0)
}

/// Read the components a handler returned, checking every value against
/// its declaration.
fn returned_components(
    defs: &Definitions,
    behaviour: &BehaviourDef,
    returned: &Nv,
) -> Result<Vec<(String, Vec<Value>)>, String> {
    if matches!(returned, Nv::None) {
        return Err("returned nothing: end every handler with `return me`".to_string());
    }
    let mut components = Vec::new();
    for name in &behaviour.components {
        let Some(def) = defs.components.get(name) else {
            continue;
        };
        let record = member(returned, name)
            .ok_or_else(|| format!("must return `me`, but what it returned has no `{name}`"))?;
        let mut values = Vec::with_capacity(def.fields.len());
        for field in &def.fields {
            let value = member(record, &field.name)
                .ok_or_else(|| format!("returned `{name}` without its field `{}`", field.name))?;
            values.push(
                from_script(value, &field.ty)
                    .map_err(|problem| format!("returned {name}.{}: {problem}", field.name))?,
            );
        }
        components.push((name.clone(), values));
    }
    Ok(components)
}

/// A named member of a struct or dict.
pub(crate) fn member<'a>(value: &'a Nv, name: &str) -> Option<&'a Nv> {
    match value {
        Nv::Struct(record) => record.field(name),
        Nv::Dict(entries) => entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value),
        _ => None,
    }
}

/// The named members of a struct or dict.
pub(crate) fn members(value: &Nv) -> Option<Vec<(&str, &Nv)>> {
    match value {
        Nv::Struct(record) => Some(record.fields().collect()),
        Nv::Dict(entries) => Some(entries.iter().map(|(k, v)| (k.as_str(), v)).collect()),
        _ => None,
    }
}

fn record_to_script(def: &RecordDef, values: &[Value]) -> Result<Nv, NyblError> {
    let (names, values): (Vec<&str>, Vec<_>) = def
        .fields
        .iter()
        .zip(values)
        .map(|(field, value)| Ok((field.name.as_str(), to_script(value)?)))
        .collect::<Result<Vec<_>, NyblError>>()?
        .into_iter()
        .unzip();
    engine_struct(&def.name, &names, values, 0)
}

fn vec2_to_script(x: f64, y: f64) -> Result<Nv, NyblError> {
    engine_struct("vec2", &["x", "y"], vec![Nv::Number(x), Nv::Number(y)], 0)
}

fn vec3_to_script(x: f64, y: f64, z: f64) -> Result<Nv, NyblError> {
    let values = vec![Nv::Number(x), Nv::Number(y), Nv::Number(z)];
    engine_struct("vec3", &["x", "y", "z"], values, 0)
}

thread_local! {
    /// The shape last used for each engine struct type, so a handler call
    /// does not build its type and field names again for every value.
    static SHAPES: RefCell<HashMap<String, StructShape>> = RefCell::new(HashMap::new());
}

/// A struct of the engine module with `names` as its fields, in order.
/// The shape is reused while a type keeps the same fields; a definition
/// that changes shape replaces it.
fn engine_struct(
    type_name: &str,
    names: &[impl AsRef<str>],
    values: Vec<Nv>,
    line: u32,
) -> Result<Nv, NyblError> {
    let same = |shape: &StructShape| {
        shape.field_names().len() == names.len()
            && shape
                .field_names()
                .iter()
                .zip(names)
                .all(|(have, want)| have == want.as_ref())
    };
    let shape = SHAPES.with_borrow_mut(|shapes| match shapes.get(type_name) {
        Some(shape) if same(shape) => shape.clone(),
        _ => {
            let shape = StructShape::new(
                ENGINE_MODULE,
                type_name,
                names.iter().map(|name| name.as_ref()),
            );
            shapes.insert(type_name.to_string(), shape.clone());
            shape
        }
    });
    Nv::try_new_struct_from_shape(&shape, values, line)
}

fn to_script(value: &Value) -> Result<Nv, NyblError> {
    Ok(match value {
        Value::Bool(value) => Nv::Bool(*value),
        Value::Int(value) => Nv::Int(*value),
        Value::Float(value) => Nv::Number(*value),
        Value::Str(value) => Nv::from(value.as_str()),
        Value::Vec2(x, y) => vec2_to_script(*x, *y)?,
        Value::Vec3(x, y, z) => vec3_to_script(*x, *y, *z)?,
        Value::Entity(Some(id)) => Nv::Int(id.0 as i64),
        Value::Entity(None) => Nv::None,
        Value::List(items) => {
            let items = items.iter().map(to_script).collect::<Result<_, _>>()?;
            Nv::try_new_array(items, 0)?
        }
    })
}

/// Read a script value as a `ty`. The declared type decides the reading:
/// an integer is an entity id for an `Entity` field and a float for a
/// `Float` field.
fn from_script(value: &Nv, ty: &FieldType) -> Result<Value, String> {
    let number = |value: &Nv| match value {
        Nv::Number(value) => Some(*value),
        Nv::Int(value) => Some(*value as f64),
        _ => None,
    };
    let read = match (ty, value) {
        (FieldType::Bool, Nv::Bool(value)) => Some(Value::Bool(*value)),
        (FieldType::Int, Nv::Int(value)) => Some(Value::Int(*value)),
        (FieldType::Float, value) => number(value).map(Value::Float),
        (FieldType::Str, Nv::Str(value)) => Some(Value::Str(value.to_string())),
        (FieldType::Vec2, Nv::Array(items)) if items.len() == 2 => number(&items[0])
            .zip(number(&items[1]))
            .map(|(x, y)| Value::Vec2(x, y)),
        (FieldType::Vec2, Nv::Struct(record))
            if record.module_path() == ENGINE_MODULE && record.type_name() == "vec3" =>
        {
            None
        }
        (FieldType::Vec2, value) => member(value, "x")
            .and_then(number)
            .zip(member(value, "y").and_then(number))
            .map(|(x, y)| Value::Vec2(x, y)),
        (FieldType::Vec3, Nv::Array(items)) if items.len() == 3 => number(&items[0])
            .zip(number(&items[1]))
            .zip(number(&items[2]))
            .map(|((x, y), z)| Value::Vec3(x, y, z)),
        (FieldType::Vec3, value) => member(value, "x")
            .and_then(number)
            .zip(member(value, "y").and_then(number))
            .zip(member(value, "z").and_then(number))
            .map(|((x, y), z)| Value::Vec3(x, y, z)),
        (FieldType::Entity, Nv::None) => Some(Value::Entity(None)),
        (FieldType::Entity, Nv::Int(id)) if *id > 0 => {
            Some(Value::Entity(Some(EntityId(*id as u64))))
        }
        (FieldType::List(item), Nv::Array(items)) => {
            return items
                .iter()
                .map(|value| from_script(value, item))
                .collect::<Result<_, _>>()
                .map(Value::List);
        }
        _ => None,
    };
    match read {
        Some(value) => ty.check(value),
        None => Err(format!(
            "expected {ty}, found {}",
            value.display_type_name()
        )),
    }
}

/// Read `{field: value}` against a declaration: the fields given, checked.
fn partial_record(def: &RecordDef, value: &Nv) -> Result<Vec<(usize, Value)>, String> {
    let given = members(value).ok_or_else(|| {
        format!(
            "expected `{{field: value}}` for `{}`, found {}",
            def.name,
            value.display_type_name()
        )
    })?;
    let mut fields = Vec::with_capacity(given.len());
    for (name, value) in given {
        let index = def.field_index(name).ok_or_else(|| {
            format!(
                "`{}` has no field `{name}`; its fields are: {}",
                def.name,
                def.field_names()
            )
        })?;
        let value = from_script(value, &def.fields[index].ty)
            .map_err(|problem| format!("{}.{name}: {problem}", def.name))?;
        fields.push((index, value));
    }
    Ok(fields)
}

/// What a script can reach while it runs: a read-only view of the world,
/// and a list of requests to fill.
struct Host<'a> {
    defs: &'a Definitions,
    /// The world as it is now, its derived caches, and its scripts; `None`
    /// while the script is loading.
    world: Option<(&'a State, &'a RefCell<WorldCaches>, &'a Scripts)>,
    /// The role of the world the script runs in.
    role: Role,
    /// Where the call is made, if that is somewhere replicated state may
    /// not be changed from: see [`limited`].
    limited: Option<&'static str>,
    /// Components named by `components(..)` while loading, with the line.
    declared: Vec<(String, u32)>,
    exports: BTreeMap<String, ExportDef>,
    /// Pending writes of the top-level handler. Answers only see their own behaviour.
    writes: BTreeMap<String, Value>,
    /// Sides named by `side(..)` while loading, with the line.
    sides: Vec<(String, u32)>,
    rng: u64,
    next_id: u64,
    effects: Vec<(Effect, u32)>,
    prints: Vec<String>,
    /// The behaviours whose scripts are running: the handler's, then the
    /// answerer of each ask being answered inside it.
    running: Vec<&'a str>,
    reports: Vec<Report>,
    /// What the top-level call has used, with the answers inside it.
    budget: Budget,
    /// The caller is an eval snippet or a game test, not a handler. Nothing
    /// else runs between its request and the request being carried out, so
    /// a request naming an entity that is not there is a mistake, not a
    /// race, and fails at its line.
    outside: bool,
}

/// Where a call is made, if replicated components, what exists and the
/// scene are not its to change. A behaviour that does not need authority
/// runs on a client, where all of that is the server's, so it is refused
/// the same in every role: a game then behaves standalone as it will on a
/// client. So is any script on a client, a snippet or a test included.
fn limited(defs: &Definitions, behaviour: Option<&str>, role: Role) -> Option<&'static str> {
    let side = behaviour
        .and_then(|name| defs.behaviours.get(name))
        .map(|behaviour| behaviour.side);
    match side {
        Some(Side::Presentation) => Some("in a behaviour with side(\"presentation\")"),
        Some(Side::Any) => Some("in a behaviour with side(\"any\")"),
        _ if role == Role::Client => Some("on a client"),
        _ => None,
    }
}

/// What a script call made from outside a handler asked for.
pub(crate) struct Requests {
    /// Requests, each with the line that made it.
    pub effects: Vec<(Effect, u32)>,
    pub rng: u64,
    pub next_id: u64,
    pub prints: Vec<String>,
    pub reports: Vec<Report>,
    /// Interpreter steps the call has taken so far.
    pub steps: u64,
}

/// Evaluate a snippet against the world as it is. Returns the value of its
/// last expression, and what it asked for.
pub(crate) fn evaluate(
    defs: &Definitions,
    state: &State,
    caches: &RefCell<WorldCaches>,
    scripts: &Scripts,
    role: Role,
    group: &InstanceGroup,
    source: &str,
) -> (Result<Json, Failure>, Requests) {
    let mut host = Host::outside(defs, state, caches, scripts, role, 0);
    let result = ReplSession::new()
        .eval_in(source, &mut host, group)
        .map(|value| value.as_ref().map_or(Json::Null, to_json))
        .map_err(|error| Failure::from_nybl(&error));
    (result, host.into_requests())
}

/// Serve one host function called from outside a handler, by a caller
/// that has taken `steps` so far. `None` when the host API has no such
/// function.
#[allow(clippy::too_many_arguments)]
pub(crate) fn call_outside(
    defs: &Definitions,
    state: &State,
    caches: &RefCell<WorldCaches>,
    scripts: &Scripts,
    role: Role,
    name: &str,
    args: &[Nv],
    line: u32,
    steps: u64,
) -> (Option<Result<Nv, NyblError>>, Requests) {
    let mut host = Host::outside(defs, state, caches, scripts, role, steps);
    let result = host.call(name, args, line);
    (result, host.into_requests())
}

/// Load a file of functions that are called from outside a world: a test
/// file. Its top level runs nothing, so it needs no world.
pub(crate) fn load_functions(defs: &Definitions, source: &str) -> Result<NyblInstance, Failure> {
    let mut host = Host::new(defs, None, None, Role::Standalone);
    NyblInstance::load(source, &mut host, &limits(&defs.settings))
        .map_err(|error| Failure::from_nybl(&error))
}

/// The source of a module a script imports.
pub(crate) fn module_source(defs: &Definitions, name: &str) -> Option<String> {
    nybl::stdlib::resolve(name)
        .or_else(|| defs.modules.get(name).map(|module| module.source.as_str()))
        .map(str::to_string)
}

/// A script value as plain JSON. A struct or dict is an object, so a
/// component reads as `{"field": value}` and a Vec2 as `{"x", "y"}`. A
/// value JSON has no form for (a function, an enum variant, a float that is
/// not finite) is the text Nybl shows for it.
pub(crate) fn to_json(value: &Nv) -> Json {
    match value {
        Nv::None => Json::Null,
        Nv::Bool(value) => Json::Bool(*value),
        Nv::Int(value) => Json::from(*value),
        Nv::Number(number) => serde_json::Number::from_f64(*number)
            .map_or_else(|| Json::String(value.inspect()), Json::Number),
        Nv::Str(text) => Json::String(text.to_string()),
        Nv::Array(items) => Json::Array(items.iter().map(to_json).collect()),
        Nv::Struct(_) | Nv::Dict(_) => Json::Object(
            members(value)
                .unwrap_or_default()
                .iter()
                .map(|(name, value)| ((*name).to_string(), to_json(value)))
                .collect(),
        ),
        other => Json::String(other.inspect()),
    }
}

impl<'a> Host<'a> {
    fn new(
        defs: &'a Definitions,
        world: Option<(&'a State, &'a RefCell<WorldCaches>, &'a Scripts)>,
        behaviour: Option<&'a str>,
        role: Role,
    ) -> Self {
        Self {
            defs,
            world,
            role,
            limited: limited(defs, behaviour, role),
            declared: Vec::new(),
            sides: Vec::new(),
            exports: BTreeMap::new(),
            writes: BTreeMap::new(),
            rng: world.map_or(0, |(state, _, _)| state.rng),
            next_id: world.map_or(0, |(state, _, _)| state.next_id),
            effects: Vec::new(),
            prints: Vec::new(),
            running: behaviour.into_iter().collect(),
            reports: Vec::new(),
            budget: Budget::new(&defs.settings, 0),
            outside: false,
        }
    }

    /// A host for a caller that is not a handler and has taken `steps` so
    /// far.
    fn outside(
        defs: &'a Definitions,
        state: &'a State,
        caches: &'a RefCell<WorldCaches>,
        scripts: &'a Scripts,
        role: Role,
        steps: u64,
    ) -> Self {
        let mut host = Self::new(defs, Some((state, caches, scripts)), Some(OUTSIDE), role);
        host.outside = true;
        host.budget.set_steps(steps);
        host
    }

    fn into_requests(self) -> Requests {
        Requests {
            effects: self.effects,
            rng: self.rng,
            next_id: self.next_id,
            prints: self.prints,
            reports: self.reports,
            steps: self.budget.steps(),
        }
    }

    /// Record a request, to be applied when the call returns.
    fn request(&mut self, effect: Effect, line: u32) {
        self.budget.queue(effect.bytes());
        self.effects.push((effect, line));
    }

    fn report(&mut self, report: Report) {
        self.budget
            .queue(size_of::<Report>() + report.message.len());
        self.reports.push(report);
    }

    /// Put `ask` to `target` and return the answer as a script value. An
    /// ask that cannot be answered returns the declared default.
    fn put(
        &mut self,
        target: EntityId,
        ask: &'a AskDef,
        params: &[Value],
        line: u32,
    ) -> Result<Nv, String> {
        let name = &ask.params.name;
        let answer = |value: &Value| to_script(value).map_err(|error| error.message);
        let Some((state, _, scripts)) = self.world else {
            return answer(&ask.default);
        };
        let defs = self.defs;
        let role = self.role;
        let mut answerers = state
            .alive(target)
            .into_iter()
            .flat_map(|entity| &entity.behaviours)
            .filter_map(|behaviour| defs.behaviours.get(behaviour))
            .filter(|behaviour| role.runs(behaviour.side) && behaviour.answers.contains(name));
        let Some(answerer) = answerers.next() else {
            return answer(&ask.default);
        };
        if let Some(second) = answerers.next() {
            return Err(format!(
                "entity {target} has two behaviours that answer `{name}`: `{}` and `{}`. At most one behaviour on an entity may answer an ask",
                answerer.name, second.name
            ));
        }
        let Some(script) = scripts.get(&answerer.name) else {
            return answer(&ask.default);
        };
        // A script that is running stays borrowed for as long as it runs.
        let Ok(mut script) = script.try_borrow_mut() else {
            let why = format!(
                "it would re-enter the script of `{}`, which is already running",
                answerer.name
            );
            return self.refuse(ask, target, line, why);
        };
        self.running.push(&answerer.name);
        let result = script.answer(self, state, answerer, target, ask, params);
        self.running.pop();
        // The call's steps ran out while this script answered, so the
        // asker ends here. The answerer is reported where it was stopped.
        if self.budget.spent() {
            if let Err(failure) = result {
                self.report(Report {
                    behaviour: answerer.name.clone(),
                    module: failure.module,
                    line: failure.line,
                    message: format!("{} (while answering `{name}`)", failure.message),
                });
            }
            return Err(format!(
                "this call ran out of steps while `{}` answered `{name}`: a call and the answers to its asks share max_script_steps ({}) interpreter steps",
                answerer.name, self.budget.max_steps
            ));
        }
        match result {
            Ok(value) => answer(&value),
            Err(failure) => {
                self.report(Report {
                    behaviour: answerer.name.clone(),
                    module: failure.module,
                    line: failure.line,
                    message: format!(
                        "{} (while answering `{name}`; the default answer was returned)",
                        failure.message
                    ),
                });
                answer(&ask.default)
            }
        }
    }

    /// Serve `ask(id, name, params?)`. It is kept out of `dispatch`, whose
    /// frame is large in an unoptimised build, because every nested answer
    /// adds one of these to the native stack.
    fn ask(&mut self, args: &[Nv], line: u32) -> Result<Nv, String> {
        if self.world.is_none() {
            return Err(
                "`ask` can only be called from a handler, not while the script loads".to_string(),
            );
        }
        let usage = || "usage: ask(id, ask, params?) -> answer".to_string();
        let target = match args {
            [Nv::Int(id), _] | [Nv::Int(id), _, _] if *id > 0 => EntityId(*id as u64),
            [Nv::None, _] | [Nv::None, _, _] => {
                return Err("ask: the entity id is none".to_string());
            }
            _ => return Err(usage()),
        };
        let Nv::Str(name) = &args[1] else {
            return Err(usage());
        };
        let ask = self
            .defs
            .asks
            .get(name.as_str())
            .ok_or_else(|| format!("unknown ask `{name}`"))?;
        let mut params = ask.params.defaults();
        if let Some(given) = args.get(2) {
            for (field, value) in partial_record(&ask.params, given)? {
                params[field] = value;
            }
        }
        self.put(target, ask, &params, line)
    }

    /// Report an ask that was not put, and return its default answer.
    fn refuse(
        &mut self,
        ask: &AskDef,
        target: EntityId,
        line: u32,
        why: String,
    ) -> Result<Nv, String> {
        self.report(Report {
            behaviour: self.running.last().copied().unwrap_or_default().to_string(),
            module: String::new(),
            line: Some(line),
            message: format!(
                "ask `{}` put to entity {target} was refused: {why}. The default answer was returned",
                ask.params.name
            ),
        });
        to_script(&ask.default).map_err(|error| error.message)
    }

    fn dispatch(&mut self, name: &str, args: &[Nv], line: u32) -> Result<Option<Nv>, String> {
        let usage = || {
            let signature = HOST_API
                .iter()
                .find(|function| function.name == name)
                .map_or(name, |function| function.signature);
            format!("usage: {signature}")
        };
        let text = |index: usize| match args.get(index) {
            Some(Nv::Str(text)) => Ok(text.as_str()),
            _ => Err(usage()),
        };
        let number = |index: usize| match args.get(index) {
            Some(Nv::Number(value)) => Ok(*value),
            Some(Nv::Int(value)) => Ok(*value as f64),
            _ => Err(usage()),
        };
        let integer = |index: usize| match args.get(index) {
            Some(Nv::Int(value)) => Ok(*value),
            _ => Err(usage()),
        };
        let entity = |index: usize| match args.get(index) {
            Some(Nv::Int(id)) if *id > 0 => Ok(EntityId(*id as u64)),
            Some(Nv::None) => Err(format!("{name}: the entity id is none")),
            _ => Err(usage()),
        };
        let count = |min: usize, max: usize| {
            if (min..=max).contains(&args.len()) {
                Ok(())
            } else {
                Err(usage())
            }
        };
        let outside = self.outside;

        // Pure vector constructors and math intrinsics need no world state,
        // so exported defaults and constants can use them too.
        if let Some(pure) = dispatch_pure_math(name, args, &usage)? {
            return Ok(Some(pure));
        }

        let Some((state, caches, _)) = self.world else {
            if !HOST_API.iter().any(|function| function.name == name) {
                return Ok(None);
            }
            match name {
                "components" => {
                    for index in 0..args.len() {
                        let component = text(index)?;
                        self.budget.queue(component.len());
                        self.declared.push((component.to_string(), line));
                    }
                }
                "export_var" => {
                    count(3, 3)?;
                    let key = text(0)?;
                    crate::defs::check_name(key)?;
                    if self.exports.contains_key(key) {
                        return Err(format!("export `{key}` is declared twice"));
                    }
                    let ty = crate::ron::parse(text(1)?)
                        .and_then(|node| FieldType::from_ron(&node))
                        .map_err(|err| format!("export `{key}`: {}", err.message))?;
                    let default = from_script(&args[2], &ty)
                        .map_err(|err| format!("export `{key}`: {err}"))?;
                    self.budget.queue(key.len() + default.bytes());
                    self.exports
                        .insert(key.to_string(), ExportDef { ty, default });
                }
                "side" => {
                    count(1, 1)?;
                    let side = text(0)?;
                    self.budget.queue(side.len());
                    self.sides.push((side.to_string(), line));
                }
                _ => {
                    return Err(format!(
                        "`{name}` can only be called from a handler, not while the script loads"
                    ));
                }
            }
            return Ok(Some(Nv::None));
        };
        let defs = self.defs;
        let component = |index: usize| {
            let name = text(index)?;
            defs.components
                .get(name)
                .ok_or_else(|| format!("unknown component `{name}`"))
        };
        let prefab = |index: usize| {
            let name = text(index)?;
            match defs.prefabs.contains_key(name) {
                true => Ok(name.to_string()),
                false => Err(format!("unknown prefab `{name}`")),
            }
        };
        let overrides = |index: usize| -> Result<Overrides, String> {
            let Some(value) = args.get(index) else {
                return Ok(Vec::new());
            };
            let given = members(value).ok_or_else(usage)?;
            given
                .iter()
                .map(|(name, fields)| {
                    let def = defs
                        .components
                        .get(*name)
                        .ok_or_else(|| format!("unknown component `{name}`"))?;
                    Ok(((*name).to_string(), partial_record(def, fields)?))
                })
                .collect()
        };
        let event = |index: usize| -> Result<(String, Vec<Value>), String> {
            let name = text(index)?;
            let def = defs
                .events
                .get(name)
                .ok_or_else(|| format!("unknown event `{name}`"))?;
            // What the engine declares, the engine sends.
            if def.file.is_none() {
                return Err(format!("`{name}` is sent by the engine only"));
            }
            let mut payload = def.defaults();
            if let Some(given) = args.get(index + 1) {
                for (field, value) in partial_record(def, given)? {
                    payload[field] = value;
                }
            }
            Ok((name.to_string(), payload))
        };
        // An entity this call has asked for exists by the time a later
        // request of the call is applied.
        let spawned = state.next_id..self.next_id;
        let exists = |id: EntityId| state.alive(id).is_some() || spawned.contains(&id.0);
        // The entity a request is about. A handler may name one that is
        // gone: that is the ordinary race, and the request does nothing.
        let present = |index: usize| {
            let id = entity(index)?;
            match outside && !exists(id) {
                true => Err(format!("{name}: no entity {id}")),
                false => Ok(id),
            }
        };
        let limited = self.limited;
        let authority_only = |what: &str| match limited {
            Some(place) => Err(format!(
                "`{name}` is refused {place}: {what} is for a behaviour that needs authority to decide"
            )),
            None => Ok(()),
        };
        let dt = 1.0 / f64::from(defs.settings.tick_rate);
        let id = |id: EntityId| Nv::Int(id.0 as i64);
        let ids = |ids: Vec<EntityId>| {
            Nv::try_new_array(ids.into_iter().map(id).collect(), line)
                .map_err(|error| error.message)
        };

        if matches!(
            name,
            "time" | "dt" | "tick" | "random" | "root" | "scene" | "players"
        ) {
            count(0, 0)?;
        }
        let result = match name {
            "components" | "side" | "export_var" => {
                return Err(format!(
                    "`{name}` must be called at the top of the script, not from a handler"
                ));
            }
            "get_var" | "set_var" => {
                let arity = if name == "get_var" { 1 } else { 2 };
                count(arity, arity)?;
                let key = text(0)?;
                let behaviour = self
                    .running
                    .last()
                    .and_then(|name| defs.behaviours.get(*name))
                    .ok_or_else(|| format!("`{name}` needs a running behaviour"))?;
                let export = behaviour.exports.get(key).ok_or_else(|| {
                    format!("behaviour `{}` has no export `{key}`", behaviour.name)
                })?;
                if name == "set_var" {
                    let value = from_script(&args[1], &export.ty)?;
                    self.budget.queue(key.len() + value.bytes());
                    self.writes.insert(key.to_string(), value);
                    Nv::None
                } else {
                    let pending = if self.running.len() == 1 {
                        self.writes.get(key)
                    } else {
                        None
                    };
                    let value = pending.unwrap_or_else(|| &state.exports[&behaviour.name][key]);
                    to_script(value).map_err(|error| error.message)?
                }
            }
            "time" => Nv::Number(state.tick as f64 * dt),
            "dt" => Nv::Number(dt),
            "tick" => Nv::Int(state.tick as i64),
            "random" => Nv::Number(random_unit(&mut self.rng)),
            "random_range" => {
                count(2, 2)?;
                let (low, high) = (number(0)?, number(1)?);
                Nv::Number(low + random_unit(&mut self.rng) * (high - low))
            }
            "random_int" => {
                count(2, 2)?;
                let (low, high) = (integer(0)?, integer(1)?);
                if high <= low {
                    return Err("random_int(low, high) needs high > low".to_string());
                }
                let span = high.wrapping_sub(low) as u64;
                Nv::Int(low.wrapping_add((random_word(&mut self.rng) % span) as i64))
            }
            "root" => id(state.root),
            "scene" => state.scene.map_or(Nv::None, id),
            "parent" => {
                count(1, 1)?;
                state
                    .alive(entity(0)?)
                    .and_then(|entity| entity.parent)
                    .map_or(Nv::None, id)
            }
            "children" => {
                count(1, 1)?;
                ids(state
                    .alive(entity(0)?)
                    .map(|entity| entity.children.clone())
                    .unwrap_or_default())?
            }
            "child_named" => {
                count(2, 2)?;
                let parent = entity(0)?;
                let target_name = text(1)?;
                caches
                    .borrow_mut()
                    .child_named(state, parent, target_name)
                    .map_or(Nv::None, id)
            }
            "find_descendant" => {
                count(2, 2)?;
                let root = entity(0)?;
                let target_name = text(1)?;
                find_descendant_in(state, root, target_name).map_or(Nv::None, id)
            }
            "entity_name" => {
                count(1, 1)?;
                let target = entity(0)?;
                Nv::from(
                    state
                        .alive(target)
                        .and_then(|entity| entity.name.as_deref())
                        .unwrap_or(""),
                )
            }
            "singleton" => {
                count(1, 1)?;
                let target_name = text(0)?;
                caches
                    .borrow_mut()
                    .singleton(state, target_name)
                    .map_or(Nv::None, id)
            }
            "world_position" => {
                count(1, 1)?;
                let target = entity(0)?;
                let (x, y, z) = caches.borrow_mut().world_position(state, target);
                vec3_to_script(x, y, z).map_err(|error| error.message)?
            }
            "world_rotation" => {
                count(1, 1)?;
                let target = entity(0)?;
                let (x, y, z) = caches.borrow_mut().world_rotation(state, target);
                vec3_to_script(x, y, z).map_err(|error| error.message)?
            }
            "is_visible" => {
                count(1, 1)?;
                let target = entity(0)?;
                Nv::Bool(caches.borrow_mut().effective_visible(state, target))
            }
            "is_enabled" => {
                count(1, 1)?;
                let target = entity(0)?;
                Nv::Bool(caches.borrow_mut().effective_enabled(state, target))
            }
            "contacts" => {
                count(1, 1)?;
                let target = entity(0)?;
                let mut items = Vec::new();
                if caches.borrow_mut().effective_enabled(state, target)
                    && let Some(contacts) = state.contacts.get(&target)
                {
                    items.reserve(contacts.len());
                    for contact in contacts {
                        let normal = vec2_to_script(contact.normal.0, contact.normal.1)
                            .map_err(|error| error.message)?;
                        items.push(
                            engine_struct(
                                "contact",
                                &["other", "normal", "trigger"],
                                vec![id(contact.other), normal, Nv::Bool(contact.trigger)],
                                line,
                            )
                            .map_err(|error| error.message)?,
                        );
                    }
                }
                Nv::try_new_array(items, line).map_err(|error| error.message)?
            }
            "raycast3d" => {
                count(4, 4)?;
                let origin = read_vec3_arg(&args[0], name, &usage)?;
                let dir = read_vec3_arg(&args[1], name, &usage)?;
                let max_dist = read_finite_number(&args[2], name, &usage)?;
                let mask = integer(3)?;
                let hit = caches
                    .borrow_mut()
                    .raycast3d(state, origin, dir, max_dist, mask);
                let point = vec3_to_script(hit.point.0, hit.point.1, hit.point.2)
                    .map_err(|error| error.message)?;
                let normal = vec3_to_script(hit.normal.0, hit.normal.1, hit.normal.2)
                    .map_err(|error| error.message)?;
                engine_struct(
                    "raycast3d_hit",
                    &["hit", "entity", "point", "normal", "distance"],
                    vec![
                        Nv::Bool(hit.hit),
                        hit.entity.map_or(Nv::None, id),
                        point,
                        normal,
                        Nv::Number(hit.distance),
                    ],
                    line,
                )
                .map_err(|error| error.message)?
            }
            "ground_height" => {
                count(5, 5)?;
                let x = read_finite_number(&args[0], name, &usage)?;
                let y = read_finite_number(&args[1], name, &usage)?;
                let z = read_finite_number(&args[2], name, &usage)?;
                let radius = read_finite_number(&args[3], name, &usage)?;
                let max_step_up = read_finite_number(&args[4], name, &usage)?;
                let ground = caches
                    .borrow_mut()
                    .ground_height(state, x, y, z, radius, max_step_up);
                let normal = vec3_to_script(ground.normal.0, ground.normal.1, ground.normal.2)
                    .map_err(|error| error.message)?;
                engine_struct(
                    "ground_hit",
                    &[
                        "supported",
                        "y",
                        "normal",
                        "material",
                        "entity",
                        "ceiling_y",
                    ],
                    vec![
                        Nv::Bool(ground.supported),
                        Nv::Number(ground.y),
                        normal,
                        Nv::from(ground.material.as_str()),
                        ground.entity.map_or(Nv::None, id),
                        Nv::Number(ground.ceiling_y),
                    ],
                    line,
                )
                .map_err(|error| error.message)?
            }
            "move_capsule" => {
                count(5, 6)?;
                let pos = read_vec3_arg(&args[0], name, &usage)?;
                let delta = read_vec3_arg(&args[1], name, &usage)?;
                let radius = read_finite_number(&args[2], name, &usage)?;
                let height = read_finite_number(&args[3], name, &usage)?;
                if radius < 0.0 || height < 0.0 {
                    return Err(
                        "move_capsule: `radius` and `height` must be non-negative".to_string()
                    );
                }
                let mask = integer(4)?;
                let step_up = if args.len() == 6 {
                    let s = read_finite_number(&args[5], name, &usage)?;
                    if s < 0.0 {
                        return Err("move_capsule: `step_up` must be non-negative".to_string());
                    }
                    s
                } else {
                    0.0
                };
                let moved = caches
                    .borrow_mut()
                    .move_capsule(state, pos, delta, radius, height, mask, step_up);
                let position = vec3_to_script(moved.position.0, moved.position.1, moved.position.2)
                    .map_err(|error| error.message)?;
                engine_struct(
                    "move_capsule_result",
                    &["position", "hit_wall", "hit_floor", "hit_ceiling", "blocker"],
                    vec![
                        position,
                        Nv::Bool(moved.hit_wall),
                        Nv::Bool(moved.hit_floor),
                        Nv::Bool(moved.hit_ceiling),
                        moved.blocker.map_or(Nv::None, id),
                    ],
                    line,
                )
                .map_err(|error| error.message)?
            }
            "overlap_sphere" => {
                count(3, 3)?;
                let center = read_vec3_arg(&args[0], name, &usage)?;
                let radius = read_finite_number(&args[1], name, &usage)?;
                let mask = integer(2)?;
                let found = caches
                    .borrow_mut()
                    .overlap_sphere(state, center, radius, mask);
                ids(found)?
            }
            "set_visible" => {
                authority_only("visibility")?;
                count(2, 2)?;
                let target = present(0)?;
                let visible = match args.get(1) {
                    Some(Nv::Bool(v)) => *v,
                    _ => return Err(usage()),
                };
                self.request(
                    Effect::SetVisible {
                        entity: target,
                        visible,
                    },
                    line,
                );
                Nv::None
            }
            "set_enabled" => {
                authority_only("enabled state")?;
                count(2, 2)?;
                let target = present(0)?;
                let enabled = match args.get(1) {
                    Some(Nv::Bool(v)) => *v,
                    _ => return Err(usage()),
                };
                self.request(
                    Effect::SetEnabled {
                        entity: target,
                        enabled,
                    },
                    line,
                );
                Nv::None
            }
            "get" => {
                count(2, 2)?;
                let def = component(1)?;
                match state
                    .alive(entity(0)?)
                    .and_then(|entity| entity.components.get(&def.name))
                {
                    Some(values) => record_to_script(def, values).map_err(|error| error.message)?,
                    None => Nv::None,
                }
            }
            "find" => {
                if args.is_empty() {
                    return Err(usage());
                }
                let mut wanted = Vec::with_capacity(args.len());
                for index in 0..args.len() {
                    wanted.push(&component(index)?.name);
                }
                ids(state
                    .entities
                    .iter()
                    .filter(|(_, entity)| {
                        !entity.removing
                            && wanted
                                .iter()
                                .all(|name| entity.components.contains_key(*name))
                    })
                    .map(|(id, _)| *id)
                    .collect())?
            }
            "spawn" | "spawn_child" => {
                authority_only("what exists")?;
                let first = usize::from(name == "spawn_child");
                count(first + 1, first + 2)?;
                let parent = if first == 1 {
                    let parent = entity(0)?;
                    if !exists(parent) {
                        return Err(format!("spawn_child: no entity {parent}"));
                    }
                    parent
                } else {
                    state
                        .scene
                        .filter(|scene| state.alive(*scene).is_some())
                        .unwrap_or(state.root)
                };
                let effect = Effect::Spawn {
                    id: EntityId(self.next_id),
                    parent,
                    prefab: prefab(first)?,
                    overrides: overrides(first + 1)?,
                };
                self.next_id += 1;
                self.request(effect, line);
                Nv::Int(self.next_id as i64 - 1)
            }
            "remove" => {
                authority_only("what exists")?;
                count(1, 1)?;
                let target = present(0)?;
                if target == state.root {
                    return Err("the root entity cannot be removed".to_string());
                }
                self.request(Effect::Remove(target), line);
                Nv::None
            }
            "send" | "send_to" => {
                let first = usize::from(name == "send_to");
                count(first + 1, first + 2)?;
                let target = match first {
                    1 => Target::Entity(present(0)?),
                    _ => Target::Broadcast,
                };
                let (event, payload) = event(first)?;
                let effect = Effect::Send {
                    event,
                    target,
                    payload,
                };
                self.request(effect, line);
                Nv::None
            }
            "set" => {
                count(4, 4)?;
                let def = component(1)?;
                let field = text(2)?;
                let index = def.field_index(field).ok_or_else(|| {
                    format!(
                        "`{}` has no field `{field}`; its fields are: {}",
                        def.name,
                        def.field_names()
                    )
                })?;
                let value = from_script(&args[3], &def.fields[index].ty)
                    .map_err(|problem| format!("{}.{field}: {problem}", def.name))?;
                if let Some(place) = limited.filter(|_| def.replicated) {
                    return Err(format!(
                        "`set` is refused {place}: `{}` is replicated, and only a behaviour that needs authority changes it. Change a component that is not replicated",
                        def.name
                    ));
                }
                let target = present(0)?;
                let lacks =
                    |entity: &crate::world::Entity| !entity.components.contains_key(&def.name);
                if outside && state.alive(target).is_some_and(lacks) {
                    return Err(format!("set: entity {target} has no `{}`", def.name));
                }
                let effect = Effect::Set {
                    entity: target,
                    component: def.name.clone(),
                    field: index,
                    value,
                };
                self.request(effect, line);
                Nv::None
            }
            "load_scene" => {
                authority_only("the scene")?;
                count(1, 1)?;
                self.request(Effect::LoadScene(prefab(0)?), line);
                Nv::None
            }
            "play_sound" => {
                count(2, 2)?;
                let clip = text(0)?;
                let volume = read_finite_number(&args[1], name, &usage)?;
                if volume < 0.0 {
                    return Err("play_sound: volume must be >= 0".to_string());
                }
                self.request(
                    Effect::PlaySound(SoundCue {
                        clip: clip.to_string(),
                        position: None,
                        range: 0.0,
                        volume,
                    }),
                    line,
                );
                Nv::None
            }
            "play_sound_at" => {
                count(4, 4)?;
                let clip = text(0)?;
                let position = match read_vec_arg(&args[1], name, &usage)? {
                    VecArg::V3(x, y, z) => (x, y, z),
                    VecArg::V2(..) => {
                        return Err("play_sound_at: position must be a Vec3".to_string());
                    }
                };
                let range = read_finite_number(&args[2], name, &usage)?;
                if range <= 0.0 {
                    return Err("play_sound_at: range must be > 0".to_string());
                }
                let volume = read_finite_number(&args[3], name, &usage)?;
                if volume < 0.0 {
                    return Err("play_sound_at: volume must be >= 0".to_string());
                }
                self.request(
                    Effect::PlaySound(SoundCue {
                        clip: clip.to_string(),
                        position: Some(position),
                        range,
                        volume,
                    }),
                    line,
                );
                Nv::None
            }
            "players" => Nv::try_new_array(
                state
                    .players
                    .keys()
                    .map(|player| Nv::Int(i64::from(player.0)))
                    .collect(),
                line,
            )
            .map_err(|error| error.message)?,
            "action_held" | "action_value" => {
                count(1, 2)?;
                let action = text(0)?;
                let player = match args.get(1) {
                    None => 0,
                    Some(Nv::Int(player)) => u32::try_from(*player)
                        .map_err(|_| format!("{name}: there is no player {player}"))?,
                    Some(_) => return Err(usage()),
                };
                if !defs.settings.actions.contains_key(action) {
                    let declared: Vec<&str> =
                        defs.settings.actions.keys().map(String::as_str).collect();
                    return Err(format!(
                        "unknown action `{action}`; game.ron declares: {}",
                        match declared.is_empty() {
                            true => "(none)".to_string(),
                            false => declared.join(", "),
                        }
                    ));
                }
                // Of one player, or of them all: held by any, and the
                // largest value.
                let states = state
                    .players
                    .iter()
                    .filter(|(id, _)| player == 0 || **id == PlayerId(player))
                    .filter_map(|(_, player)| player.actions.get(action));
                match name {
                    "action_held" => Nv::Bool(states.into_iter().any(|action| action.held)),
                    _ => Nv::Number(
                        states.fold(0.0, |largest: f64, action| largest.max(action.value)),
                    ),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(result))
    }
}

enum VecArg {
    V2(f64, f64),
    V3(f64, f64, f64),
}

fn check_finite(value: f64, name: &str) -> Result<f64, String> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(format!("{name}: expected a finite Float"))
    }
}

fn vec3_length(x: f64, y: f64, z: f64) -> f64 {
    let m = x.abs().max(y.abs()).max(z.abs());
    if m == 0.0 {
        0.0
    } else {
        let (nx, ny, nz) = (x / m, y / m, z / m);
        m * (nx * nx + ny * ny + nz * nz).sqrt()
    }
}

fn read_finite_number(value: &Nv, name: &str, usage: &impl Fn() -> String) -> Result<f64, String> {
    let raw = match value {
        Nv::Number(v) => *v,
        Nv::Int(v) => *v as f64,
        _ => return Err(usage()),
    };
    check_finite(raw, name)
}

fn read_vec3_arg(
    value: &Nv,
    name: &str,
    usage: &impl Fn() -> String,
) -> Result<(f64, f64, f64), String> {
    match read_vec_arg(value, name, usage)? {
        VecArg::V3(x, y, z) => Ok((x, y, z)),
        VecArg::V2(..) => Err(usage()),
    }
}

fn read_vec_arg(value: &Nv, name: &str, usage: &impl Fn() -> String) -> Result<VecArg, String> {
    let num = |v: &Nv| match v {
        Nv::Number(n) => Some(*n),
        Nv::Int(n) => Some(*n as f64),
        _ => None,
    };
    match value {
        Nv::Struct(record)
            if record.module_path() == ENGINE_MODULE && record.type_name() == "vec2" =>
        {
            let x = record.field("x").and_then(num).ok_or_else(usage)?;
            let y = record.field("y").and_then(num).ok_or_else(usage)?;
            Ok(VecArg::V2(check_finite(x, name)?, check_finite(y, name)?))
        }
        Nv::Struct(record)
            if record.module_path() == ENGINE_MODULE && record.type_name() == "vec3" =>
        {
            let x = record.field("x").and_then(num).ok_or_else(usage)?;
            let y = record.field("y").and_then(num).ok_or_else(usage)?;
            let z = record.field("z").and_then(num).ok_or_else(usage)?;
            Ok(VecArg::V3(
                check_finite(x, name)?,
                check_finite(y, name)?,
                check_finite(z, name)?,
            ))
        }
        Nv::Array(items) if items.len() == 2 => Ok(VecArg::V2(
            read_finite_number(&items[0], name, usage)?,
            read_finite_number(&items[1], name, usage)?,
        )),
        Nv::Array(items) if items.len() == 3 => Ok(VecArg::V3(
            read_finite_number(&items[0], name, usage)?,
            read_finite_number(&items[1], name, usage)?,
            read_finite_number(&items[2], name, usage)?,
        )),
        _ => {
            let x = member(value, "x").and_then(num).ok_or_else(usage)?;
            let y = member(value, "y").and_then(num).ok_or_else(usage)?;
            if let Some(z_val) = member(value, "z") {
                let z = num(z_val).ok_or_else(usage)?;
                Ok(VecArg::V3(
                    check_finite(x, name)?,
                    check_finite(y, name)?,
                    check_finite(z, name)?,
                ))
            } else {
                Ok(VecArg::V2(check_finite(x, name)?, check_finite(y, name)?))
            }
        }
    }
}

/// Pure vector constructors and native Rust math intrinsics.
fn dispatch_pure_math(
    name: &str,
    args: &[Nv],
    usage: &impl Fn() -> String,
) -> Result<Option<Nv>, String> {
    let arity = |n: usize| {
        if args.len() == n {
            Ok(())
        } else {
            Err(usage())
        }
    };
    let finite = |index: usize| read_finite_number(&args[index], name, usage);
    let vec_arg = |index: usize| read_vec_arg(&args[index], name, usage);
    let result = match name {
        "vec2" => {
            arity(2)?;
            let raw = |i: usize| match args.get(i) {
                Some(Nv::Number(v)) => Ok(*v),
                Some(Nv::Int(v)) => Ok(*v as f64),
                _ => Err(usage()),
            };
            vec2_to_script(raw(0)?, raw(1)?).map_err(|error| error.message)?
        }
        "vec3" => {
            arity(3)?;
            let raw = |i: usize| match args.get(i) {
                Some(Nv::Number(v)) => Ok(*v),
                Some(Nv::Int(v)) => Ok(*v as f64),
                _ => Err(usage()),
            };
            vec3_to_script(raw(0)?, raw(1)?, raw(2)?).map_err(|error| error.message)?
        }
        "atan2" => {
            arity(2)?;
            Nv::Number(check_finite(finite(0)?.atan2(finite(1)?), name)?)
        }
        "asin" => {
            arity(1)?;
            let x = finite(0)?;
            if !(-1.0 - 1e-6..=1.0 + 1e-6).contains(&x) {
                return Err(format!("asin: input {x} is outside [-1, 1]"));
            }
            Nv::Number(check_finite(x.clamp(-1.0, 1.0).asin(), name)?)
        }
        "acos" => {
            arity(1)?;
            let x = finite(0)?;
            if !(-1.0 - 1e-6..=1.0 + 1e-6).contains(&x) {
                return Err(format!("acos: input {x} is outside [-1, 1]"));
            }
            Nv::Number(check_finite(x.clamp(-1.0, 1.0).acos(), name)?)
        }
        "atan" => {
            arity(1)?;
            Nv::Number(check_finite(finite(0)?.atan(), name)?)
        }
        "dot" => {
            arity(2)?;
            match (vec_arg(0)?, vec_arg(1)?) {
                (VecArg::V2(ax, ay), VecArg::V2(bx, by)) => {
                    Nv::Number(check_finite(ax * bx + ay * by, name)?)
                }
                (VecArg::V3(ax, ay, az), VecArg::V3(bx, by, bz)) => {
                    Nv::Number(check_finite(ax * bx + ay * by + az * bz, name)?)
                }
                _ => {
                    return Err(
                        "dot(a, b): both arguments must be the same vector type (Vec2 or Vec3)"
                            .to_string(),
                    );
                }
            }
        }
        "cross" => {
            arity(2)?;
            match (vec_arg(0)?, vec_arg(1)?) {
                (VecArg::V3(ax, ay, az), VecArg::V3(bx, by, bz)) => {
                    let cx = check_finite(ay * bz - az * by, name)?;
                    let cy = check_finite(az * bx - ax * bz, name)?;
                    let cz = check_finite(ax * by - ay * bx, name)?;
                    vec3_to_script(cx, cy, cz).map_err(|error| error.message)?
                }
                _ => return Err("cross(a, b): expected two Vec3 arguments".to_string()),
            }
        }
        "length" => {
            arity(1)?;
            match vec_arg(0)? {
                VecArg::V2(x, y) => Nv::Number(check_finite(x.hypot(y), name)?),
                VecArg::V3(x, y, z) => Nv::Number(check_finite(vec3_length(x, y, z), name)?),
            }
        }
        "length_sq" => {
            arity(1)?;
            match vec_arg(0)? {
                VecArg::V2(x, y) => Nv::Number(check_finite(x * x + y * y, name)?),
                VecArg::V3(x, y, z) => Nv::Number(check_finite(x * x + y * y + z * z, name)?),
            }
        }
        "normalize" => {
            arity(1)?;
            match vec_arg(0)? {
                VecArg::V2(x, y) => {
                    let len = x.hypot(y);
                    if len == 0.0 {
                        vec2_to_script(0.0, 0.0).map_err(|error| error.message)?
                    } else {
                        vec2_to_script(check_finite(x / len, name)?, check_finite(y / len, name)?)
                            .map_err(|error| error.message)?
                    }
                }
                VecArg::V3(x, y, z) => {
                    let m = x.abs().max(y.abs()).max(z.abs());
                    if m == 0.0 {
                        vec3_to_script(0.0, 0.0, 0.0).map_err(|error| error.message)?
                    } else {
                        let (nx, ny, nz) = (x / m, y / m, z / m);
                        let len = (nx * nx + ny * ny + nz * nz).sqrt();
                        vec3_to_script(
                            check_finite(nx / len, name)?,
                            check_finite(ny / len, name)?,
                            check_finite(nz / len, name)?,
                        )
                        .map_err(|error| error.message)?
                    }
                }
            }
        }
        "distance" => {
            arity(2)?;
            match (vec_arg(0)?, vec_arg(1)?) {
                (VecArg::V2(ax, ay), VecArg::V2(bx, by)) => {
                    Nv::Number(check_finite((ax - bx).hypot(ay - by), name)?)
                }
                (VecArg::V3(ax, ay, az), VecArg::V3(bx, by, bz)) => {
                    Nv::Number(check_finite(vec3_length(ax - bx, ay - by, az - bz), name)?)
                }
                _ => {
                    return Err(
                        "distance(a, b): both arguments must be the same vector type (Vec2 or Vec3)"
                            .to_string(),
                    );
                }
            }
        }
        "lerp" => {
            arity(3)?;
            let t = finite(2)?;
            let is_num = |v: &Nv| matches!(v, Nv::Number(_) | Nv::Int(_));
            if is_num(&args[0]) && is_num(&args[1]) {
                let (a, b) = (finite(0)?, finite(1)?);
                Nv::Number(check_finite(a + (b - a) * t, name)?)
            } else {
                match (vec_arg(0)?, vec_arg(1)?) {
                    (VecArg::V2(ax, ay), VecArg::V2(bx, by)) => vec2_to_script(
                        check_finite(ax + (bx - ax) * t, name)?,
                        check_finite(ay + (by - ay) * t, name)?,
                    )
                    .map_err(|error| error.message)?,
                    (VecArg::V3(ax, ay, az), VecArg::V3(bx, by, bz)) => vec3_to_script(
                        check_finite(ax + (bx - ax) * t, name)?,
                        check_finite(ay + (by - ay) * t, name)?,
                        check_finite(az + (bz - az) * t, name)?,
                    )
                    .map_err(|error| error.message)?,
                    _ => {
                        return Err(
                            "lerp(a, b, t): `a` and `b` must both be Float, Vec2, or Vec3"
                                .to_string(),
                        );
                    }
                }
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}

impl NyblHost for Host<'_> {
    fn call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        if self.running.len() > 1 && CHANGES_THE_WORLD.contains(&name) {
            // Fatal, so that the answering script cannot catch it and carry
            // on as though the change had been made.
            return Some(Err(NyblError::fatal(
                format!(
                    "`{name}` is refused while answering an ask: answering must not change the world. Return the answer and let the asker send an event"
                ),
                line,
            )));
        }
        // A call that has used what it may gets nothing more. Fatal: the
        // whole call ends, and no script on the way out can catch it.
        if let Some(why) = self.budget.exceeded() {
            return Some(Err(NyblError::fatal(why, line)));
        }
        let result = match name {
            "ask" => self.ask(args, line).map(Some),
            _ => self.dispatch(name, args, line),
        };
        if let Some(why) = self.budget.exceeded() {
            return Some(Err(NyblError::fatal(result.err().unwrap_or(why), line)));
        }
        result
            .map_err(|message| NyblError::runtime(message, line))
            .transpose()
    }

    fn on_print(&mut self, message: &str) {
        self.budget.queue(message.len());
        // The print that goes over is not kept: `print_error` ends the call.
        if self.budget.exceeded().is_none() {
            self.prints.push(message.to_string());
        }
    }

    fn print_error(&self, line: u32) -> Option<NyblError> {
        self.budget
            .exceeded()
            .map(|why| NyblError::fatal(why, line))
    }

    fn on_tick(&mut self) -> Result<(), NyblError> {
        self.budget.tick();
        // Line 0: Nybl reports it where its own step limit would be.
        match self.budget.exceeded() {
            Some(why) => Err(NyblError::fatal(why, 0)),
            None => Ok(()),
        }
    }

    fn function_hint(&self) -> &str {
        static HINT: OnceLock<String> = OnceLock::new();
        HINT.get_or_init(|| {
            let names: Vec<&str> = HOST_API.iter().map(|function| function.name).collect();
            format!("the engine provides: {}", names.join(", "))
        })
    }

    fn resolve_module(&mut self, name: &str) -> Option<Result<String, NyblError>> {
        module_source(self.defs, name).map(Ok)
    }
}
