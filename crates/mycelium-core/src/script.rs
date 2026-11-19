//! Hosting behaviour scripts on the Nybl tree-walker.
//!
//! One [`Script`] is one behaviour file and one Nybl instance, shared by
//! every entity the behaviour is attached to. A handler is a pure function
//! of what it is given: it receives its entity's components and the event
//! payload as values, returns the components, and asks for everything else
//! through host functions that only record a request. Nothing reaches the
//! world until the handler has returned normally.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use nybl::parser::{StmtKind, Visibility};
use nybl::{NyblError, NyblHost, NyblInstance, NyblLimits, PreparedEntry, Value as Nv};
use serde::Serialize;
use sgl_core::SplitMix64;

use crate::defs::{
    BehaviourDef, Definitions, Overrides, REMOVED, RecordDef, SCENE_LOADED, SPAWNED, Settings, TICK,
};
use crate::step::{Queued, Target};
use crate::value::{EntityId, FieldType, Value};
use crate::world::State;

/// Tracked memory one script instance may hold.
const MAX_MEMORY: usize = 16 * 1024 * 1024;

/// Nybl's budget for nested code across active calls. It bounds the native
/// stack a script can use: at 64 the walker stays within 1 MiB even in an
/// unoptimised build, so a runaway recursion ends in a report and not a
/// stack overflow on a default thread or in a browser.
const MAX_NESTING: u32 = 64;

/// The module path Nybl records for structs the engine makes.
const ENGINE_MODULE: &str = "mycelium";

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
        description: "The ids of an entity's children, in the order they were added.",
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
        description: "As `spawn`, as a child of the given entity.",
    },
    HostFunction {
        name: "remove",
        signature: "remove(id)",
        description: "Ask for an entity and its children to be removed once this handler returns.",
    },
    HostFunction {
        name: "send",
        signature: "send(event, payload?)",
        description: "Queue an event for every entity. `payload` is `{field: value}`; fields left out take their declared defaults.",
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
];

/// The limits every script call runs under.
fn limits(settings: &Settings) -> NyblLimits {
    NyblLimits {
        max_steps: settings.max_script_steps,
        max_memory: MAX_MEMORY,
        // Randomness comes from the world's seeded stream, not from the
        // instance's own generator.
        disabled_builtins: BTreeSet::from(["rand".to_string()]),
        max_nesting: MAX_NESTING,
    }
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
    LoadScene(String),
}

/// A script failure: where, and what.
pub(crate) struct Failure {
    /// The module the failure is in; empty for the behaviour's own file.
    pub module: String,
    pub line: Option<u32>,
    pub message: String,
}

