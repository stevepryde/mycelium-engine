//! Replication: an authoritative world's replicated state as bytes, and a
//! client world that holds a copy of it.
//!
//! What replicates is every entity's existence, parent and behaviours, the
//! values of the components declared `replicated`, the root, the scene and
//! the tick. The sending world keeps a copy of what it last sent. A
//! snapshot is that copy in full; a delta is what differs between it and
//! the world now, after which the copy is brought up to date. Every state
//! sent has a number, one more than the last, and a delta applies only to
//! the state before it.
//!
//! A snapshot carries its own layout: each replicated component's name
//! with its fields' names and types. A client lays that over the
//! definitions it has loaded, by name, and holds the snapshot only if every
//! component fits. A delta names the layout it was taken under and writes
//! components and fields by their place in it.
//!
//! Applying is all or nothing. Bytes are read in full and checked against
//! the world before anything changes, so whatever is refused leaves the
//! client as it was.

use std::collections::{BTreeMap, BTreeSet};

use crate::codec::{Reader, Writer};
use crate::defs::{Definitions, RecordDef, Role, SCENE_LOADED, SPAWNED};
use crate::diagnostics::DiagnosticKind;
use crate::step::Target;
use crate::value::{EntityId, FieldType, MAX_TYPE_DEPTH, Value};
use crate::world::{Entity, MAX_SOUND_CUES, SoundCue, State, World};

/// Why a client that has had no snapshot waits for one.
pub(crate) const NO_SNAPSHOT: &str = "no snapshot has arrived from the server yet";

/// The first byte of a snapshot and of a delta.
const SNAPSHOT: u8 = 1;
const DELTA: u8 = 2;

/// In a delta, what an entity's record holds.
const NEW: u8 = 1;
const PARENT: u8 = 2;
const BEHAVIOURS: u8 = 4;
const NAME: u8 = 8;
const FLAGS: u8 = 16;

/// Packed entity scene-graph flags (`visible`, `enabled`, `persistent`).
const FLAG_VISIBLE: u8 = 1;
const FLAG_ENABLED: u8 = 2;
const FLAG_PERSISTENT: u8 = 4;
const FLAG_ALL: u8 = FLAG_VISIBLE | FLAG_ENABLED | FLAG_PERSISTENT;

fn pack_flags(visible: bool, enabled: bool, persistent: bool) -> u8 {
    (u8::from(visible) * FLAG_VISIBLE)
        | (u8::from(enabled) * FLAG_ENABLED)
        | (u8::from(persistent) * FLAG_PERSISTENT)
}

fn unpack_flags(bits: u8) -> Result<(bool, bool, bool), String> {
    if bits & !FLAG_ALL != 0 {
        return Err(format!("{bits} is not a valid entity state flag mask"));
    }
    Ok((
        bits & FLAG_VISIBLE != 0,
        bits & FLAG_ENABLED != 0,
        bits & FLAG_PERSISTENT != 0,
    ))
}

fn encode_opt_str(name: &Option<String>, out: &mut Writer) {
    match name {
        Some(name) => {
            out.u8(1);
            out.str(name);
        }
        None => out.u8(0),
    }
}

fn decode_opt_str(reader: &mut Reader<'_>) -> Result<Option<String>, String> {
    match reader.bool()? {
        true => {
            let text = reader.str()?;
            if text.is_empty() {
                return Err("an entity name cannot be empty".to_string());
            }
            Ok(Some(text.to_string()))
        }
        false => Ok(None),
    }
}

/// What an authoritative world has for its clients after a step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// What changed since the last update, for every client that holds
    /// the state before it.
    Delta(Vec<u8>),
    /// The whole state, for every client: no delta leads to it from what
    /// the clients hold. This is the first update, the update after a
    /// reload changed the layout of replicated state, and the update after
    /// [`World::restore`].
    Snapshot(Vec<u8>),
}

/// The shape of replicated state: each replicated component, by name, with
/// its fields in declared order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Layout {
    components: Vec<(String, Vec<(String, FieldType)>)>,
}

/// The replicated state last sent.
pub(crate) struct Baseline {
    layout: Layout,
    id: [u8; 8],
    tick: u64,
    root: EntityId,
    scene: Option<EntityId>,
    scene_name: Option<String>,
    entities: BTreeMap<EntityId, Sent>,
}

/// One entity as it was last sent.
struct Sent {
    parent: Option<EntityId>,
    /// Kept for the order a snapshot lists entities in.
    children: Vec<EntityId>,
    name: Option<String>,
    visible: bool,
    enabled: bool,
    persistent: bool,
    behaviours: Vec<String>,
    /// Its replicated components.
    components: BTreeMap<String, Vec<Value>>,
}

/// What a client knows of the server state it holds.
pub(crate) struct Replica {
    /// The layout of the snapshot it was built from.
    layout: Layout,
    id: [u8; 8],
    /// For each component of the layout, where it goes here.
    places: Vec<Place>,
    /// The number of the state held.
    sequence: u64,
}

/// One component of a server's layout, laid over the definition loaded
/// here.
struct Place {
    name: String,
    /// For each field as the server orders them, its index here.
    fields: Vec<usize>,
}

/// Server state read from bytes and not yet applied.
struct Change {
    /// A snapshot: the entities listed are all there are, in the order
    /// their parents list them, each with all it has.
    whole: bool,
    sequence: u64,
    tick: u64,
    root: EntityId,
    scene: Option<EntityId>,
    scene_name: Option<String>,
    removed: Vec<EntityId>,
    entities: Vec<Incoming>,
    /// One-shot sound cues queued during the replicated step.
    sound_cues: Vec<SoundCue>,
}

/// One entity of a [`Change`]: all of it, or what changed.
struct Incoming {
    id: EntityId,
    new: bool,
    parent: Option<Option<EntityId>>,
    behaviours: Option<Vec<String>>,
    name: Option<Option<String>>,
    flags: Option<(bool, bool, bool)>,
    /// Components it no longer has, by their place in the layout.
    dropped: Vec<usize>,
    /// Component values, by place in the layout: each field given, as its
    /// index here and its value.
    components: Vec<(usize, Vec<(usize, Value)>)>,
}

