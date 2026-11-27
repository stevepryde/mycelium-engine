//! Definitions: what a game declares, and how each file kind is read.
//!
//! Every definition is keyed by name and owns the path of the file it came
//! from, so one definition can be replaced without touching the others.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Serialize;

use crate::ron::{self, Node};
use crate::value::{FieldType, Value};
use crate::wiring::FileWiring;

/// The built-in transform component.
pub const TRANSFORM: &str = "transform";
/// The built-in spatial transform component.
pub const TRANSFORM3D: &str = "transform3d";

/// Engine event: broadcast once per step. Payload `dt`.
pub const TICK: &str = "tick";
/// Engine event: sent to an entity once it and its children exist.
pub const SPAWNED: &str = "spawned";
/// Engine event: sent to an entity that is being removed.
pub const REMOVED: &str = "removed";
/// Engine event: broadcast after a scene is loaded. Payload `scene`.
pub const SCENE_LOADED: &str = "scene_loaded";
/// Engine event: broadcast when a player's input action becomes held.
/// Payload `action` and `player`.
pub const ACTION_PRESSED: &str = "action_pressed";
/// Engine event: broadcast when a player's input action stops being held.
/// Payload `action` and `player`.
pub const ACTION_RELEASED: &str = "action_released";
/// Engine event: broadcast when a player joins. Payload `player`.
pub const PLAYER_JOINED: &str = "player_joined";
/// Engine event: broadcast when a player leaves. Payload `player`.
pub const PLAYER_LEFT: &str = "player_left";

/// The role a process runs its world in ([`crate::World::with_role`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Role {
    /// Authority and presentation in one process: a solo game.
    Standalone,
    /// Authority without presentation.
    Server,
    /// Presentation of a copy of a server's replicated state.
    Client,
}

impl Role {
    /// Whether a world in this role decides what happens: it runs the
    /// engine's systems and the game's logic, and owns every entity.
    pub fn is_authority(self) -> bool {
        self != Role::Client
    }

    /// Whether a world in this role runs the handlers and answers of a
    /// behaviour on `side`.
    pub fn runs(self, side: Side) -> bool {
        match (self, side) {
            (Role::Standalone, _) | (_, Side::Any) => true,
            (Role::Server, side) => side == Side::Authority,
            (Role::Client, side) => side == Side::Presentation,
        }
    }
}

/// What a behaviour needs of the process it runs in, stated with
/// `side(..)` at the top of its script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// It decides what happens: it runs standalone and on a server.
    #[default]
    Authority,
    /// It shows what happened: it runs standalone and on a client.
    Presentation,
    /// It needs neither: it runs in every role.
    Any,
}

impl Side {
    /// The side `side(..)` names in a script.
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "authority" => Some(Side::Authority),
            "presentation" => Some(Side::Presentation),
            "any" => Some(Side::Any),
            _ => None,
        }
    }
}

/// What a content file is, decided by its name alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum FileKind {
    /// `game.ron`
    Settings,
    /// `<name>.component.ron`
    Component,
    /// `<name>.event.ron`
    Event,
    /// `<name>.ask.ron`
    Ask,
    /// `<name>.prefab.ron`
    Prefab,
    /// `<name>.behaviour.nybl`
    Behaviour,
    /// `<name>.module.nybl`
    Module,
}

impl FileKind {
    /// The kind and definition name of a content path, or `None` for a file
    /// the engine does not load (an asset).
    pub fn of(path: &str) -> Option<(FileKind, &str)> {
        let file = path.rsplit('/').next().unwrap_or(path);
        if path == "game.ron" {
            return Some((FileKind::Settings, "game"));
        }
        let kinds = [
            (".component.ron", FileKind::Component),
            (".event.ron", FileKind::Event),
            (".ask.ron", FileKind::Ask),
            (".prefab.ron", FileKind::Prefab),
            (".behaviour.nybl", FileKind::Behaviour),
            (".module.nybl", FileKind::Module),
        ];
        kinds
            .into_iter()
            .find_map(|(suffix, kind)| Some((kind, file.strip_suffix(suffix)?)))
    }
}