impl Failure {
    fn from_nybl(error: &NyblError) -> Self {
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

/// What a handler that returned normally produced.
pub(crate) struct Returned {
    /// The entity's declared components, as returned.
    pub components: Vec<(String, Vec<Value>)>,
    /// Requests, each with the script line that made it.
    pub effects: Vec<(Effect, u32)>,
    pub rng: u64,
    pub next_id: u64,
}

/// Why a script did not load: each problem's line and what it is.
pub(crate) type LoadProblems = Vec<(Option<u32>, String)>;

/// One loaded behaviour script.
pub(crate) struct Script {
    instance: NyblInstance,
    /// Event name to the handler's entry and the line it is declared on.
    handlers: BTreeMap<String, (PreparedEntry, u32)>,
    /// Failures already reported, so each source location is reported once
    /// for as long as this script is loaded.
    reported: BTreeSet<(String, u32)>,
}

impl Script {
    /// Load a behaviour script. Returns the script and what it declares, or
    /// every problem found as (line, message).
    pub fn load(
        name: &str,
        file: &str,
        source: &str,
        defs: &Definitions,
    ) -> Result<(Script, BehaviourDef), LoadProblems> {
        let problem = |error: &NyblError| {
            let failure = Failure::from_nybl(error);
            let message = match failure.module.as_str() {
                "" => failure.message,
                module => format!("in module `{module}`: {}", failure.message),
            };
            vec![(failure.line, message)]
        };
        let statements = nybl::parse(source).map_err(|error| problem(&error))?;
        let mut problems = Vec::new();
        let mut lines = BTreeMap::new();
        for statement in &statements {
            match &statement.kind {
                StmtKind::Let {
                    name,
                    is_const: false,
                    ..
                } => problems.push((
                    Some(statement.line),
                    format!(
                        "top-level `let {name}` is not allowed in a behaviour: state lives in components, where it survives reloads and saves. Use `const` for a constant"
                    ),
                )),
                StmtKind::FnDecl {
                    name,
                    visibility: Visibility::Public,
                    ..
                } => {
                    lines.insert(name.clone(), statement.line);
                }
                _ => {}
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }

        let mut host = Host::new(defs, None);
        let instance = NyblInstance::load(source, &mut host, &limits(&defs.settings))
            .map_err(|error| problem(&error))?;

        let mut components = Vec::new();
        for (component, line) in host.declared {
            if !defs.components.contains_key(&component) {
                problems.push((Some(line), format!("unknown component `{component}`")));
            } else if components.contains(&component) {
                problems.push((
                    Some(line),
                    format!("component `{component}` is declared twice"),
                ));
            } else {
                components.push(component);
            }
        }

        let mut handlers = BTreeMap::new();
        for entry in instance.entry_points() {
            let line = lines.get(entry.name()).copied();
            let Some(event) = entry.name().strip_prefix("on_") else {
                problems.push((
                    line,
                    format!(
                        "`pub fn {}` is not a handler: a handler is named `on_<event>`. Drop `pub` from a helper function",
                        entry.name()
                    ),
                ));
                continue;
            };
            if !defs.events.contains_key(event) {
                problems.push((
                    line,
                    format!(
                        "`{}` handles an event that is not declared: `{event}`",
                        entry.name()
                    ),
                ));
                continue;
            }
            if entry.is_variadic() || entry.arity() != 2 {
                problems.push((
                    line,
                    format!(
                        "a handler takes two parameters: `pub fn {}(me, event)`",
                        entry.name()
                    ),
                ));
                continue;
            }
            match instance.prepare_entry(entry.name()) {
                Ok(prepared) => {
                    handlers.insert(event.to_string(), (prepared, line.unwrap_or(0)));
                }
                Err(error) => problems.push((line, error.message)),
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let def = BehaviourDef {
            name: name.to_string(),
            file: file.to_string(),
            components,
            events: handlers.keys().cloned().collect(),
        };
        let script = Script {
            instance,
            handlers,
            reported: BTreeSet::new(),
        };
        Ok((script, def))
    }

    /// Whether this is the first report for a location since the script was
    /// loaded.
    pub fn first_report(&mut self, module: &str, line: u32) -> bool {
        self.reported.insert((module.to_string(), line))
    }

    /// Run the handler for `event` on `entity`. Returns the outcome and
    /// whatever the script printed.
    pub fn call(
        &mut self,
        defs: &Definitions,
        state: &State,
        behaviour: &BehaviourDef,
        entity: EntityId,
        event: &Queued,
    ) -> (Result<Returned, Failure>, Vec<String>) {
        let Some((entry, line)) = self.handlers.get(&event.name) else {
            return (
                Err(Failure {
                    module: String::new(),
                    line: None,
                    message: format!("no handler for `{}`", event.name),
                }),
                Vec::new(),
            );
        };
        let mut host = Host::new(defs, Some(state));
        let arguments = handler_arguments(defs, state, behaviour, entity, event);
        let result = arguments
            .and_then(|arguments| self.instance.call_prepared(entry, &arguments, &mut host))
            .map_err(|error| Failure::from_nybl(&error))
            .and_then(|returned| {
                returned_components(defs, behaviour, &returned).map_err(|message| Failure {
                    module: String::new(),
                    line: Some(*line),
                    message: format!("`on_{}` {message}", event.name),
                })
            })
            .map(|components| Returned {
                components,
                effects: host.effects,
                rng: host.rng,
                next_id: host.next_id,
            });
        (result, host.prints)
    }
}

/// The `me` and `event` values a handler receives.
fn handler_arguments(
    defs: &Definitions,
    state: &State,
    behaviour: &BehaviourDef,
    entity: EntityId,
    event: &Queued,
) -> Result<[Nv; 2], NyblError> {
    let mut me = vec![("id".to_string(), Nv::Int(entity.0 as i64))];
    let components = state.entities.get(&entity).map(|entity| &entity.components);
    for name in &behaviour.components {
        let Some(def) = defs.components.get(name) else {
            continue;
        };
        let record = match components.and_then(|components| components.get(name)) {
            Some(values) => record_to_script(def, values)?,
            None => record_to_script(def, &def.defaults())?,
        };
        me.push((name.clone(), record));
    }
    let me = Nv::try_new_struct(ENGINE_MODULE.to_string(), "me".to_string(), me, 0)?;
    let payload = match defs.events.get(&event.name) {
        Some(def) => record_to_script(def, &event.payload)?,
        None => Nv::try_new_struct(ENGINE_MODULE.to_string(), event.name.clone(), Vec::new(), 0)?,
    };
    Ok([me, payload])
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
fn member<'a>(value: &'a Nv, name: &str) -> Option<&'a Nv> {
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
fn members(value: &Nv) -> Option<&[(String, Nv)]> {
    match value {
        Nv::Struct(record) => Some(record.fields()),
        Nv::Dict(entries) => Some(entries),
        _ => None,
    }
}

fn record_to_script(def: &RecordDef, values: &[Value]) -> Result<Nv, NyblError> {
    let fields = def
        .fields
        .iter()
        .zip(values)
        .map(|(field, value)| Ok((field.name.clone(), to_script(value)?)))
        .collect::<Result<Vec<_>, NyblError>>()?;
    Nv::try_new_struct(ENGINE_MODULE.to_string(), def.name.clone(), fields, 0)
}

fn vec2_to_script(x: f64, y: f64) -> Result<Nv, NyblError> {
    let fields = vec![
        ("x".to_string(), Nv::Number(x)),
        ("y".to_string(), Nv::Number(y)),
    ];
    Nv::try_new_struct(ENGINE_MODULE.to_string(), "vec2".to_string(), fields, 0)
}

fn to_script(value: &Value) -> Result<Nv, NyblError> {
    Ok(match value {
        Value::Bool(value) => Nv::Bool(*value),
        Value::Int(value) => Nv::Int(*value),
        Value::Float(value) => Nv::Number(*value),
        Value::Str(value) => Nv::from(value.as_str()),
        Value::Vec2(x, y) => vec2_to_script(*x, *y)?,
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
        (FieldType::Vec2, value) => member(value, "x")
            .and_then(number)
            .zip(member(value, "y").and_then(number))
            .map(|(x, y)| Value::Vec2(x, y)),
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
    /// The world as it is now; `None` while the script is loading.
    state: Option<&'a State>,
    /// Components named by `components(..)` while loading, with the line.
    declared: Vec<(String, u32)>,
    rng: u64,
    next_id: u64,
    effects: Vec<(Effect, u32)>,
    prints: Vec<String>,
}

impl<'a> Host<'a> {
    fn new(defs: &'a Definitions, state: Option<&'a State>) -> Self {
        Self {
            defs,
            state,
            declared: Vec::new(),
            rng: state.map_or(0, |state| state.rng),
            next_id: state.map_or(0, |state| state.next_id),
            effects: Vec::new(),
            prints: Vec::new(),
        }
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

        let Some(state) = self.state else {
            if !HOST_API.iter().any(|function| function.name == name) {
                return Ok(None);
            }
            if name != "components" {
                return Err(format!(
                    "`{name}` can only be called from a handler, not while the script loads"
                ));
            }
            for index in 0..args.len() {
                self.declared.push((text(index)?.to_string(), line));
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
                        .get(name)
                        .ok_or_else(|| format!("unknown component `{name}`"))?;
                    Ok((name.clone(), partial_record(def, fields)?))
                })
                .collect()
        };
        let event = |index: usize| -> Result<(String, Vec<Value>), String> {
            let name = text(index)?;
            let def = defs
                .events
                .get(name)
                .ok_or_else(|| format!("unknown event `{name}`"))?;
            if [TICK, SPAWNED, REMOVED, SCENE_LOADED].contains(&name) {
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
        let dt = 1.0 / f64::from(defs.settings.tick_rate);
        let id = |id: EntityId| Nv::Int(id.0 as i64);
        let ids = |ids: Vec<EntityId>| {
            Nv::try_new_array(ids.into_iter().map(id).collect(), line)
                .map_err(|error| error.message)
        };

        if matches!(name, "time" | "dt" | "tick" | "random" | "root" | "scene") {
            count(0, 0)?;
        }
        let result = match name {
            "components" => {
                return Err(
                    "`components` must be called at the top of the script, not from a handler"
                        .to_string(),
                );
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
            "vec2" => {
                count(2, 2)?;
                vec2_to_script(number(0)?, number(1)?).map_err(|error| error.message)?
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
                let first = usize::from(name == "spawn_child");
                count(first + 1, first + 2)?;
                let parent = if first == 1 {
                    let parent = entity(0)?;
                    if state.alive(parent).is_none() {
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
                self.effects.push((effect, line));
                Nv::Int(self.next_id as i64 - 1)
            }
            "remove" => {
                count(1, 1)?;
                let target = entity(0)?;
                if target == state.root {
                    return Err("the root entity cannot be removed".to_string());
                }
                self.effects.push((Effect::Remove(target), line));
                Nv::None
            }
            "send" | "send_to" => {
                let first = usize::from(name == "send_to");
                count(first + 1, first + 2)?;
                let target = match first {
                    1 => Target::Entity(entity(0)?),
                    _ => Target::Broadcast,
                };
                let (event, payload) = event(first)?;
                let effect = Effect::Send {
                    event,
                    target,
                    payload,
                };
                self.effects.push((effect, line));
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
                let effect = Effect::Set {
                    entity: entity(0)?,
                    component: def.name.clone(),
                    field: index,
                    value,
                };
                self.effects.push((effect, line));
                Nv::None
            }
            "load_scene" => {
                count(1, 1)?;
                self.effects.push((Effect::LoadScene(prefab(0)?), line));
                Nv::None
            }
            _ => return Ok(None),
        };
        Ok(Some(result))
    }
}

impl NyblHost for Host<'_> {
    fn call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        self.dispatch(name, args, line)
            .map_err(|message| NyblError::runtime(message, line))
            .transpose()
    }

    fn on_print(&mut self, message: &str) {
        self.prints.push(message.to_string());
    }

    fn function_hint(&self) -> &str {
        static HINT: OnceLock<String> = OnceLock::new();
        HINT.get_or_init(|| {
            let names: Vec<&str> = HOST_API.iter().map(|function| function.name).collect();
            format!("the engine provides: {}", names.join(", "))
        })
    }

    fn resolve_module(&mut self, name: &str) -> Option<Result<String, NyblError>> {
        nybl::stdlib::resolve(name).map(|source| Ok(source.to_string()))
    }
}
