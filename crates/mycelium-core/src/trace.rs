//! The trace: a bounded record of the events a world delivered, the
//! handlers that ran for each and what those handlers changed and asked
//! for.
//!
//! It is off until the embedding app switches it on, so a shipped game
//! pays one branch per handler and nothing else. It is a record for tools,
//! not world state: nothing in the simulation reads it, and a snapshot
//! does not hold it.
//!
//! It is kept so that what happened stays findable in a game that runs
//! handlers every step. A `tick` handler that did nothing leaves no
//! record, and each event name has its own bound, so that an event
//! delivered every step cannot push out one delivered once a minute.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use crate::defs::{RecordDef, TICK};
use crate::diagnostics::Diagnostic;
use crate::step::{Queued, Target};
use crate::value::{EntityId, Value};
use crate::world::World;

/// How much the trace keeps of the events of one name: one record for each
/// delivered event and one for each handler that ran. Past this the oldest
/// events of that name are dropped, each with its handlers. The newest
/// event of a name is always kept whole.
pub const TRACE_CAPACITY: usize = 4096;

/// One delivered event.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceEvent {
    /// Its place in the trace: 1 for the first event delivered after
    /// tracing was switched on, counting up.
    pub id: u64,
    /// The step it was delivered in.
    pub tick: u64,
    pub event: String,
    /// The entity it was addressed to; `None` for a broadcast.
    pub target: Option<EntityId>,
    /// Field name to value.
    pub payload: BTreeMap<String, Value>,
    /// The handler that caused it; `None` for an event from the engine or
    /// the app.
    pub cause: Option<TraceCause>,
    /// The handlers that ran for it, in the order they ran.
    pub handlers: Vec<TraceHandler>,
}

/// What caused an event: a handler, while it handled an earlier event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceCause {
    /// The trace id of the event that was being handled.
    pub id: u64,
    /// The name of the event that was being handled.
    pub event: String,
    /// The entity whose handler it was.
    pub entity: EntityId,
    pub behaviour: String,
    /// The line of the behaviour's script that asked.
    pub line: u32,
}

/// One handler's run for one event.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceHandler {
    pub entity: EntityId,
    pub behaviour: String,
    /// The fields it changed: its own entity's, through the `me` it
    /// returned, and other entities', through `set`.
    pub changes: Vec<TraceChange>,
    /// The entities it asked for.
    pub spawned: Vec<TraceSpawn>,
    /// The entities it asked to be removed.
    pub removed: Vec<EntityId>,
    /// The events it sent.
    pub sent: Vec<TraceSend>,
    /// The scene it asked for with `load_scene`.
    pub scene: Option<String>,
    /// What went wrong: the handler's own failure, an answer that failed
    /// or an ask that was refused inside it, a request that could not be
    /// carried out, an event dropped at a loop bound. A handler that failed
    /// changed and requested nothing.
    pub failures: Vec<Diagnostic>,
}

/// One field a handler changed.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceChange {
    pub entity: EntityId,
    pub component: String,
    pub field: String,
    pub old: Value,
    pub new: Value,
}

/// One entity a handler asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TraceSpawn {
    pub id: EntityId,
    pub prefab: String,
    pub parent: EntityId,
}

/// One event a handler sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TraceSend {
    pub event: String,
    /// The entity it was addressed to; `None` for a broadcast.
    pub target: Option<EntityId>,
    pub payload: BTreeMap<String, Value>,
}

impl TraceHandler {
    /// Whether this run touched `entity`: ran on it, changed it, asked for
    /// it or for a child of it, asked for its removal or sent it an event.
    fn involves(&self, entity: EntityId) -> bool {
        self.entity == entity
            || self.changes.iter().any(|change| change.entity == entity)
            || self
                .spawned
                .iter()
                .any(|spawn| spawn.id == entity || spawn.parent == entity)
            || self.removed.contains(&entity)
            || self.sent.iter().any(|sent| sent.target == Some(entity))
    }

    /// Whether this run changed, asked for and failed nothing.
    fn idle(&self) -> bool {
        self.changes.is_empty()
            && self.spawned.is_empty()
            && self.removed.is_empty()
            && self.sent.is_empty()
            && self.scene.is_none()
            && self.failures.is_empty()
    }
}

/// The events kept of one name, oldest first.
#[derive(Default)]
struct Kept {
    events: VecDeque<TraceEvent>,
    /// Events and handler runs held.
    records: usize,
}

/// The record itself.
pub(crate) struct Trace {
    /// The delivered events that are kept, by event name.
    kept: BTreeMap<String, Kept>,
    /// The event being delivered.
    open: Option<TraceEvent>,
    next_id: u64,
    /// The open event's newest handler is still being carried out.
    handling: bool,
}

impl Trace {
    fn new() -> Self {
        Self {
            kept: BTreeMap::new(),
            open: None,
            next_id: 1,
            handling: false,
        }
    }

    /// Record an event that is about to be delivered. Returns its id. Its
    /// handlers are recorded until [`Self::end_event`].
    pub fn begin_event(
        &mut self,
        tick: u64,
        def: Option<&RecordDef>,
        event: &Queued,
        cause: Option<TraceCause>,
    ) -> u64 {
        self.end_event();
        let id = self.next_id;
        self.next_id += 1;
        self.open = Some(TraceEvent {
            id,
            tick,
            event: event.name.clone(),
            target: entity_of(event.target),
            payload: named(def, &event.payload),
            cause,
            handlers: Vec::new(),
        });
        id
    }