impl Layout {
    fn of(defs: &Definitions) -> Self {
        let components = replicated_defs(defs)
            .map(|def| {
                let fields = def.fields.iter();
                let fields = fields.map(|field| (field.name.clone(), field.ty.clone()));
                (def.name.clone(), fields.collect())
            })
            .collect();
        Self { components }
    }

    /// Whether this is still the layout `defs` gives.
    fn is_of(&self, defs: &Definitions) -> bool {
        let mut declared = replicated_defs(defs);
        let same = self.components.iter().all(|(name, fields)| {
            declared.next().is_some_and(|def| {
                def.name == *name
                    && def.fields.len() == fields.len()
                    && def
                        .fields
                        .iter()
                        .zip(fields)
                        .all(|(field, (name, ty))| field.name == *name && field.ty == *ty)
            })
        });
        same && declared.next().is_none()
    }

    fn index(&self, component: &str) -> Option<usize> {
        self.components
            .binary_search_by(|(name, _)| name.as_str().cmp(component))
            .ok()
    }

    fn encode(&self, out: &mut Writer) {
        out.varint(self.components.len() as u64);
        for (name, fields) in &self.components {
            out.str(name);
            out.varint(fields.len() as u64);
            for (name, ty) in fields {
                out.str(name);
                encode_type(ty, out);
            }
        }
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, String> {
        let mut components: Vec<(String, Vec<(String, FieldType)>)> = Vec::new();
        for _ in 0..reader.count()? {
            let name = reader.str()?.to_string();
            if components.last().is_some_and(|(last, _)| *last >= name) {
                return Err("the layout does not list its components in order".to_string());
            }
            let mut fields: Vec<(String, FieldType)> = Vec::new();
            let mut named = BTreeSet::new();
            for _ in 0..reader.count()? {
                let field = reader.str()?;
                if !named.insert(field) {
                    return Err(format!(
                        "the layout gives `{name}` its field `{field}` twice"
                    ));
                }
                fields.push((field.to_string(), decode_type(reader, 0)?));
            }
            components.push((name, fields));
        }
        Ok(Self { components })
    }

    /// A name for this layout that a delta can carry.
    fn id(&self) -> [u8; 8] {
        let mut bytes = Writer::default();
        self.encode(&mut bytes);
        let hash = blake3::hash(&bytes.0);
        hash.as_bytes()[..8].try_into().expect("eight bytes")
    }

    /// Lay this layout over the definitions loaded here, or say why a
    /// component does not fit.
    fn fit(&self, defs: &Definitions) -> Result<Vec<Place>, String> {
        let mut places = Vec::new();
        for (name, fields) in &self.components {
            let Some(def) = defs.components.get(name) else {
                return Err(format!(
                    "the server replicates component `{name}`, which is not declared here"
                ));
            };
            if !def.replicated {
                return Err(format!(
                    "the server replicates component `{name}`, which is not replicated here"
                ));
            }
            let place = |(field, ty): &(String, FieldType)| {
                let index = def.field_index(field)?;
                (def.fields[index].ty == *ty).then_some(index)
            };
            let places_of: Option<Vec<usize>> = fields.iter().map(place).collect();
            match places_of {
                Some(indices) if indices.len() == def.fields.len() => places.push(Place {
                    name: name.clone(),
                    fields: indices,
                }),
                _ => {
                    let here = def.fields.iter().map(|field| (&field.name, &field.ty));
                    return Err(format!(
                        "component `{name}` has other fields on the server: {} there, {} here",
                        shape(fields.iter().map(|(name, ty)| (name, ty))),
                        shape(here),
                    ));
                }
            }
        }
        Ok(places)
    }
}

/// A component's fields as a declaration writes them.
fn shape<'a>(fields: impl Iterator<Item = (&'a String, &'a FieldType)>) -> String {
    let fields: Vec<String> = fields.map(|(name, ty)| format!("{name}: {ty}")).collect();
    format!("({})", fields.join(", "))
}

/// The replicated component definitions, in name order.
fn replicated_defs(defs: &Definitions) -> impl Iterator<Item = &RecordDef> {
    defs.components.values().filter(|def| def.replicated)
}

/// An entity's replicated components.
fn replicated<'a>(
    defs: &'a Definitions,
    entity: &'a Entity,
) -> impl Iterator<Item = (&'a String, &'a Vec<Value>)> {
    let is = |name: &String| defs.components.get(name).is_some_and(|def| def.replicated);
    entity.components.iter().filter(move |(name, _)| is(name))
}

/// Whether two values are the same to the bit. `==` would call 0.0 and
/// -0.0 the same, and a client must hold exactly what the server does.
fn same_value(a: &Value, b: &Value) -> bool {
    let same = |a: &f64, b: &f64| a.to_bits() == b.to_bits();
    match (a, b) {
        (Value::Float(a), Value::Float(b)) => same(a, b),
        (Value::Vec2(ax, ay), Value::Vec2(bx, by)) => same(ax, bx) && same(ay, by),
        (Value::Vec3(ax, ay, az), Value::Vec3(bx, by, bz)) => {
            same(ax, bx) && same(ay, by) && same(az, bz)
        }
        (Value::List(a), Value::List(b)) => same_values(a, b),
        (a, b) => a == b,
    }
}

fn same_values(a: &[Value], b: &[Value]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_value(a, b))
}

fn encode_type(ty: &FieldType, out: &mut Writer) {
    match ty {
        FieldType::Bool => out.u8(0),
        FieldType::Int => out.u8(1),
        FieldType::Float => out.u8(2),
        FieldType::Str => out.u8(3),
        FieldType::Vec2 => out.u8(4),
        FieldType::Vec3 => out.u8(7),
        FieldType::Entity => out.u8(5),
        FieldType::List(item) => {
            out.u8(6);
            encode_type(item, out);
        }
    }
}