/// Whether `name` can name a definition or field: lower snake case, and
/// usable as a Nybl identifier, because scripts write `me.<component>` and
/// `on_<event>`.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let snake = chars.next().is_some_and(|ch| ch.is_ascii_lowercase())
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
    if !snake {
        return Err(format!(
            "`{name}` is not a valid name: use lower snake case (a-z, 0-9, _), starting with a letter"
        ));
    }
    if nybl::parse(&format!("let {name} = 0")).is_err() {
        return Err(format!("`{name}` is a reserved word in Nybl"));
    }
    Ok(())
}

/// One declared field of a component or event payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldDef {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: FieldType,
    pub default: Value,
}

/// A named, typed record: a component, or an event and its payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecordDef {
    pub name: String,
    pub description: String,
    /// The declaring file; `None` when the engine declares it.
    pub file: Option<String>,
    pub fields: Vec<FieldDef>,
    /// For a component: a server sends its values to clients, and a client
    /// cannot change them. Always `false` for an event.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub replicated: bool,
}

impl RecordDef {
    /// A record declared by the engine in Rust. A field's default is given
    /// with its type; pass `ty.zero()` for the usual one.
    pub fn builtin(name: &str, description: &str, fields: Vec<(&str, FieldType, Value)>) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            file: None,
            fields: fields
                .into_iter()
                .map(|(name, ty, default)| FieldDef {
                    name: name.to_string(),
                    ty,
                    default,
                })
                .collect(),
            replicated: false,
        }
    }

    /// This component, replicated or not: see [`Self::replicated`].
    pub fn with_replicated(mut self, replicated: bool) -> Self {
        self.replicated = replicated;
        self
    }

    pub fn field_index(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }

    pub fn defaults(&self) -> Vec<Value> {
        self.fields
            .iter()
            .map(|field| field.default.clone())
            .collect()
    }

    /// Read a declaration: `(description: "..", <fields_key>: (name: (type:
    /// T, default: v), ..))`. A component, whose fields are under `fields`,
    /// may also say `replicated: true`.
    pub(crate) fn from_ron(
        name: &str,
        file: &str,
        node: &Node,
        fields_key: &str,
    ) -> Result<Self, ron::Error> {
        let component = fields_key == "fields";
        let top = match component {
            true => node.as_struct(&["description", "replicated", fields_key])?,
            false => node.as_struct(&["description", fields_key])?,
        };
        Ok(Self {
            name: name.to_string(),
            description: description(&top)?,
            file: Some(file.to_string()),
            fields: fields_from_ron(top.get(fields_key))?,
            replicated: match top.get("replicated") {
                Some(node) => node.as_bool()?,
                None => false,
            },
        })
    }

    /// Read `(field: value, ..)` against this declaration. Fields not given
    /// are absent from the result.
    pub(crate) fn values_from_ron(&self, node: &Node) -> Result<Vec<(usize, Value)>, ron::Error> {
        let mut values = Vec::new();
        for field in node.as_fields()? {
            let Some(index) = self.field_index(&field.name) else {
                return Err(ron::Error::new(
                    field.line,
                    format!(
                        "`{}` has no field `{}`; its fields are: {}",
                        self.name,
                        field.name,
                        self.field_names()
                    ),
                ));
            };
            values.push((index, self.fields[index].ty.value_from_ron(&field.value)?));
        }
        Ok(values)
    }

    pub(crate) fn field_names(&self) -> String {
        let names: Vec<&str> = self
            .fields
            .iter()
            .map(|field| field.name.as_str())
            .collect();
        if names.is_empty() {
            "(none)".to_string()
        } else {
            names.join(", ")
        }
    }
}

/// Read `(name: (type: T, default: v), ..)`.
fn fields_from_ron(declared: Option<&Node>) -> Result<Vec<FieldDef>, ron::Error> {
    let mut fields = Vec::new();
    for field in declared.map(Node::as_fields).transpose()?.unwrap_or(&[]) {
        check_name(&field.name).map_err(|message| ron::Error::new(field.line, message))?;
        let (ty, default) = typed_default(&field.value, &format!("field `{}`", field.name))?;
        fields.push(FieldDef {
            name: field.name.clone(),
            ty,
            default,
        });
    }
    Ok(fields)
}

