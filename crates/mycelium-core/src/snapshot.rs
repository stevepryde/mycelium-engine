//! Snapshot and restore: the whole world as JSON, at a step boundary.
//!
//! A snapshot holds everything that persists from one step to the next and
//! nothing else: the entities with their components, hierarchy, behaviours
//! and the prefab each was built from, the scene, the tick, the random
//! stream's position, exported variables, players with their input actions and events
//! waiting to be delivered.
//! Definitions and scripts are not in it. They come from content, so a
//! snapshot is restored into a world that has the same content loaded.
//!
//! Values are written by field name and read back against the loaded
//! declarations, which is also how a snapshot that no longer fits them is
//! found out.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::builtins::motion::Contact2d;
use crate::defs::{ACTION_PRESSED, ACTION_RELEASED, RecordDef, Role};
use crate::step::{Queued, Target};
use crate::value::{EntityId, PlayerId, Value};
use crate::world::{Action, Entity, Origin, OriginStep, Player, State, World};

/// The snapshot format this build writes and reads. Format 1 held one set
/// of input actions, for a world without players.
const FORMAT: u32 = 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    format: u32,
    tick: u64,
    /// The random stream's position.
    rng: u64,
    /// The id the next entity will take.
    next_id: u64,
    root: EntityId,
    scene: Option<EntityId>,
    scene_name: Option<String>,
    /// A scene change a script asked for, applied when the next step starts.
    pending_scene: Option<String>,
    /// The players, in ascending order.
    players: Vec<SavedPlayer>,
    /// The events waiting to be delivered, first in first.
    queue: Vec<SavedEvent>,
    entities: Vec<SavedEntity>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    exports: BTreeMap<String, BTreeMap<String, Json>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    contacts: BTreeMap<EntityId, Vec<Contact2d>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPlayer {
    id: PlayerId,
    /// The input actions that have been set for the player, by name.
    actions: BTreeMap<String, Action>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedEvent {
    name: String,
    /// The entity it is addressed to; `null` for a broadcast.
    target: Option<EntityId>,
    payload: Map<String, Json>,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedEntity {
    id: EntityId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    visible: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    persistent: bool,
    parent: Option<EntityId>,
    children: Vec<EntityId>,
    prefab: Option<String>,
    /// Its place in the build of the prefab it came from, which a reload
    /// uses to bring it to an edit of that prefab.
    origin: Option<Origin>,
    behaviours: Vec<String>,
    /// Component name to field name to value.
    components: BTreeMap<String, Map<String, Json>>,
    /// Removed since the last step, and deleted when the next one ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    removing: bool,
}

impl World {
    /// The whole world as JSON. Take it between steps: with
    /// [`World::restore`] it gives back a world that steps exactly as this
    /// one will.
    pub fn snapshot(&self) -> String {
        let state = &self.state;
        let entities = state
            .entities
            .iter()
            .map(|(id, entity)| SavedEntity {
                id: *id,
                name: entity.name.clone(),
                visible: entity.visible,
                enabled: entity.enabled,
                persistent: entity.persistent,
                parent: entity.parent,
                children: entity.children.clone(),
                prefab: entity.prefab.clone(),
                origin: entity.origin.clone(),
                behaviours: entity.behaviours.clone(),
                components: entity
                    .components
                    .iter()
                    .filter_map(|(name, values)| {
                        let def = self.defs.components.get(name)?;
                        Some((name.clone(), record_to_json(def, values)))
                    })
                    .collect(),
                removing: entity.removing,
            })
            .collect();
        let queue = state
            .queue
            .iter()
            .filter_map(|queued| {
                let def = self.defs.events.get(&queued.name)?;
                Some(SavedEvent {
                    name: queued.name.clone(),
                    target: match queued.target {
                        Target::Entity(id) => Some(id),
                        Target::Broadcast => None,
                    },
                    payload: record_to_json(def, &queued.payload),
                })
            })
            .collect();
        let snapshot = Snapshot {
            format: FORMAT,
            exports: state
                .exports
                .iter()
                .map(|(behaviour, values)| {
                    (
                        behaviour.clone(),
                        values
                            .iter()
                            .map(|(key, value)| (key.clone(), serde_json::json!(value)))
                            .collect(),
                    )
                })
                .collect(),
            tick: state.tick,
            rng: state.rng,
            next_id: state.next_id,
            root: state.root,
            scene: state.scene,
            scene_name: state.scene_name.clone(),
            pending_scene: state.pending_scene.clone(),
            players: state
                .players
                .iter()
                .map(|(id, player)| SavedPlayer {
                    id: *id,
                    actions: player.actions.clone(),
                })
                .collect(),
            queue,
            entities,
            contacts: state.contacts.clone(),
        };
        serde_json::to_string(&snapshot).expect("a snapshot is plain data with string keys")
    }

    /// Replace the world's state with a snapshot's. Call it between steps,
    /// on a world that has the content loaded the snapshot was taken under.
    ///
    /// A snapshot that does not fit what is loaded is refused with the
    /// reason, and the world is left exactly as it was: a component, event,
    /// behaviour, input action or pending scene that is not declared, or a
    /// value that is missing, unknown or of the wrong type for its field.
    /// So is one whose entities do not hold together as a hierarchy.
    ///
    /// A client refuses every snapshot: its state is the server's. A world
    /// that replicates sends a full snapshot next, not a delta.
    ///
    /// On a server the players are its connections, which a snapshot can
    /// neither bring back nor send away. A snapshot taken with other
    /// players than are joined now is refused. One that is accepted leaves
    /// each player's input actions as they are now, and where the snapshot
    /// had an action held that is not, or the other way round, the world
    /// restored hears `action_released` or `action_pressed`.
    pub fn restore(&mut self, snapshot: &str) -> Result<(), String> {
        if self.role == Role::Client {
            return Err(
                "a client holds the server's state, and takes it only from the server".to_string(),
            );
        }
        let snapshot: Snapshot = serde_json::from_str(snapshot)
            .map_err(|error| format!("the snapshot cannot be read: {error}"))?;
        if snapshot.format != FORMAT {
            return Err(format!(
                "the snapshot is in format {}, and this engine reads format {FORMAT}",
                snapshot.format
            ));
        }
        let defs = &self.defs;

        let mut exports = BTreeMap::new();
        for (behaviour, values) in &snapshot.exports {
            let def = defs
                .behaviours
                .get(behaviour)
                .ok_or_else(|| format!("snapshot names unknown behaviour `{behaviour}`"))?;
            for name in values.keys() {
                if !def.exports.contains_key(name) {
                    return Err(format!("behaviour `{behaviour}` has no export `{name}`"));
                }
            }
        }
        for (behaviour, def) in &defs.behaviours {
            if def.exports.is_empty() {
                continue;
            }
            let mut values = BTreeMap::new();
            for (key, export) in &def.exports {
                let value = match snapshot
                    .exports
                    .get(behaviour)
                    .and_then(|vars| vars.get(key))
                {
                    Some(json) => export
                        .ty
                        .value_from_json(json)
                        .map_err(|err| format!("{behaviour}.{key}: {err}"))?,
                    None => export.default.clone(),
                };
                values.insert(key.clone(), value);
            }
            exports.insert(behaviour.clone(), values);
        }

        let mut entities = BTreeMap::new();
        for saved in snapshot.entities {
            let id = saved.id;
            if id.0 == 0 || id.0 >= snapshot.next_id {
                return Err(format!(
                    "entity {id}: its id is not below next_id, {}",
                    snapshot.next_id
                ));
            }
            for behaviour in &saved.behaviours {
                if !defs.behaviours.contains_key(behaviour) {
                    return Err(format!(
                        "entity {id}: behaviour `{behaviour}` is not loaded"
                    ));
                }
            }
            let mut components = BTreeMap::new();
            for (name, fields) in &saved.components {
                let def = defs
                    .components
                    .get(name)
                    .ok_or_else(|| format!("entity {id}: component `{name}` is not declared"))?;
                let values =
                    record_from_json(def, fields).map_err(|why| format!("entity {id}: {why}"))?;
                components.insert(name.clone(), values);
            }
            if let Some(ref origin) = saved.origin
                && origin
                    .path
                    .iter()
                    .any(|step| matches!(step, OriginStep::Key(key) if key.is_empty()))
            {
                return Err(format!("entity {id}: origin path contains an empty key"));
            }
            let entity = Entity {
                parent: saved.parent,
                children: saved.children,
                name: saved.name.filter(|name| !name.is_empty()),
                visible: saved.visible,
                enabled: saved.enabled,
                persistent: saved.persistent,
                prefab: saved.prefab,
                origin: saved.origin,
                behaviours: saved.behaviours,
                components,
                removing: saved.removing,
            };
            if entities.insert(id, entity).is_some() {
                return Err(format!("entity {id} is in the snapshot twice"));
            }
        }
        check_hierarchy(&entities, snapshot.root, snapshot.scene)?;

        let mut queue = VecDeque::new();
        for saved in snapshot.queue {
            let name = &saved.name;
            let def = defs
                .events
                .get(name)
                .ok_or_else(|| format!("queued event `{name}` is not declared"))?;
            let payload = record_from_json(def, &saved.payload)
                .map_err(|why| format!("queued event: {why}"))?;
            queue.push_back(Queued {
                name: saved.name,
                target: saved.target.map_or(Target::Broadcast, Target::Entity),
                payload,
                link: None,
            });
        }
        let mut players = BTreeMap::new();
        for saved in snapshot.players {
            let id = saved.id;
            if let Some(name) = saved
                .actions
                .keys()
                .find(|name| !defs.settings.actions.contains_key(*name))
            {
                return Err(format!("input action `{name}` is not declared in game.ron"));
            }
            let player = Player {
                actions: saved.actions,
            };
            if id.0 == 0 || players.insert(id, player).is_some() {
                return Err(format!(
                    "player {id} is in the snapshot twice, or is not numbered from 1"
                ));
            }
        }
        if let Some(prefab) = &snapshot.pending_scene
            && !defs.prefabs.contains_key(prefab)
        {
            return Err(format!(
                "the pending scene, `{prefab}`, is not a loaded prefab"
            ));
        }
        let server = self.role == Role::Server;
        if server && !players.keys().eq(self.state.players.keys()) {
            let named = |players: &BTreeMap<PlayerId, Player>| {
                let numbers: Vec<String> = players.keys().map(PlayerId::to_string).collect();
                match numbers.len() {
                    0 => "no player".to_string(),
                    1 => format!("player {}", numbers[0]),
                    _ => format!("players {}", numbers.join(", ")),
                }
            };
            return Err(format!(
                "the snapshot was taken with {} joined, and {} joined now: on a server the players are its connections, which a snapshot cannot change",
                named(&players),
                match self.state.players.len() {
                    0 | 1 => format!("{} is", named(&self.state.players)),
                    _ => format!("{} are", named(&self.state.players)),
                },
            ));
        }
        // What the clients hold now is what they hold: they send changes
        // only. Where that is not what the snapshot's world last heard, it
        // hears of it.
        let mut changed = Vec::new();
        if server {
            let joined = std::mem::take(&mut self.state.players);
            for (id, now) in &joined {
                let was = |action: &String| {
                    let saved = players.get(id).and_then(|saved| saved.actions.get(action));
                    saved.is_some_and(|saved| saved.held)
                };
                let actions: BTreeSet<&String> = now
                    .actions
                    .keys()
                    .chain(players[id].actions.keys())
                    .collect();
                for action in actions {
                    let held = now.actions.get(action).is_some_and(|now| now.held);
                    if held != was(action) {
                        changed.push((*id, action.clone(), held));
                    }
                }
            }
            players = joined;
        }

        let mut contacts = BTreeMap::new();
        for (id, mut list) in snapshot.contacts {
            if !entities.contains_key(&id) {
                return Err(format!("contacts: entity {id} is not in the snapshot"));
            }
            for contact in &list {
                if !entities.contains_key(&contact.other) {
                    return Err(format!(
                        "contacts for entity {id}: other entity {} is not in the snapshot",
                        contact.other
                    ));
                }
                if !contact.normal.0.is_finite() || !contact.normal.1.is_finite() {
                    return Err(format!("contacts for entity {id}: normal must be finite"));
                }
            }
            if !list.is_empty() {
                list.sort_by_key(|contact| contact.other);
                contacts.insert(id, list);
            }
        }

        // Everything fits. From here on nothing can fail.
        self.state = State {
            exports,
            entities,
            next_id: snapshot.next_id,
            root: snapshot.root,
            scene: snapshot.scene,
            scene_name: snapshot.scene_name,
            pending_scene: snapshot.pending_scene,
            tick: snapshot.tick,
            rng: snapshot.rng,
            queue,
            players,
            contacts,
        };
        self.chain.clear();
        self.delivered = 0;
        self.sound_cues.clear();
        self.invalidate_caches();
        for (player, action, held) in changed {
            let event = match held {
                true => ACTION_PRESSED,
                false => ACTION_RELEASED,
            };
            self.action_event(event, &action, player);
        }
        // No delta leads from what was sent to this: it would not say in
        // what order a parent lists its children.
        self.resync = true;
        Ok(())
    }
}

/// Check that the entities hold together: the root and the scene are there,
/// every parent and child named is there and the two agree, and following
/// parents from any entity ends.
fn check_hierarchy(
    entities: &BTreeMap<EntityId, Entity>,
    root: EntityId,
    scene: Option<EntityId>,
) -> Result<(), String> {
    match entities.get(&root) {
        None => return Err(format!("the root entity, {root}, is not in the snapshot")),
        Some(entity) if entity.parent.is_some() => {
            return Err(format!("the root entity, {root}, has a parent"));
        }
        Some(entity) if entity.removing => {
            return Err(format!("the root entity, {root}, is being removed"));
        }
        Some(_) => {}
    }
    if let Some(scene) = scene.filter(|scene| !entities.contains_key(scene)) {
        return Err(format!("the scene entity, {scene}, is not in the snapshot"));
    }
    for (id, entity) in entities {
        if let Some(parent) = entity.parent {
            let Some(above) = entities.get(&parent) else {
                return Err(format!(
                    "entity {id}: its parent, {parent}, is not in the snapshot"
                ));
            };
            // An entity being removed is no longer listed by its parent.
            if !entity.removing && !above.children.contains(id) {
                return Err(format!(
                    "entity {id}: its parent, {parent}, does not list it as a child"
                ));
            }
        }
        for child in &entity.children {
            match entities.get(child) {
                None => {
                    return Err(format!(
                        "entity {id}: its child, {child}, is not in the snapshot"
                    ));
                }
                Some(below) if below.parent != Some(*id) => {
                    return Err(format!(
                        "entity {id}: its child, {child}, does not have it as its parent"
                    ));
                }
                Some(_) => {}
            }
        }
    }
    // Every parent is there, so a walk up that does not end is a cycle.
    let mut ends = BTreeSet::new();
    for start in entities.keys() {
        let mut path = Vec::new();
        let mut next = Some(*start);
        while let Some(id) = next.filter(|id| !ends.contains(id)) {
            if path.len() == entities.len() {
                return Err(format!("the parents above entity {start} form a cycle"));
            }
            path.push(id);
            next = entities[&id].parent;
        }
        ends.extend(path);
    }
    Ok(())
}

/// A record's values by field name.
fn record_to_json(def: &RecordDef, values: &[Value]) -> Map<String, Json> {
    def.fields
        .iter()
        .zip(values)
        .map(|(field, value)| {
            let json = serde_json::to_value(value).unwrap_or(Json::Null);
            (field.name.clone(), json)
        })
        .collect()
}

/// Read a record written by field name: every declared field, and no other.
fn record_from_json(def: &RecordDef, fields: &Map<String, Json>) -> Result<Vec<Value>, String> {
    let name = &def.name;
    if let Some(unknown) = fields.keys().find(|field| def.field_index(field).is_none()) {
        return Err(format!(
            "`{name}` has no field `{unknown}`; its fields are: {}",
            def.field_names()
        ));
    }
    def.fields
        .iter()
        .map(|field| {
            let json = fields
                .get(&field.name)
                .ok_or_else(|| format!("`{name}` is missing its field `{}`", field.name))?;
            field
                .ty
                .value_from_json(json)
                .map_err(|why| format!("{name}.{}: {why}", field.name))
        })
        .collect()
}