fn decode_type(reader: &mut Reader<'_>, depth: u32) -> Result<FieldType, String> {
    Ok(match reader.u8()? {
        0 => FieldType::Bool,
        1 => FieldType::Int,
        2 => FieldType::Float,
        3 => FieldType::Str,
        4 => FieldType::Vec2,
        5 => FieldType::Entity,
        6 if depth < MAX_TYPE_DEPTH => FieldType::List(Box::new(decode_type(reader, depth + 1)?)),
        6 => return Err("a type in the layout nests lists too deep".to_string()),
        7 => FieldType::Vec3,
        other => return Err(format!("{other} is not a field type")),
    })
}

fn encode_id(id: Option<EntityId>, out: &mut Writer) {
    out.varint(id.map_or(0, |id| id.0));
}

fn encode_value(value: &Value, out: &mut Writer) {
    match value {
        Value::Bool(value) => out.u8(u8::from(*value)),
        Value::Int(value) => out.int(*value),
        Value::Float(value) => out.f64(*value),
        Value::Str(value) => out.str(value),
        Value::Vec2(x, y) => {
            out.f64(*x);
            out.f64(*y);
        }
        Value::Vec3(x, y, z) => {
            out.f64(*x);
            out.f64(*y);
            out.f64(*z);
        }
        Value::Entity(id) => encode_id(*id, out),
        Value::List(items) => {
            out.varint(items.len() as u64);
            for item in items {
                encode_value(item, out);
            }
        }
    }
}

/// Read a value of type `ty`, which is no deeper than a layout allows.
fn decode_value(reader: &mut Reader<'_>, ty: &FieldType) -> Result<Value, String> {
    let value = match ty {
        FieldType::Bool => Value::Bool(reader.bool()?),
        FieldType::Int => Value::Int(reader.int()?),
        FieldType::Float => Value::Float(reader.f64()?),
        FieldType::Str => Value::Str(reader.str()?.to_string()),
        FieldType::Vec2 => Value::Vec2(reader.f64()?, reader.f64()?),
        FieldType::Vec3 => Value::Vec3(reader.f64()?, reader.f64()?, reader.f64()?),
        FieldType::Entity => Value::Entity(decode_id(reader)?),
        FieldType::List(item) => {
            let mut items = Vec::new();
            for _ in 0..reader.count()? {
                items.push(decode_value(reader, item)?);
            }
            return Ok(Value::List(items));
        }
    };
    // Whatever sent this, a value that is not finite does not get in.
    ty.check(value)
}

fn decode_id(reader: &mut Reader<'_>) -> Result<Option<EntityId>, String> {
    Ok(Some(reader.varint()?).filter(|id| *id > 0).map(EntityId))
}

fn decode_entity(reader: &mut Reader<'_>) -> Result<EntityId, String> {
    decode_id(reader)?.ok_or_else(|| "an entity has no id".to_string())
}

fn decode_behaviours(reader: &mut Reader<'_>) -> Result<Vec<String>, String> {
    let mut behaviours = Vec::new();
    let mut named = BTreeSet::new();
    for _ in 0..reader.count()? {
        let behaviour = reader.str()?;
        // Each would run its handlers once more.
        if !named.insert(behaviour) {
            return Err(format!("an entity has behaviour `{behaviour}` twice"));
        }
        behaviours.push(behaviour.to_string());
    }
    Ok(behaviours)
}

fn encode_behaviours(behaviours: &[String], out: &mut Writer) {
    out.varint(behaviours.len() as u64);
    for behaviour in behaviours {
        out.str(behaviour);
    }
}

fn encode_sound_cues(cues: &[SoundCue], out: &mut Writer) {
    let valid: Vec<&SoundCue> = cues
        .iter()
        .filter(|cue| {
            cue.volume.is_finite()
                && cue.volume >= 0.0
                && cue
                    .position
                    .is_none_or(|(x, y, z)| x.is_finite() && y.is_finite() && z.is_finite())
        })
        .take(MAX_SOUND_CUES)
        .collect();
    out.varint(valid.len() as u64);
    for cue in valid {
        out.str(&cue.clip);
        out.f64(cue.volume);
        match cue
            .position
            .filter(|_| cue.range.is_finite() && cue.range > 0.0)
        {
            Some((x, y, z)) => {
                out.u8(1);
                out.f64(x);
                out.f64(y);
                out.f64(z);
                out.f64(cue.range);
            }
            None => out.u8(0),
        }
    }
}

fn decode_sound_cues(reader: &mut Reader<'_>) -> Result<Vec<SoundCue>, String> {
    let count = reader.count()?;
    if count > MAX_SOUND_CUES {
        return Err(format!(
            "the update carries {count} sound cues, more than the limit of {MAX_SOUND_CUES}"
        ));
    }
    let mut cues = Vec::with_capacity(count);
    for _ in 0..count {
        let clip = reader.str()?.to_string();
        let volume = reader.f64()?;
        if !volume.is_finite() || volume < 0.0 {
            return Err("a sound cue volume must be a finite number >= 0".to_string());
        }
        let (position, range) = match reader.bool()? {
            true => {
                let x = reader.f64()?;
                let y = reader.f64()?;
                let z = reader.f64()?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err("a sound cue position must be finite".to_string());
                }
                let range = reader.f64()?;
                if !range.is_finite() || range <= 0.0 {
                    return Err(
                        "a positional sound cue range must be a finite number > 0".to_string()
                    );
                }
                (Some((x, y, z)), range)
            }
            false => (None, 0.0),
        };
        cues.push(SoundCue {
            clip,
            position,
            range,
            volume,
        });
    }
    Ok(cues)
}

/// The tick, root and scene, which every snapshot and delta carries.
fn encode_frame(
    out: &mut Writer,
    tick: u64,
    root: EntityId,
    scene: Option<EntityId>,
    name: &Option<String>,
) {
    out.varint(tick);
    out.varint(root.0);
    encode_id(scene, out);
    match name {
        Some(name) => {
            out.u8(1);
            out.str(name);
        }
        None => out.u8(0),
    }
}