/// Read `(type: T, default: v)`. Without a default, the type's zero.
fn typed_default(node: &Node, what: &str) -> Result<(FieldType, Value), ron::Error> {
    let spec = node.as_struct(&["type", "default"])?;
    let Some(ty) = spec.get("type") else {
        return Err(node.error(format!("{what} needs a `type`")));
    };
    let ty = FieldType::from_ron(ty)?;
    let default = match spec.get("default") {
        Some(default) => ty.value_from_ron(default)?,
        None => ty.zero(),
    };
    Ok((ty, default))
}

fn description(top: &ron::Struct<'_>) -> Result<String, ron::Error> {
    match top.get("description") {
        Some(node) => Ok(node.as_str()?.to_string()),
        None => Ok(String::new()),
    }
}

/// A declared question: typed parameters, and a typed answer with the
/// answer given when nothing on the entity answers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AskDef {
    /// The ask's name, description and file, with its parameters as fields.
    pub params: RecordDef,
    /// The type of the answer.
    pub answer: FieldType,
    /// The answer when no behaviour on the entity answers, or the answer
    /// could not be had.
    pub default: Value,
}

impl AskDef {
    /// Read `(description: "..", params: (name: (type: T, default: v), ..),
    /// answer: (type: T, default: v))`.
    pub(crate) fn from_ron(name: &str, file: &str, node: &Node) -> Result<Self, ron::Error> {
        let top = node.as_struct(&["description", "params", "answer"])?;
        let Some(answer) = top.get("answer") else {
            return Err(node.error("an ask needs an `answer: (type: .., default: ..)`"));
        };
        let (answer, default) = typed_default(answer, "`answer`")?;
        Ok(Self {
            params: RecordDef {
                name: name.to_string(),
                description: description(&top)?,
                file: Some(file.to_string()),
                fields: fields_from_ron(top.get("params"))?,
                replicated: false,
            },
            answer,
            default,
        })
    }
}

/// A shared Nybl module: functions, constants and types that behaviours
/// import with `use <name>`. It holds no state.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModuleDef {
    pub name: String,
    pub file: String,
    /// The game modules it imports itself.
    pub imports: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) source: String,
    #[serde(skip)]
    pub(crate) wiring: FileWiring,
}

/// `game.ron`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Settings {
    pub title: String,
    /// The prefab loaded as the first scene.
    pub start_scene: Option<String>,
    /// The prefab the root entity is built from.
    pub root: Option<String>,
    /// Simulation steps per second.
    pub tick_rate: u32,
    /// Longest chain of events one event may cause within a step.
    pub max_event_chain: u32,
    /// Most events one step delivers.
    pub max_events_per_step: u32,
    /// Interpreter steps one script call may take.
    pub max_script_steps: u64,
    /// Input actions: each action's name with the names of what is bound to
    /// it, as written. The client decides what a binding name means.
    pub actions: BTreeMap<String, Vec<String>>,
    /// The logical canvas the game draws on, as (width, height) in pixels.
    pub canvas: (u32, u32),
    /// The canvas background, as `#rrggbb`.
    pub background: String,
}

/// The largest canvas side `game.ron` may ask for.
const MAX_CANVAS: i64 = 16_384;

impl Default for Settings {
    fn default() -> Self {
        Self {
            title: String::new(),
            start_scene: None,
            root: None,
            tick_rate: 60,
            max_event_chain: 64,
            max_events_per_step: 10_000,
            max_script_steps: 100_000,
            actions: BTreeMap::new(),
            canvas: (960, 540),
            background: "#000000".to_string(),
        }
    }
}

