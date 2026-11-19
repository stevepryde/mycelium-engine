//! Definitions: what a game declares, and how each file kind is read.
//!
//! Every definition is keyed by name and owns the path of the file it came
//! from, so one definition can be replaced without touching the others.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Serialize;

use crate::ron::{self, Node};
use crate::value::{FieldType, Value};

/// The built-in transform component.
pub const TRANSFORM: &str = "transform";

/// Engine event: broadcast once per step. Payload `dt`.
pub const TICK: &str = "tick";
/// Engine event: sent to an entity once it and its children exist.
pub const SPAWNED: &str = "spawned";
/// Engine event: sent to an entity that is being removed.
pub const REMOVED: &str = "removed";
/// Engine event: broadcast after a scene is loaded. Payload `scene`.
pub const SCENE_LOADED: &str = "scene_loaded";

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
        }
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
    /// T, default: v), ..))`.
    pub(crate) fn from_ron(
        name: &str,
        file: &str,
        node: &Node,
        fields_key: &str,
    ) -> Result<Self, ron::Error> {
        let top = node.as_struct(&["description", fields_key])?;
        let mut fields = Vec::new();
        if let Some(declared) = top.get(fields_key) {
            for field in declared.as_fields()? {
                check_name(&field.name).map_err(|message| ron::Error::new(field.line, message))?;
                let spec = field.value.as_struct(&["type", "default"])?;
                let Some(ty) = spec.get("type") else {
                    return Err(field
                        .value
                        .error(format!("field `{}` needs a `type`", field.name)));
                };
                let ty = FieldType::from_ron(ty)?;
                let default = match spec.get("default") {
                    Some(default) => ty.value_from_ron(default)?,
                    None => ty.zero(),
                };
                fields.push(FieldDef {
                    name: field.name.clone(),
                    ty,
                    default,
                });
            }
        }
        Ok(Self {
            name: name.to_string(),
            description: description(&top)?,
            file: Some(file.to_string()),
            fields,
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

fn description(top: &ron::Struct<'_>) -> Result<String, ron::Error> {
    match top.get("description") {
        Some(node) => Ok(node.as_str()?.to_string()),
        None => Ok(String::new()),
    }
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
}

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
    /// The prefab this entity starts as.
    pub prefab: Option<String>,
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
            prefab: None,
            components: Vec::new(),
            behaviours: Vec::new(),
            children: Vec::new(),
        };
        if let Some(prefab) = fields.get("prefab") {
            out.prefab = Some(prefab.as_str()?.to_string());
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
            for child in children.as_list()? {
                let fields =
                    child.as_struct(&["prefab", "components", "behaviours", "children"])?;
                out.children
                    .push(Self::from_ron(child, &fields, components)?);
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

/// What the engine learned from loading one behaviour script.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BehaviourDef {
    pub name: String,
    pub file: String,
    /// The components its handlers receive, in declared order.
    pub components: Vec<String>,
    /// The events it handles.
    pub events: BTreeSet<String>,
}

/// Everything a loaded game declares, plus what the engine declares.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Definitions {
    pub settings: Settings,
    pub components: BTreeMap<String, RecordDef>,
    pub events: BTreeMap<String, RecordDef>,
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
        );
        defs.components.insert(transform.name.clone(), transform);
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
        ] {
            defs.events.insert(event.name.clone(), event);
        }
        defs
    }

    /// Whether any loaded behaviour handles `event`.
    pub(crate) fn handled(&self, event: &str) -> bool {
        self.behaviours
            .values()
            .any(|behaviour| behaviour.events.contains(event))
    }
}

/// Prefab references that cannot be followed: a name with no file, or a
/// cycle. Each is (file, line, message).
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
            }
        });
    }
    problems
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