impl Baseline {
    /// Copy the replicated state of `state`.
    fn capture(defs: &Definitions, state: &State) -> Self {
        let layout = Layout::of(defs);
        let entities = state
            .entities
            .iter()
            .filter(|(_, entity)| !entity.removing)
            .map(|(id, entity)| (*id, Sent::of(defs, entity)))
            .collect();
        let scene = state.scene.filter(|scene| state.alive(*scene).is_some());
        Self {
            id: layout.id(),
            layout,
            tick: state.tick,
            root: state.root,
            scene,
            scene_name: state.scene_name.clone().filter(|_| scene.is_some()),
            entities,
        }
    }

    /// This state in full, as state number `sequence`, with `sound_cues`
    /// queued during the replicated step (empty for late-join snapshots).
    fn snapshot(&self, sequence: u64, sound_cues: &[SoundCue]) -> Vec<u8> {
        let mut out = Writer::default();
        out.u8(SNAPSHOT);
        self.layout.encode(&mut out);
        out.varint(sequence);
        encode_frame(&mut out, self.tick, self.root, self.scene, &self.scene_name);
        // Parent before child, and children in the order their parent
        // lists them, so the reader can list them in the same order.
        let tops = self
            .entities
            .iter()
            .filter(|(_, sent)| sent.parent.is_none());
        let mut pending: Vec<EntityId> = tops.map(|(id, _)| *id).rev().collect();
        let mut records = Writer::default();
        let mut listed = 0u64;
        while let Some(id) = pending.pop() {
            let Some(sent) = self.entities.get(&id) else {
                continue;
            };
            listed += 1;
            records.varint(id.0);
            encode_id(sent.parent, &mut records);
            encode_behaviours(&sent.behaviours, &mut records);
            encode_opt_str(&sent.name, &mut records);
            records.u8(pack_flags(sent.visible, sent.enabled, sent.persistent));
            records.varint(sent.components.len() as u64);
            for (name, values) in &sent.components {
                records.varint(self.layout.index(name).unwrap_or(usize::MAX) as u64);
                for value in values {
                    encode_value(value, &mut records);
                }
            }
            pending.extend(sent.children.iter().rev());
        }
        out.varint(listed);
        out.raw(&records.0);
        encode_sound_cues(sound_cues, &mut out);
        out.0
    }

    /// Bring this copy to `state`, and return what changed as state number
    /// `sequence`. The layout must still be that of `defs`.
    fn advance(
        &mut self,
        defs: &Definitions,
        state: &State,
        sequence: u64,
        sound_cues: &[SoundCue],
    ) -> Vec<u8> {
        let mut records = Writer::default();
        let mut changed = 0u64;
        for (id, entity) in state.entities.iter().filter(|(_, e)| !e.removing) {
            let Some(sent) = self.entities.get_mut(id) else {
                let sent = Sent::of(defs, entity);
                records.varint(id.0);
                records.u8(NEW | PARENT | BEHAVIOURS | NAME | FLAGS);
                encode_id(sent.parent, &mut records);
                encode_behaviours(&sent.behaviours, &mut records);
                encode_opt_str(&sent.name, &mut records);
                records.u8(pack_flags(sent.visible, sent.enabled, sent.persistent));
                records.varint(0);
                records.varint(sent.components.len() as u64);
                for (name, values) in &sent.components {
                    records.varint(self.layout.index(name).unwrap_or(usize::MAX) as u64);
                    records.varint(values.len() as u64);
                    for (field, value) in values.iter().enumerate() {
                        records.varint(field as u64);
                        encode_value(value, &mut records);
                    }
                }
                self.entities.insert(*id, sent);
                changed += 1;
                continue;
            };
            if sent.children != entity.children {
                sent.children.clone_from(&entity.children);
            }
            let mut flags = 0;
            if sent.parent != entity.parent {
                flags |= PARENT;
            }
            if sent.behaviours != entity.behaviours {
                flags |= BEHAVIOURS;
            }
            if sent.name != entity.name {
                flags |= NAME;
            }
            if (sent.visible, sent.enabled, sent.persistent)
                != (entity.visible, entity.enabled, entity.persistent)
            {
                flags |= FLAGS;
            }
            // What was sent is replicated still: the layout has not changed.
            let dropped: Vec<String> = sent
                .components
                .keys()
                .filter(|name| !entity.components.contains_key(*name))
                .cloned()
                .collect();
            let differs = |(name, values): &(&String, &Vec<Value>)| {
                let sent = sent.components.get(*name);
                !sent.is_some_and(|sent| same_values(sent, values))
            };
            let fresh: Vec<(&String, &Vec<Value>)> =
                replicated(defs, entity).filter(differs).collect();
            if flags == 0 && dropped.is_empty() && fresh.is_empty() {
                continue;
            }
            changed += 1;
            records.varint(id.0);
            records.u8(flags);
            if flags & PARENT != 0 {
                encode_id(entity.parent, &mut records);
                sent.parent = entity.parent;
            }
            if flags & BEHAVIOURS != 0 {
                encode_behaviours(&entity.behaviours, &mut records);
                sent.behaviours.clone_from(&entity.behaviours);
            }
            if flags & NAME != 0 {
                encode_opt_str(&entity.name, &mut records);
                sent.name.clone_from(&entity.name);
            }
            if flags & FLAGS != 0 {
                records.u8(pack_flags(entity.visible, entity.enabled, entity.persistent));
                sent.visible = entity.visible;
                sent.enabled = entity.enabled;
                sent.persistent = entity.persistent;
            }
            records.varint(dropped.len() as u64);
            for name in &dropped {
                records.varint(self.layout.index(name).unwrap_or(usize::MAX) as u64);
                sent.components.remove(name);
            }
            records.varint(fresh.len() as u64);
            for (name, values) in fresh {
                records.varint(self.layout.index(name).unwrap_or(usize::MAX) as u64);
                // The fields that differ; all of them for a component the
                // entity did not have.
                let before = sent.components.get(name);
                let differ = |(field, value): &(usize, &Value)| {
                    let before = before.and_then(|before| before.get(*field));
                    !before.is_some_and(|before| same_value(before, value))
                };
                let fields: Vec<(usize, &Value)> =
                    values.iter().enumerate().filter(differ).collect();
                records.varint(fields.len() as u64);
                for (field, value) in fields {
                    records.varint(field as u64);
                    encode_value(value, &mut records);
                }
                sent.components.insert(name.clone(), values.clone());
            }
        }
        let gone: Vec<EntityId> = self
            .entities
            .keys()
            .filter(|id| state.alive(**id).is_none())
            .copied()
            .collect();
        for id in &gone {
            self.entities.remove(id);
        }
        self.tick = state.tick;
        self.root = state.root;
        self.scene = state.scene.filter(|scene| state.alive(*scene).is_some());
        self.scene_name = state.scene_name.clone().filter(|_| self.scene.is_some());

        let mut out = Writer::default();
        out.u8(DELTA);
        out.raw(&self.id);
        out.varint(sequence);
        encode_frame(&mut out, self.tick, self.root, self.scene, &self.scene_name);
        out.varint(gone.len() as u64);
        for id in gone {
            out.varint(id.0);
        }
        out.varint(changed);
        out.raw(&records.0);
        encode_sound_cues(sound_cues, &mut out);
        out.0
    }
}