impl Settings {
    pub(crate) fn from_ron(node: &Node) -> Result<Self, ron::Error> {
        let top = node.as_struct(&[
            "title",
            "start_scene",
            "root",
            "tick_rate",
            "max_event_chain",
            "max_events_per_step",
            "max_script_steps",
            "actions",
            "canvas",
            "background",
        ])?;
        let mut settings = Settings::default();
        let text = |key: &str| top.get(key).map(|node| node.as_str().map(str::to_string));
        let count = |key: &str, max: i64| {
            top.get(key).map(|node| match node.as_int()? {
                value if (1..=max).contains(&value) => Ok(value),
                _ => Err(node.error(format!("`{key}` must be between 1 and {max}"))),
            })
        };
        if let Some(title) = text("title") {
            settings.title = title?;
        }
        settings.start_scene = text("start_scene").transpose()?;
        settings.root = text("root").transpose()?;
        if let Some(value) = count("tick_rate", 1000) {
            settings.tick_rate = value? as u32;
        }
        if let Some(value) = count("max_event_chain", u32::MAX as i64) {
            settings.max_event_chain = value? as u32;
        }
        if let Some(value) = count("max_events_per_step", u32::MAX as i64) {
            settings.max_events_per_step = value? as u32;
        }
        if let Some(value) = count("max_script_steps", i64::MAX) {
            settings.max_script_steps = value? as u64;
        }
        if let Some(actions) = top.get("actions") {
            for action in actions.as_fields()? {
                check_name(&action.name)
                    .map_err(|message| ron::Error::new(action.line, message))?;
                let bindings = action
                    .value
                    .as_list()?
                    .iter()
                    .map(|binding| binding.as_str().map(str::to_string))
                    .collect::<Result<_, _>>()?;
                settings.actions.insert(action.name.clone(), bindings);
            }
        }
        if let Some(canvas) = top.get("canvas") {
            let side = |node: &Node| match node.as_int()? {
                value if (1..=MAX_CANVAS).contains(&value) => Ok(value as u32),
                _ => Err(node.error(format!("a canvas side must be between 1 and {MAX_CANVAS}"))),
            };
            settings.canvas = match &canvas.kind {
                ron::Kind::Tuple(None, sides) if sides.len() == 2 => {
                    (side(&sides[0])?, side(&sides[1])?)
                }
                _ => return Err(canvas.error("expected `canvas: (width, height)`")),
            };
        }
        if let Some(background) = top.get("background") {
            let colour = background.as_str()?;
            let hex = colour.strip_prefix('#').unwrap_or("");
            if hex.len() != 6 || !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return Err(background.error("expected `background: \"#rrggbb\"`"));
            }
            settings.background = colour.to_string();
        }
        Ok(settings)
    }
}

/// Component values laid over an entity: each component's name with the
/// fields given for it, as (index of the field in the declaration, value).
pub type Overrides = Vec<(String, Vec<(usize, Value)>)>;

/// A prefab file.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PrefabDef {
    pub name: String,
    pub description: String,
    pub file: String,
    pub root: PrefabNode,
}

/// One entity in a prefab: an optional prefab to start from, then what this
/// node adds or overrides.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PrefabNode {
    pub line: u32,
    /// Optional non-empty sibling key for stable hot-reload matching (child nodes only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The prefab this entity starts as.
    pub prefab: Option<String>,
    /// Optional non-empty name for hierarchy lookup.
    pub name: Option<String>,
    /// Optional local visibility override (`None` inherits from `prefab` or defaults to `true`).
    pub visible: Option<bool>,
    /// Optional local enabled override (`None` inherits from `prefab` or defaults to `true`).
    pub enabled: Option<bool>,
    /// Optional persistence override (`None` inherits from `prefab` or defaults to `false`).
    pub persistent: Option<bool>,
    /// The component fields given here. Fields not given keep the value
    /// from `prefab`, else the default.
    pub components: Overrides,
    pub behaviours: Vec<String>,
    pub children: Vec<PrefabNode>,
}

impl PrefabDef {
    pub(crate) fn from_ron(
        name: &str,
        file: &str,
        node: &Node,
        components: &BTreeMap<String, RecordDef>,
    ) -> Result<Self, ron::Error> {
        let top = node.as_struct(&[
            "description",
            "prefab",
            "name",
            "visible",
            "enabled",
            "persistent",
            "components",
            "behaviours",
            "children",
        ])?;
        Ok(Self {
            name: name.to_string(),
            description: description(&top)?,
            file: file.to_string(),
            root: PrefabNode::from_ron(node, &top, components)?,
        })
    }
}