    /// The open event has been delivered: keep it, and drop the oldest
    /// events of its name while there are too many.
    ///
    /// `tick` reaches every handler of it every step, and most steps most
    /// of them do nothing. Those runs are not kept, nor is a `tick` in
    /// which no handler did anything: they would bury the runs that did.
    pub fn end_event(&mut self) {
        self.handling = false;
        let Some(mut event) = self.open.take() else {
            return;
        };
        if event.event == TICK {
            event.handlers.retain(|handler| !handler.idle());
            if event.handlers.is_empty() {
                return;
            }
        }
        let kept = self.kept.entry(event.event.clone()).or_default();
        kept.records += 1 + event.handlers.len();
        kept.events.push_back(event);
        while kept.records > TRACE_CAPACITY && kept.events.len() > 1 {
            if let Some(dropped) = kept.events.pop_front() {
                kept.records -= 1 + dropped.handlers.len();
            }
        }
    }

    /// Record a handler that has just run for the open event. What it
    /// changes and asks for is recorded until [`Self::end_handler`].
    pub fn begin_handler(&mut self, entity: EntityId, behaviour: &str) {
        let Some(event) = &mut self.open else {
            return;
        };
        event.handlers.push(TraceHandler {
            entity,
            behaviour: behaviour.to_string(),
            changes: Vec::new(),
            spawned: Vec::new(),
            removed: Vec::new(),
            sent: Vec::new(),
            scene: None,
            failures: Vec::new(),
        });
        self.handling = true;
    }

    pub fn end_handler(&mut self) {
        self.handling = false;
    }

    /// The handler being carried out.
    fn handler(&mut self) -> Option<&mut TraceHandler> {
        match self.handling {
            true => self.open.as_mut()?.handlers.last_mut(),
            false => None,
        }
    }

    pub fn changed(
        &mut self,
        entity: EntityId,
        component: &str,
        field: &str,
        old: &Value,
        new: &Value,
    ) {
        if old != new
            && let Some(handler) = self.handler()
        {
            handler.changes.push(TraceChange {
                entity,
                component: component.to_string(),
                field: field.to_string(),
                old: old.clone(),
                new: new.clone(),
            });
        }
    }

    pub fn spawned(&mut self, id: EntityId, prefab: &str, parent: EntityId) {
        if let Some(handler) = self.handler() {
            handler.spawned.push(TraceSpawn {
                id,
                prefab: prefab.to_string(),
                parent,
            });
        }
    }

    pub fn removed(&mut self, id: EntityId) {
        if let Some(handler) = self.handler() {
            handler.removed.push(id);
        }
    }

    pub fn sent(
        &mut self,
        def: Option<&RecordDef>,
        event: &str,
        target: Target,
        payload: &[Value],
    ) {
        if let Some(handler) = self.handler() {
            handler.sent.push(TraceSend {
                event: event.to_string(),
                target: entity_of(target),
                payload: named(def, payload),
            });
        }
    }

    pub fn scene(&mut self, prefab: &str) {
        if let Some(handler) = self.handler() {
            handler.scene = Some(prefab.to_string());
        }
    }

    pub fn failed(&mut self, failure: &Diagnostic) {
        if let Some(handler) = self.handler() {
            handler.failures.push(failure.clone());
        }
    }
}

fn entity_of(target: Target) -> Option<EntityId> {
    match target {
        Target::Entity(id) => Some(id),
        Target::Broadcast => None,
    }
}

/// A record's values by field name.
fn named(def: Option<&RecordDef>, values: &[Value]) -> BTreeMap<String, Value> {
    def.into_iter()
        .flat_map(|def| &def.fields)
        .zip(values)
        .map(|(field, value)| (field.name.clone(), value.clone()))
        .collect()
}

impl World {
    /// Switch the trace on or off. It is off in a new world. Switching it
    /// off discards what it held.
    pub fn set_tracing(&mut self, on: bool) {
        match on {
            true if self.trace.is_none() => self.trace = Some(Trace::new()),
            true => {}
            false => self.trace = None,
        }
    }

    /// Whether the trace is on.
    pub fn tracing(&self) -> bool {
        self.trace.is_some()
    }

    /// The recent events, oldest first, each with the handlers that ran for
    /// it. Empty while tracing is off. A `tick` handler that changed, asked
    /// for and failed nothing is not among them, nor is a `tick` none of
    /// whose handlers did anything.
    ///
    /// With `event`, only the events of that name. With `entity`, only the
    /// events addressed to that entity or with a handler run that touched
    /// it (ran on it, changed it, asked for it or for a child of it, asked
    /// for its removal or sent it an event), and of each such event only
    /// those handler runs.
    pub fn trace(&self, entity: Option<EntityId>, event: Option<&str>) -> Vec<TraceEvent> {
        let kept = self.trace.iter().flat_map(|trace| &trace.kept);
        let mut events: Vec<&TraceEvent> = kept
            .filter(|(name, _)| event.is_none_or(|event| *name == event))
            .flat_map(|(_, kept)| &kept.events)
            .collect();
        events.sort_by_key(|traced| traced.id);
        events
            .into_iter()
            .filter_map(|traced| {
                let Some(entity) = entity else {
                    return Some(traced.clone());
                };
                let handlers: Vec<TraceHandler> = traced
                    .handlers
                    .iter()
                    .filter(|handler| handler.involves(entity))
                    .cloned()
                    .collect();
                if handlers.is_empty() && traced.target != Some(entity) {
                    return None;
                }
                Some(TraceEvent {
                    id: traced.id,
                    tick: traced.tick,
                    event: traced.event.clone(),
                    target: traced.target,
                    payload: traced.payload.clone(),
                    cause: traced.cause.clone(),
                    handlers,
                })
            })
            .collect()
    }
}