impl Sent {
    fn of(defs: &Definitions, entity: &Entity) -> Self {
        Self {
            parent: entity.parent,
            children: entity.children.clone(),
            name: entity.name.clone(),
            visible: entity.visible,
            enabled: entity.enabled,
            persistent: entity.persistent,
            behaviours: entity.behaviours.clone(),
            components: replicated(defs, entity)
                .map(|(name, values)| (name.clone(), values.clone()))
                .collect(),
        }
    }
}

/// Read the tick, root and scene.
fn decode_frame(
    reader: &mut Reader<'_>,
) -> Result<(u64, EntityId, Option<EntityId>, Option<String>), String> {
    let tick = reader.varint()?;
    let root = decode_entity(reader)?;
    let scene = decode_id(reader)?;
    let name = match reader.bool()? {
        true => Some(reader.str()?.to_string()),
        false => None,
    };
    Ok((tick, root, scene, name))
}

/// Read a snapshot: its layout, where that goes in `defs`, and its state.
fn decode_snapshot(
    bytes: &[u8],
    defs: &Definitions,
) -> Result<(Layout, Vec<Place>, Change), String> {
    let mut reader = Reader::new(bytes);
    if reader.u8()? != SNAPSHOT {
        return Err("these bytes are not a snapshot".to_string());
    }
    let layout = Layout::decode(&mut reader)?;
    let places = layout.fit(defs)?;
    let sequence = reader.varint()?;
    let (tick, root, scene, scene_name) = decode_frame(&mut reader)?;
    let mut entities = Vec::new();
    for _ in 0..reader.count()? {
        let id = decode_entity(&mut reader)?;
        let parent = decode_id(&mut reader)?;
        let behaviours = decode_behaviours(&mut reader)?;
        let name = decode_opt_str(&mut reader)?;
        let flags = unpack_flags(reader.u8()?)?;
        let mut components: Vec<(usize, Vec<(usize, Value)>)> = Vec::new();
        for _ in 0..reader.count()? {
            let (index, place, fields) = decode_component(&mut reader, &layout, &places)?;
            if components.last().is_some_and(|(last, _)| *last >= index) {
                return Err(format!(
                    "entity {id} has `{}` twice or out of order",
                    place.name
                ));
            }
            let mut values = Vec::new();
            for ((field, ty), local) in fields.iter().zip(&place.fields) {
                let value = decode_value(&mut reader, ty)
                    .map_err(|why| format!("entity {id}: {}.{field}: {why}", place.name))?;
                values.push((*local, value));
            }
            components.push((index, values));
        }
        entities.push(Incoming {
            id,
            new: false,
            parent: Some(parent),
            behaviours: Some(behaviours),
            name: Some(name),
            flags: Some(flags),
            dropped: Vec::new(),
            components,
        });
    }
    let sound_cues = decode_sound_cues(&mut reader)?;
    reader.end()?;
    let change = Change {
        whole: true,
        sequence,
        tick,
        root,
        scene,
        scene_name,
        removed: Vec::new(),
        entities,
        sound_cues,
    };
    Ok((layout, places, change))
}

/// A component of a layout: its index, where it goes here and its fields.
type Placed<'a> = (usize, &'a Place, &'a [(String, FieldType)]);

/// Read which component of the layout comes next.
fn decode_component<'a>(
    reader: &mut Reader<'_>,
    layout: &'a Layout,
    places: &'a [Place],
) -> Result<Placed<'a>, String> {
    let index = usize::try_from(reader.varint()?).unwrap_or(usize::MAX);
    match (places.get(index), layout.components.get(index)) {
        (Some(place), Some((_, fields))) => Ok((index, place, fields)),
        _ => Err("a component is not in the layout".to_string()),
    }
}