impl PrefabNode {
    fn from_ron(
        node: &Node,
        fields: &ron::Struct<'_>,
        components: &BTreeMap<String, RecordDef>,
    ) -> Result<Self, ron::Error> {
        let mut out = PrefabNode {
            line: node.line,
            key: None,
            prefab: None,
            name: None,
            visible: None,
            enabled: None,
            persistent: None,
            components: Vec::new(),
            behaviours: Vec::new(),
            children: Vec::new(),
        };
        if let Some(key) = fields.get("key") {
            let text = key.as_str()?;
            if text.is_empty() {
                return Err(key.error("child `key` must not be empty"));
            }
            out.key = Some(text.to_string());
        }
        if let Some(prefab) = fields.get("prefab") {
            out.prefab = Some(prefab.as_str()?.to_string());
        }
        if let Some(name) = fields.get("name") {
            let text = name.as_str()?;
            if !text.is_empty() {
                out.name = Some(text.to_string());
            }
        }
        if let Some(visible) = fields.get("visible") {
            out.visible = Some(visible.as_bool()?);
        }
        if let Some(enabled) = fields.get("enabled") {
            out.enabled = Some(enabled.as_bool()?);
        }
        if let Some(persistent) = fields.get("persistent") {
            out.persistent = Some(persistent.as_bool()?);
        }
        if let Some(given) = fields.get("components") {
            for component in given.as_fields()? {
                let Some(def) = components.get(&component.name) else {
                    return Err(ron::Error::new(
                        component.line,
                        format!("unknown component `{}`", component.name),
                    ));
                };
                out.components.push((
                    component.name.clone(),
                    def.values_from_ron(&component.value)?,
                ));
            }
        }
        if let Some(behaviours) = fields.get("behaviours") {
            for behaviour in behaviours.as_list()? {
                let name = behaviour.as_str()?;
                if out.behaviours.iter().any(|existing| existing == name) {
                    return Err(behaviour.error(format!("behaviour `{name}` is attached twice")));
                }
                out.behaviours.push(name.to_string());
            }
        }
        if let Some(children) = fields.get("children") {
            let mut seen_keys = BTreeSet::new();
            for child in children.as_list()? {
                let fields = child.as_struct(&[
                    "key",
                    "prefab",
                    "name",
                    "visible",
                    "enabled",
                    "persistent",
                    "components",
                    "behaviours",
                    "children",
                ])?;
                let parsed = Self::from_ron(child, &fields, components)?;
                if let Some(ref key) = parsed.key
                    && !seen_keys.insert(key.clone())
                {
                    let line = fields.get("key").map_or(child.line, |node| node.line);
                    return Err(ron::Error::new(line, format!("duplicate child key `{key}`")));
                }
                out.children.push(parsed);
            }
        }
        Ok(out)
    }

    /// Every node in this tree, this one first.
    pub(crate) fn walk<'a>(&'a self, visit: &mut impl FnMut(&'a PrefabNode)) {
        visit(self);
        for child in &self.children {
            child.walk(visit);
        }
    }
}

/// A behaviour variable declared with `export_var`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExportDef {
    #[serde(rename = "type")]
    pub ty: FieldType,
    pub default: Value,
}

/// What the engine learned from loading one behaviour script.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BehaviourDef {
    pub name: String,
    pub file: String,
    /// The roles its handlers and answers run in.
    pub side: Side,
    /// The components its handlers receive, in declared order.
    pub components: Vec<String>,
    /// Variables shared by every entity running this behaviour in the world.
    pub exports: BTreeMap<String, ExportDef>,
    /// The events it handles.
    pub events: BTreeSet<String>,
    /// The game modules it imports, directly or through another module.
    pub modules: BTreeSet<String>,
    /// For each event it handles, the events that handler may send.
    pub sends: BTreeMap<String, BTreeSet<String>>,
    /// The asks it answers.
    pub answers: BTreeSet<String>,
    /// The asks it puts to entities.
    pub puts: BTreeSet<String>,
}