impl Replica {
    /// Read a delta taken under this replica's layout.
    fn decode_delta(&self, bytes: &[u8]) -> Result<Change, String> {
        let mut reader = Reader::new(bytes);
        if reader.u8()? != DELTA {
            return Err("these bytes are not a delta".to_string());
        }
        if reader.take(8)? != self.id {
            return Err(
                "the delta was taken under another layout than the snapshot held".to_string(),
            );
        }
        let sequence = reader.varint()?;
        if Some(sequence) != self.sequence.checked_add(1) {
            return Err(format!(
                "the delta is out of sequence: it leads to state {sequence}, and state {} is held",
                self.sequence
            ));
        }
        let (tick, root, scene, scene_name) = decode_frame(&mut reader)?;
        let mut removed: Vec<EntityId> = Vec::new();
        for _ in 0..reader.count()? {
            let id = decode_entity(&mut reader)?;
            if removed.last().is_some_and(|last| *last >= id) {
                return Err("the delta does not list removed entities in order".to_string());
            }
            removed.push(id);
        }
        let mut entities: Vec<Incoming> = Vec::new();
        for _ in 0..reader.count()? {
            let id = decode_entity(&mut reader)?;
            if entities.last().is_some_and(|last| last.id >= id) {
                return Err("the delta does not list entities in order".to_string());
            }
            let flags = reader.u8()?;
            let new = flags & NEW != 0;
            let all_record_flags = NEW | PARENT | BEHAVIOURS | NAME | FLAGS;
            if flags & !all_record_flags != 0 || (new && flags != all_record_flags) {
                return Err(format!(
                    "entity {id}: {flags} does not say what its record holds"
                ));
            }
            let parent = match flags & PARENT != 0 {
                true => Some(decode_id(&mut reader)?),
                false => None,
            };
            let behaviours = match flags & BEHAVIOURS != 0 {
                true => Some(decode_behaviours(&mut reader)?),
                false => None,
            };
            let name = match flags & NAME != 0 {
                true => Some(decode_opt_str(&mut reader)?),
                false => None,
            };
            let state_flags = match flags & FLAGS != 0 {
                true => Some(unpack_flags(reader.u8()?)?),
                false => None,
            };
            // Components and fields come in the layout's order, so each
            // is known to come once without a search.
            let out_of_order = |what: &str| format!("entity {id} has {what} twice or out of order");
            let mut dropped: Vec<usize> = Vec::new();
            for _ in 0..reader.count()? {
                let (index, place, _) = decode_component(&mut reader, &self.layout, &self.places)?;
                if dropped.last().is_some_and(|last| *last >= index) {
                    return Err(out_of_order(&format!("`{}`", place.name)));
                }
                dropped.push(index);
            }
            let mut components: Vec<(usize, Vec<(usize, Value)>)> = Vec::new();
            for _ in 0..reader.count()? {
                let (index, place, fields) =
                    decode_component(&mut reader, &self.layout, &self.places)?;
                if components.last().is_some_and(|(last, _)| *last >= index)
                    || dropped.binary_search(&index).is_ok()
                {
                    return Err(out_of_order(&format!("`{}`", place.name)));
                }
                let mut values: Vec<(usize, Value)> = Vec::new();
                let mut last = None;
                for _ in 0..reader.count()? {
                    let field = usize::try_from(reader.varint()?).unwrap_or(usize::MAX);
                    let (Some((name, ty)), Some(local)) =
                        (fields.get(field), place.fields.get(field))
                    else {
                        return Err(format!("entity {id}: `{}` has no such field", place.name));
                    };
                    if last.replace(field).is_some_and(|last| last >= field) {
                        return Err(out_of_order(&format!("{}.{name}", place.name)));
                    }
                    let value = decode_value(&mut reader, ty)
                        .map_err(|why| format!("entity {id}: {}.{name}: {why}", place.name))?;
                    values.push((*local, value));
                }
                components.push((index, values));
            }
            entities.push(Incoming {
                id,
                new,
                parent,
                behaviours,
                name,
                flags: state_flags,
                dropped,
                components,
            });
        }
        let sound_cues = decode_sound_cues(&mut reader)?;
        reader.end()?;
        Ok(Change {
            whole: false,
            sequence,
            tick,
            root,
            scene,
            scene_name,
            removed,
            entities,
            sound_cues,
        })
    }
}

impl World {
    /// The update for this step: what changed in replicated state since
    /// the last call, or the whole of it. Call it once after each step, on
    /// a world that has authority.
    ///
    /// Drains any one-shot sound cues queued since the last call and encodes
    /// them into the emitted update so currently-joined clients hear them.
    ///
    /// Send [`Update::Delta`] to every client that has been sent a
    /// snapshot, and [`Update::Snapshot`] to every client.
    pub fn replicate(&mut self) -> Update {
        self.sequence += 1;
        let sound_cues = self.drain_sound_cues();
        match &mut self.baseline {
            Some(baseline) if !self.resync && baseline.layout.is_of(&self.defs) => Update::Delta(
                baseline.advance(&self.defs, &self.state, self.sequence, &sound_cues),
            ),
            _ => {
                self.resync = false;
                let baseline = Baseline::capture(&self.defs, &self.state);
                let bytes = baseline.snapshot(self.sequence, &sound_cues);
                self.baseline = Some(baseline);
                Update::Snapshot(bytes)
            }
        }
    }

    /// Replicated state in full, as of the last [`World::replicate`]: what
    /// a client that joins, or has fallen behind, needs before the updates
    /// that follow. Before the first `replicate`, the state as it is now.
    /// It is the state last sent even after [`World::restore`] or a reload
    /// has changed the world: the update that follows is then a snapshot.
    ///
    /// Never includes historical one-shot sound cues so late-joining clients
    /// only receive persistent `audio_source3d` state.
    pub fn replication_snapshot(&mut self) -> Vec<u8> {
        if self.baseline.is_none() {
            self.sequence += 1;
        }
        let (defs, state) = (&self.defs, &self.state);
        self.baseline
            .get_or_insert_with(|| Baseline::capture(defs, state))
            .snapshot(self.sequence, &[])
    }

    /// On a client: why it cannot apply a delta and waits for a snapshot.
    /// `None` while it holds server state that deltas apply to.
    pub fn awaiting_snapshot(&self) -> Option<&str> {
        self.awaiting.as_deref()
    }

    /// On a client: take a server's snapshot as the state of this world.
    /// Call it between steps.
    ///
    /// Entities the client did not hold appear, and their behaviours that
    /// run here hear `spawned` in the next step; entities the snapshot
    /// does not list are removed, and hear `removed`; a scene that is not
    /// the one held is announced with `scene_loaded`. Entities held
    /// already keep the components that are the client's own.
    ///
    /// A snapshot that does not fit is refused with the reason, and the
    /// world is left exactly as it was: bytes that are not a whole
    /// snapshot, a component in its layout that is not declared and
    /// replicated here with the same fields and types, a value that is not
    /// of its field's type, or entities that do not hold together.
    pub fn apply_snapshot(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.role != Role::Client {
            return Err("only a client takes its state from a server".to_string());
        }
        let applied = decode_snapshot(bytes, &self.defs).and_then(|(layout, places, change)| {
            self.check(&change, &places)?;
            let sequence = change.sequence;
            self.commit(change, &places);
            self.replica = Some(Replica {
                id: layout.id(),
                layout,
                places,
                sequence,
            });
            Ok(())
        });
        self.awaiting = applied.as_ref().err().cloned();
        applied
    }

    /// On a client: apply the changes of one server step to the state held.
    /// Call it between steps, with every delta in the order the server
    /// made them.
    ///
    /// A delta is refused, with the reason and the world exactly as it
    /// was, when it does not lead on from the state held: it is not the
    /// next in sequence, it was taken under another layout than the
    /// snapshot held, its bytes are not a whole delta, or what it changes
    /// is not there. No later delta applies either: the client waits for a
    /// snapshot ([`World::awaiting_snapshot`]).
    pub fn apply_delta(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.role != Role::Client {
            return Err("only a client takes its state from a server".to_string());
        }
        if let Some(why) = &self.awaiting {
            return Err(format!("waiting for a snapshot: {why}"));
        }
        let Some(replica) = self.replica.take() else {
            return Err("waiting for a snapshot".to_string());
        };
        let applied = replica.decode_delta(bytes).and_then(|change| {
            self.check(&change, &replica.places)?;
            let sequence = change.sequence;
            self.commit(change, &replica.places);
            Ok(sequence)
        });
        let sequence = applied.as_ref().copied().unwrap_or(replica.sequence);
        self.replica = Some(Replica {
            sequence,
            ..replica
        });
        self.awaiting = applied.as_ref().err().cloned();
        applied.map(drop)
    }

    /// On a client: let go of the server state held, removing its entities,
    /// and wait for a snapshot.
    pub(crate) fn forget_server(&mut self) {
        let tops: Vec<EntityId> = self
            .entities()
            .filter(|id| self.parent(*id).is_none())
            .collect();
        for id in tops {
            self.remove_tree(id, None);
        }
        self.state.scene = None;
        self.state.scene_name = None;
        self.replica = None;
        self.awaiting = Some(NO_SNAPSHOT.to_string());
        self.clear_sound_cues();
        self.invalidate_caches();
    }

    /// After a reload on a client: keep to what the definitions now say of
    /// the components that are the client's own, and find out whether the
    /// server state held still fits.
    pub(crate) fn adopt_replica(&mut self) {
        if self.role != Role::Client {
            return;
        }
        let ids: Vec<EntityId> = self.state.entities.keys().copied().collect();
        for id in ids {
            self.localise(id);
        }
        let Some(replica) = &mut self.replica else {
            return;
        };
        match replica.layout.fit(&self.defs) {
            Ok(places) => replica.places = places,
            Err(why) if self.awaiting.is_none() => {
                self.diagnostics.push(
                    DiagnosticKind::Content,
                    "",
                    None,
                    format!(
                        "the server's state no longer fits this content, and the client waits for a snapshot that does: {why}"
                    ),
                );
                self.awaiting = Some(why);
            }
            Err(_) => {}
        }
    }

    /// Give a client's entity, with default values, the components that
    /// are not replicated and that its behaviours running here declare,
    /// and take away any other component that is not replicated.
    fn localise(&mut self, id: EntityId) {
        let (defs, role) = (&self.defs, self.role);
        let Some(entity) = self.state.entities.get_mut(&id) else {
            return;
        };
        let own = |name: &&String| {
            defs.components
                .get(*name)
                .is_some_and(|def| !def.replicated)
        };
        let wanted: BTreeSet<&String> = entity
            .behaviours
            .iter()
            .filter_map(|behaviour| defs.behaviours.get(behaviour))
            .filter(|behaviour| role.runs(behaviour.side))
            .flat_map(|behaviour| &behaviour.components)
            .filter(own)
            .collect();
        entity.components.retain(|name, _| {
            let replicated = defs.components.get(name).is_some_and(|def| def.replicated);
            replicated || wanted.contains(name)
        });
        for name in wanted {
            if let Some(def) = defs.components.get(name) {
                entity
                    .components
                    .entry(name.clone())
                    .or_insert_with(|| def.defaults());
            }
        }
    }