/// Everything a loaded game declares, plus what the engine declares.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Definitions {
    pub settings: Settings,
    pub components: BTreeMap<String, RecordDef>,
    pub events: BTreeMap<String, RecordDef>,
    pub asks: BTreeMap<String, AskDef>,
    pub modules: BTreeMap<String, ModuleDef>,
    pub prefabs: BTreeMap<String, PrefabDef>,
    pub behaviours: BTreeMap<String, BehaviourDef>,
}

impl Definitions {
    /// Definitions holding only what the engine declares.
    pub(crate) fn engine() -> Self {
        let mut defs = Self::default();
        let transform = RecordDef::builtin(
            TRANSFORM,
            "Where the entity is, relative to its parent. Rotation is in radians.",
            vec![
                ("position", FieldType::Vec2, Value::Vec2(0.0, 0.0)),
                ("rotation", FieldType::Float, Value::Float(0.0)),
                ("scale", FieldType::Vec2, Value::Vec2(1.0, 1.0)),
            ],
        )
        .with_replicated(true);
        defs.components.insert(transform.name.clone(), transform);
        let transform3d = RecordDef::builtin(
            TRANSFORM3D,
            "Local 3D position in metres, intrinsic XYZ Euler rotation in radians, and scale. Right-handed, Y up.",
            vec![
                ("position", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("rotation", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("scale", FieldType::Vec3, Value::Vec3(1.0, 1.0, 1.0)),
            ],
        )
        .with_replicated(true);
        defs.components
            .insert(transform3d.name.clone(), transform3d);
        let action = || {
            vec![
                ("action", FieldType::Str, Value::Str(String::new())),
                ("player", FieldType::Int, Value::Int(0)),
            ]
        };
        for event in [
            RecordDef::builtin(
                TICK,
                "Broadcast once per step. `dt` is the step length in seconds.",
                vec![("dt", FieldType::Float, Value::Float(0.0))],
            ),
            RecordDef::builtin(
                SPAWNED,
                "Sent to an entity once it and its children exist.",
                vec![],
            ),
            RecordDef::builtin(
                REMOVED,
                "Sent to an entity that is being removed, before it is deleted at the end of the step.",
                vec![],
            ),
            RecordDef::builtin(
                SCENE_LOADED,
                "Broadcast after a scene is loaded. `scene` is its prefab name.",
                vec![("scene", FieldType::Str, Value::Str(String::new()))],
            ),
            RecordDef::builtin(
                ACTION_PRESSED,
                "Broadcast when a player's input action becomes held. `action` is its name and `player` the player's number.",
                action(),
            ),
            RecordDef::builtin(
                ACTION_RELEASED,
                "Broadcast when a player's input action stops being held. `action` is its name and `player` the player's number.",
                action(),
            ),
            RecordDef::builtin(
                PLAYER_JOINED,
                "Broadcast when a player joins: the local player when a standalone game starts, and each connection on a server. `player` is the player's number.",
                vec![("player", FieldType::Int, Value::Int(0))],
            ),
            RecordDef::builtin(
                PLAYER_LEFT,
                "Broadcast when a player leaves, after the actions the player held are released. `player` is the player's number.",
                vec![("player", FieldType::Int, Value::Int(0))],
            ),
        ] {
            defs.events.insert(event.name.clone(), event);
        }
        defs
    }

    /// Whether a behaviour that runs in `role` handles `event`.
    pub(crate) fn handled(&self, event: &str, role: Role) -> bool {
        self.behaviours
            .values()
            .any(|behaviour| role.runs(behaviour.side) && behaviour.events.contains(event))
    }
}

/// Prefab references that cannot be followed: a name with no file, a
/// cycle, or a child key that collides with one inherited through `prefab`.
/// Each is (file, line, message).
pub(crate) fn check_prefab_references(
    prefabs: &BTreeMap<String, PrefabDef>,
    prefab_files: &BTreeSet<String>,
) -> Vec<(String, u32, String)> {
    let mut problems = Vec::new();
    for def in prefabs.values() {
        def.root.walk(&mut |node| {
            let Some(target) = &node.prefab else { return };
            if !prefab_files.contains(target) {
                problems.push((
                    def.file.clone(),
                    node.line,
                    format!("unknown prefab `{target}`"),
                ));
            } else if let Some(path) = path_to(prefabs, target, &def.name) {
                problems.push((
                    def.file.clone(),
                    node.line,
                    format!(
                        "prefab `{}` contains itself: {} -> {}",
                        def.name,
                        def.name,
                        path.join(" -> ")
                    ),
                ));
            } else if !node.children.is_empty() {
                let inherited = inherited_child_keys(prefabs, target);
                for child in &node.children {
                    if let Some(ref key) = child.key
                        && let Some(&(source_prefab, _)) = inherited.get(key.as_str())
                    {
                        problems.push((
                            def.file.clone(),
                            child.line,
                            format!(
                                "duplicate child key `{key}`: inherited prefab `{source_prefab}` already defines a child with that key"
                            ),
                        ));
                    }
                }
            }
        });
    }
    problems
}

/// Child key conflicts where a prefab in `changed` introduces a child key
/// already defined by another prefab that inherits from it. Each is
/// (file, line, message) attributed to the changed base prefab.
pub(crate) fn check_inherited_key_conflicts(
    prefabs: &BTreeMap<String, PrefabDef>,
    changed: &BTreeSet<String>,
) -> Vec<(String, u32, String)> {
    let mut problems = Vec::new();
    for def in prefabs.values() {
        if changed.contains(&def.name) {
            continue;
        }
        def.root.walk(&mut |node| {
            let Some(target) = &node.prefab else { return };
            if node.children.is_empty() {
                return;
            }
            let inherited = inherited_child_keys(prefabs, target);
            for child in &node.children {
                if let Some(ref key) = child.key
                    && let Some(&(source_prefab, source_line)) = inherited.get(key.as_str())
                    && changed.contains(source_prefab)
                    && let Some(source_def) = prefabs.get(source_prefab)
                {
                    problems.push((
                        source_def.file.clone(),
                        source_line,
                        format!(
                            "duplicate child key `{key}`: prefab `{}` inherits from `{source_prefab}` and already defines a child with that key",
                            def.name
                        ),
                    ));
                }
            }
        });
    }
    problems
}

/// Child keys contributed directly or transitively by `prefab`'s root
/// (and anything its root inherits via `prefab:`), mapping
/// `key -> (declaring_prefab_name, child_line)`.
fn inherited_child_keys<'a>(
    prefabs: &'a BTreeMap<String, PrefabDef>,
    prefab: &'a str,
) -> BTreeMap<&'a str, (&'a str, u32)> {
    let mut keys = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut chain = Vec::new();
    let mut current = Some(prefab);
    while let Some(name) = current {
        if !seen.insert(name) {
            break;
        }
        let Some(def) = prefabs.get(name) else {
            break;
        };
        chain.push((name, &def.root));
        current = def.root.prefab.as_deref();
    }
    for (name, root) in chain.into_iter().rev() {
        for child in &root.children {
            if let Some(ref key) = child.key {
                keys.entry(key.as_str()).or_insert((name, child.line));
            }
        }
    }
    keys
}

/// The chain of prefab references leading from `from` to `goal`, if any.
fn path_to<'a>(
    prefabs: &'a BTreeMap<String, PrefabDef>,
    from: &'a str,
    goal: &str,
) -> Option<Vec<&'a str>> {
    // Breadth first, remembering how each prefab was reached.
    let mut reached_from: BTreeMap<&str, &str> = BTreeMap::new();
    let mut seen = BTreeSet::from([from]);
    let mut queue = VecDeque::from([from]);
    while let Some(current) = queue.pop_front() {
        if current == goal {
            let mut path = vec![current];
            while let Some(previous) = reached_from.get(path[path.len() - 1]) {
                path.push(previous);
            }
            path.reverse();
            return Some(path);
        }
        let Some(def) = prefabs.get(current) else {
            continue;
        };
        def.root.walk(&mut |node| {
            if let Some(next) = &node.prefab
                && seen.insert(next)
            {
                reached_from.insert(next, current);
                queue.push_back(next);
            }
        });
    }
    None
}