    /// Check that `change` can be applied to the world as it is: that what
    /// it changes is there, what it adds is not, every component it adds
    /// is whole, and the entities still hold together afterwards.
    fn check(&self, change: &Change, places: &[Place]) -> Result<(), String> {
        let state = &self.state;
        let held = |id: EntityId| state.alive(id);
        let mut structural =
            change.whole || change.root != state.root || change.scene != state.scene;
        for id in &change.removed {
            if held(*id).is_none() {
                return Err(format!("it removes entity {id}, which is not held"));
            }
            structural = true;
        }
        let mut listed = BTreeSet::new();
        for incoming in &change.entities {
            let id = incoming.id;
            if !listed.insert(id) {
                return Err(format!("entity {id} is listed twice"));
            }
            let entity = held(id).filter(|_| change.removed.binary_search(&id).is_err());
            match (change.whole, incoming.new, entity) {
                (false, true, Some(_)) => {
                    return Err(format!("it adds entity {id}, which is held already"));
                }
                (false, false, None) => {
                    return Err(format!("it changes entity {id}, which is not held"));
                }
                _ => {}
            }
            structural |= incoming.new || incoming.parent.is_some();
            let has = |index: usize| {
                entity.is_some_and(|entity| entity.components.contains_key(&places[index].name))
            };
            if let Some(index) = incoming.dropped.iter().find(|index| !has(**index)) {
                return Err(format!(
                    "it takes `{}` from entity {id}, which has none",
                    places[*index].name
                ));
            }
            for (index, values) in &incoming.components {
                // A snapshot gives every field. A delta gives those that
                // changed, which is all of them for a component the entity
                // did not have.
                if !change.whole && !has(*index) && values.len() != places[*index].fields.len() {
                    return Err(format!(
                        "it gives entity {id} only part of `{}`, which it does not have",
                        places[*index].name
                    ));
                }
            }
        }
        if !structural {
            return Ok(());
        }

        // The parent of every entity as it would be afterwards.
        let mut parents: BTreeMap<EntityId, Option<EntityId>> = BTreeMap::new();
        if !change.whole {
            let kept = state.entities.iter().filter(|(id, entity)| {
                !entity.removing && change.removed.binary_search(id).is_err()
            });
            parents.extend(kept.map(|(id, entity)| (*id, entity.parent)));
        }
        for incoming in &change.entities {
            match incoming.parent {
                Some(parent) => drop(parents.insert(incoming.id, parent)),
                None => drop(parents.entry(incoming.id).or_insert(None)),
            }
        }
        if parents.get(&change.root) != Some(&None) {
            return Err(format!(
                "its root, entity {}, is not there or has a parent",
                change.root
            ));
        }
        if let Some(scene) = change.scene.filter(|scene| !parents.contains_key(scene)) {
            return Err(format!("its scene, entity {scene}, is not there"));
        }
        let mut ends = BTreeSet::new();
        for (start, parent) in &parents {
            if let Some(parent) = parent.filter(|parent| !parents.contains_key(parent)) {
                return Err(format!(
                    "entity {start}: its parent, {parent}, is not there"
                ));
            }
            let mut path = Vec::new();
            let mut next = Some(*start);
            while let Some(id) = next.filter(|id| !ends.contains(id)) {
                if path.len() == parents.len() {
                    return Err(format!("the parents above entity {start} form a cycle"));
                }
                path.push(id);
                next = parents.get(&id).copied().flatten();
            }
            ends.extend(path);
        }
        Ok(())
    }

    /// Apply a change that [`Self::check`] passed. Nothing here fails.
    fn commit(&mut self, change: Change, places: &[Place]) {
        let removed = match change.whole {
            true => {
                let listed: BTreeSet<EntityId> =
                    change.entities.iter().map(|incoming| incoming.id).collect();
                let held = self.entities().filter(|id| !listed.contains(id));
                held.collect()
            }
            false => change.removed,
        };
        for id in removed {
            if self.contains(id) {
                self.remove_tree(id, None);
            }
        }

        let mut created = Vec::new();
        // Entities whose place under a parent is new: (entity, parent).
        let mut placed = Vec::new();
        let mut touched = Vec::new();
        for incoming in change.entities {
            let id = incoming.id;
            if !self.contains(id) {
                // Whatever is left of a removed entity of this id goes.
                self.state.entities.insert(id, Entity::new(None));
                self.state.next_id = self.state.next_id.max(id.0.saturating_add(1));
                created.push(id);
                placed.push((id, incoming.parent.flatten()));
            } else if let Some(parent) = incoming.parent
                && self.parent(id) != parent
            {
                if let Some(old) = self
                    .parent(id)
                    .and_then(|old| self.state.entities.get_mut(&old))
                {
                    old.children.retain(|child| *child != id);
                }
                placed.push((id, parent));
            }
            let defs = &self.defs;
            let Some(entity) = self.state.entities.get_mut(&id) else {
                continue;
            };
            if let Some(parent) = incoming.parent {
                entity.parent = parent;
            }
            if let Some(name) = incoming.name {
                entity.name = name;
            }
            if let Some((visible, enabled, persistent)) = incoming.flags {
                entity.visible = visible;
                entity.enabled = enabled;
                entity.persistent = persistent;
            }
            if change.whole {
                // What the snapshot does not list of the server's, the
                // entity no longer has.
                let listed = |name: &String| {
                    incoming
                        .components
                        .iter()
                        .any(|(index, _)| places[*index].name == *name)
                };
                entity.components.retain(|name, _| {
                    listed(name) || defs.components.get(name).is_none_or(|def| !def.replicated)
                });
            }
            for index in incoming.dropped {
                entity.components.remove(&places[index].name);
            }
            for (index, values) in incoming.components {
                let name = &places[index].name;
                let Some(def) = defs.components.get(name) else {
                    continue;
                };
                let held = entity
                    .components
                    .entry(name.clone())
                    .or_insert_with(|| def.defaults());
                for (field, value) in values {
                    if let Some(slot) = held.get_mut(field) {
                        *slot = value;
                    }
                }
            }
            if let Some(behaviours) = incoming.behaviours {
                entity.behaviours = behaviours;
                touched.push(id);
            }
            if change.whole {
                entity.children.clear();
            }
        }
        // A snapshot lists every entity after its parent and in its
        // parent's order; a delta lists new entities in the order they
        // were made.
        if change.whole {
            placed.clear();
            let listed = touched.iter();
            placed.extend(listed.filter_map(|id| Some((*id, self.state.entities.get(id)?.parent))));
        }
        for (id, parent) in placed {
            if let Some(parent) = parent.and_then(|parent| self.state.entities.get_mut(&parent)) {
                parent.children.push(id);
            }
        }
        for id in touched {
            self.localise(id);
        }

        let scene_changed = change.scene.is_some() && change.scene != self.state.scene;
        self.state.tick = change.tick;
        self.state.root = change.root;
        self.state.scene = change.scene;
        self.state.scene_name = change.scene_name;
        self.invalidate_caches();
        for id in created {
            if self.handles(id, SPAWNED) {
                self.enqueue(SPAWNED, Target::Entity(id), Vec::new(), None);
            }
        }
        if scene_changed && self.defs.handled(SCENE_LOADED, self.role) {
            let name = self.state.scene_name.clone().unwrap_or_default();
            self.enqueue(
                SCENE_LOADED,
                Target::Broadcast,
                vec![Value::Str(name)],
                None,
            );
        }
        for cue in change.sound_cues {
            self.push_sound_cue(cue);
        }
    }
}
