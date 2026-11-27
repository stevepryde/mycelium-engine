//! The step: event delivery, handler effects and the loop bounds.
//!
//! One step, in order:
//!
//! 1. The tick counter advances. Engine time is `tick / tick_rate`.
//! 2. A scene change a script asked for during the previous step is applied.
//! 3. `tick` is queued, behind any event queued since the previous step.
//! 4. The queue is delivered until it is empty.
//! 5. Engine systems run, in the order they were added.
//! 6. The queue is delivered until it is empty again.
//! 7. Entities removed during the step are deleted.
//! 8. An input action released before the step saw it held is released.
//!
//! A client's step is 3, 4, 7 and 8: its tick, scene and entities are the
//! server's, and the systems are authority.
//!
//! Delivery takes events first in, first out. One event goes to its
//! recipients in ascending entity id, and on one entity to its behaviours
//! in attachment order. After each handler returns normally, the components
//! it returned are written and then its requests are applied, in the order
//! it made them, before the next handler runs. A handler never runs inside
//! another.

use serde::Serialize;

use crate::builtins::spatial3d::{COLLIDER3D, WALK_SURFACE};
use crate::defs::{REMOVED, Side, TICK, TRANSFORM, TRANSFORM3D};
use crate::diagnostics::{Diagnostic, DiagnosticKind};
use crate::script::{Effect, Failure, Requests};
use crate::trace::TraceCause;
use crate::value::{EntityId, Value};
use crate::world::{Cause, World};

/// Who an event is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Target {
    /// Every entity with a behaviour that handles the event.
    Broadcast,
    /// One entity. Its ancestors do not receive the event.
    Entity(EntityId),
}

/// An event waiting to be delivered.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Queued {
    pub name: String,
    pub target: Target,
    /// Field values in the event declaration's order.
    pub payload: Vec<Value>,
    /// This event's entry in the step's chain record, once it has one.
    #[serde(skip)]
    pub link: Option<usize>,
}

/// One event of the step in progress and the event that caused it.
pub(crate) struct Link {
    pub event: String,
    /// The behaviour whose handler caused it; `None` for an event from the
    /// engine or the app.
    pub sender: Option<String>,
    pub parent: Option<usize>,
    /// Its place in its chain: 1 for an event nothing in the step caused.
    pub depth: u32,
    /// The entity whose handler caused it, and the line that asked.
    pub by: Option<(EntityId, u32)>,
    /// Its id in the trace, once it has been delivered with tracing on.
    pub traced: Option<u64>,
}

impl World {
    /// Queue an event from outside the simulation: input, a system, a test.
    /// It is delivered in the next delivery of the step order. Fields left
    /// out of `payload` take their declared defaults.
    pub fn send(
        &mut self,
        event: &str,
        target: Target,
        payload: &[(&str, Value)],
    ) -> Result<(), String> {
        let def = self
            .defs
            .events
            .get(event)
            .ok_or_else(|| format!("unknown event `{event}`"))?;
        let mut values = def.defaults();
        for (field, value) in payload {
            let index = def
                .field_index(field)
                .ok_or_else(|| format!("`{event}` has no field `{field}`"))?;
            values[index] = def.fields[index]
                .ty
                .check(value.clone())
                .map_err(|problem| format!("{event}.{field}: {problem}"))?;
        }
        self.enqueue(event, target, values, None);
        Ok(())
    }

    /// Advance the simulation by one fixed step.
    ///
    /// On a client this delivers what is waiting to the behaviours that
    /// run there: the `spawned`, `removed` and `scene_loaded` of the server
    /// state applied since the last step, the local player's action events
    /// and `tick`. It advances nothing: the tick is the server's.
    pub fn step(&mut self) {
        let stale = self.sound_cues_stale.min(self.sound_cues.len());
        self.sound_cues.drain(..stale);
        self.sound_cues_stale = 0;
        let authority = self.role.is_authority();
        if authority {
            self.state.tick += 1;
            if let Some(scene) = self.state.pending_scene.take()
                && let Err(problem) = self.load_scene(&scene)
            {
                self.diagnostics
                    .push(DiagnosticKind::Script, "", None, problem);
            }
        }
        if self.defs.handled(TICK, self.role) {
            let dt = Value::Float(self.dt());
            self.enqueue(TICK, Target::Broadcast, vec![dt], None);
        }
        self.deliver_queue();

        if authority {
            // The systems are taken out so each can be handed the world.
            let mut systems = std::mem::take(&mut self.systems);
            for system in &mut systems {
                system.run(self);
            }
            systems.append(&mut self.systems);
            self.systems = systems;
            self.deliver_queue();
        }

        self.finish_removals();
        self.chain.clear();
        self.delivered = 0;
        self.finish_taps();
        self.sound_cues_stale = self.sound_cues.len();
    }

    /// Queue an event. With a `cause` it joins that event's chain, and is
    /// dropped and reported if the chain is already at its bound.
    pub(crate) fn enqueue(
        &mut self,
        event: &str,
        target: Target,
        payload: Vec<Value>,
        cause: Option<Cause<'_>>,
    ) {
        let link = cause.map(|cause| {
            let depth = self.chain[cause.link].depth + 1;
            (cause, depth)
        });
        if let Some((cause, depth)) = link {
            let max = self.defs.settings.max_event_chain;
            if depth > max {
                let mut names = self.chain_names(cause.link);
                names.push(event);
                let cycle = names[..names.len() - 1]
                    .iter()
                    .rposition(|name| *name == event)
                    .map(|start| format!(" Cycle: {}.", names[start..].join(" -> ")))
                    .unwrap_or_default();
                let message = format!(
                    "event `{event}` dropped: it would be event {depth} in one chain, and max_event_chain is {max}.{cycle} Chain: {}",
                    summary(&names)
                );
                self.report(
                    cause.behaviour,
                    "#chain",
                    Some(cause.line),
                    DiagnosticKind::EventDropped,
                    message,
                );
                return;
            }
            self.chain.push(Link {
                event: event.to_string(),
                sender: Some(cause.behaviour.to_string()),
                parent: Some(cause.link),
                depth,
                by: Some((cause.entity, cause.line)),
                traced: None,
            });
        }
        self.state.queue.push_back(Queued {
            name: event.to_string(),
            target,
            payload,
            link: link.map(|_| self.chain.len() - 1),
        });
    }

    /// The events leading to `link`, first cause first.
    fn chain_names(&self, link: usize) -> Vec<&str> {
        let mut names = Vec::new();
        let mut next = Some(link);
        while let Some(link) = next.and_then(|index| self.chain.get(index)) {
            names.push(link.event.as_str());
            next = link.parent;
        }
        names.reverse();
        names
    }

    /// Deliver queued events, and the events they cause, until none are
    /// left or the step's bound is reached.
    fn deliver_queue(&mut self) {
        while let Some(event) = self.state.queue.pop_front() {
            let max = self.defs.settings.max_events_per_step;
            if self.delivered >= max {
                let dropped = self.state.queue.len() + 1;
                self.state.queue.clear();
                let chain = match event.link {
                    Some(link) => summary(&self.chain_names(link)),
                    None => event.name.clone(),
                };
                let message = format!(
                    "step {} delivered max_events_per_step ({max}) events; {dropped} more were dropped. The first dropped was `{}`, at the end of the chain: {chain}",
                    self.state.tick, event.name
                );
                let sender = event
                    .link
                    .and_then(|link| self.chain.get(link))
                    .and_then(|link| link.sender.clone());
                match sender {
                    Some(behaviour) => self.report(
                        &behaviour,
                        "#step",
                        None,
                        DiagnosticKind::EventDropped,
                        message,
                    ),
                    None => self
                        .diagnostics
                        .push(DiagnosticKind::EventDropped, "", None, message),
                }
                return;
            }
            self.delivered += 1;
            let link = event.link.unwrap_or_else(|| {
                self.chain.push(Link {
                    event: event.name.clone(),
                    sender: None,
                    parent: None,
                    depth: 1,
                    by: None,
                    traced: None,
                });
                self.chain.len() - 1
            });
            self.deliver(&event, link);
            if let Some(trace) = &mut self.trace {
                trace.end_event();
            }
        }
    }

    /// Run every handler one event reaches.
    fn deliver(&mut self, event: &Queued, link: usize) {
        if self.trace.is_some() {
            self.trace_event(event, link);
        }
        let role = self.role;
        if !self.defs.handled(&event.name, role) {
            return;
        }
        // An entity being removed hears `removed` and nothing else.
        // Disabled entities (or those under a disabled ancestor) are skipped
        // for every event except `removed`.
        let is_removed = event.name == REMOVED;
        let mut recipients = Vec::new();
        let mut collect = |id: EntityId| {
            let Some(entity) = self.state.entities.get(&id) else {
                return;
            };
            let hears = if is_removed {
                entity.removing
            } else {
                !entity.removing && self.effective_enabled(id)
            };
            if !hears {
                return;
            }
            for behaviour in &entity.behaviours {
                let handles = self
                    .defs
                    .behaviours
                    .get(behaviour)
                    .is_some_and(|def| role.runs(def.side) && def.events.contains(&event.name));
                if handles {
                    recipients.push((id, behaviour.clone()));
                }
            }
        };
        match event.target {
            Target::Entity(id) => collect(id),
            Target::Broadcast => {
                let ids: Vec<EntityId> = self.state.entities.keys().copied().collect();
                for id in ids {
                    collect(id);
                }
            }
        }
        for (id, behaviour) in recipients {
            // An earlier handler of this same event may have removed or disabled it.
            let still_hears = if is_removed {
                self.state
                    .entities
                    .get(&id)
                    .is_some_and(|entity| entity.removing)
            } else {
                self.effective_enabled(id)
            };
            if still_hears {
                self.run_handler(id, &behaviour, event, link);
            }
        }
    }

    fn run_handler(&mut self, id: EntityId, behaviour: &str, event: &Queued, link: usize) {
        let (Some(def), Some(script)) = (
            self.defs.behaviours.get(behaviour),
            self.scripts.get(behaviour),
        ) else {
            return;
        };
        let mut outcome = script.borrow_mut().call(
            &self.defs,
            &self.state,
            &self.caches,
            &self.scripts,
            self.role,
            def,
            id,
            event,
        );
        // Only a behaviour that needs authority changes replicated
        // components: any other runs on a client, where they are the
        // server's, and is refused the same in every role. The handler was
        // shown a component its entity lacks with its default values, so
        // that is what an unchanged one comes back as.
        if def.side != Side::Authority
            && let Ok(returned) = &mut outcome.result
        {
            let held = self
                .state
                .entities
                .get(&id)
                .map(|entity| &entity.components);
            let changed = returned.components.iter().find(|(name, values)| {
                self.defs.components.get(name).is_some_and(|def| {
                    def.replicated
                        && match held.and_then(|components| components.get(name)) {
                            Some(held) => held != values,
                            None => def.defaults() != *values,
                        }
                })
            });
            match changed {
                Some((name, _)) => {
                    outcome.result = Err(Failure {
                        module: String::new(),
                        line: script.borrow().handler_line(&event.name),
                        message: format!(
                            "`on_{}` changed `{name}`, which is replicated: only a behaviour that needs authority changes it, and `{behaviour}` states another side. Change a component that is not replicated",
                            event.name
                        ),
                    });
                }
                None => returned.components.retain(|(name, _)| {
                    self.defs
                        .components
                        .get(name)
                        .is_some_and(|def| !def.replicated)
                }),
            }
        }
        if let Some(trace) = &mut self.trace {
            trace.begin_handler(id, behaviour);
        }
        for message in outcome.prints {
            self.diagnostics
                .push(DiagnosticKind::Log, &def.file, None, message);
        }
        for report in outcome.reports {
            self.report(
                &report.behaviour,
                &report.module,
                report.line,
                DiagnosticKind::Script,
                report.message,
            );
        }
        match outcome.result {
            Ok(returned) => {
                if !returned.writes.is_empty() {
                    self.state
                        .exports
                        .get_mut(behaviour)
                        .unwrap()
                        .extend(returned.writes);
                }
                self.state.rng = returned.rng;
                self.state.next_id = returned.next_id;
                let mut dirty_2d = false;
                let mut dirty_3d = false;
                let mut dirty_spatial3d = false;
                let mut added_component = false;
                if let Some(entity) = self.state.entities.get_mut(&id) {
                    if let Some(trace) = &mut self.trace {
                        for (name, values) in &returned.components {
                            let Some(def) = self.defs.components.get(name) else {
                                continue;
                            };
                            // A component the entity lacked was shown to
                            // the handler with its default values.
                            let defaults;
                            let old = match entity.components.get(name) {
                                Some(old) => old,
                                None => {
                                    defaults = def.defaults();
                                    &defaults
                                }
                            };
                            for ((field, old), new) in def.fields.iter().zip(old).zip(values) {
                                trace.changed(id, name, &field.name, old, new);
                            }
                        }
                    }
                    for (name, values) in returned.components {
                        let changed = entity.components.get(&name) != Some(&values);
                        if changed {
                            if name == TRANSFORM {
                                dirty_2d = true;
                            } else if name == TRANSFORM3D {
                                dirty_3d = true;
                            } else if name == COLLIDER3D || name == WALK_SURFACE {
                                dirty_spatial3d = true;
                            }
                        }
                        if entity.components.insert(name, values).is_none() {
                            added_component = true;
                        }
                    }
                }
                if dirty_2d || dirty_3d || dirty_spatial3d || added_component {
                    let mut caches = self.caches.borrow_mut();
                    if dirty_2d {
                        caches.mark_transform_2d_dirty(&self.state, id);
                    }
                    if dirty_3d {
                        caches.mark_transform_3d_dirty(&self.state, id);
                    }
                    if dirty_spatial3d {
                        caches.mark_spatial3d_dirty();
                    }
                    if added_component {
                        caches.mark_names_dirty();
                    }
                }
                for (effect, line) in returned.effects {
                    let cause = Cause {
                        link,
                        entity: id,
                        behaviour,
                        line,
                    };
                    if let Some(skipped) = self.apply(effect, Some(cause)) {
                        self.report(behaviour, "", Some(line), DiagnosticKind::Script, skipped);
                    }
                }
            }
            Err(failure) => self.report(
                behaviour,
                &failure.module,
                failure.line,
                DiagnosticKind::Script,
                failure.message,
            ),
        }
        if let Some(trace) = &mut self.trace {
            trace.end_handler();
        }
    }

    /// Carry out, at once, what a script call from outside a handler asked
    /// for: an eval snippet or a game test. A request that cannot be
    /// carried out is reported against `file`. Returns what the call
    /// printed.
    pub(crate) fn carry_out(&mut self, requests: Requests, file: &str) -> Vec<String> {
        self.state.rng = requests.rng;
        self.state.next_id = requests.next_id;
        for report in requests.reports {
            self.report(
                &report.behaviour,
                &report.module,
                report.line,
                DiagnosticKind::Script,
                report.message,
            );
        }
        for (effect, line) in requests.effects {
            if let Some(skipped) = self.apply(effect, None) {
                self.diagnostics
                    .push(DiagnosticKind::Script, file, Some(line), skipped);
            }
        }
        requests.prints
    }

    /// Carry out one request. `cause` is the handler call that made it;
    /// `None` for a request from outside a handler. Returns why, if it
    /// could not be carried out.
    fn apply(&mut self, effect: Effect, cause: Option<Cause<'_>>) -> Option<String> {
        match effect {
            Effect::Spawn {
                id,
                parent,
                prefab,
                overrides,
            } => {
                if let Some(trace) = &mut self.trace {
                    trace.spawned(id, &prefab, parent);
                }
                if !self.contains(parent) {
                    return Some(format!(
                        "spawn of `{prefab}` skipped: its parent, entity {parent}, is gone"
                    ));
                }
                self.build(id, Some(parent), &prefab, &overrides, cause);
            }
            Effect::Remove(id) => {
                if let Some(trace) = &mut self.trace {
                    trace.removed(id);
                }
                // Removing what is already gone is the ordinary race.
                if self.contains(id) {
                    self.remove_tree(id, cause);
                }
            }
            Effect::Send {
                event,
                target,
                payload,
            } => {
                if let Some(trace) = &mut self.trace {
                    trace.sent(self.defs.events.get(&event), &event, target, &payload);
                }
                self.enqueue(&event, target, payload, cause);
            }
            Effect::Set {
                entity,
                component,
                field,
                value,
            } => {
                let target = self
                    .state
                    .entities
                    .get_mut(&entity)
                    .filter(|entity| !entity.removing)?;
                let Some(slot) = target
                    .components
                    .get_mut(&component)
                    .and_then(|values| values.get_mut(field))
                else {
                    return Some(format!("set skipped: entity {entity} has no `{component}`"));
                };
                if let Some(trace) = &mut self.trace
                    && let Some(def) = self.defs.components.get(&component)
                {
                    trace.changed(entity, &component, &def.fields[field].name, slot, &value);
                }
                *slot = value;
                if component == TRANSFORM {
                    self.caches
                        .borrow_mut()
                        .mark_transform_2d_dirty(&self.state, entity);
                } else if component == TRANSFORM3D {
                    self.caches
                        .borrow_mut()
                        .mark_transform_3d_dirty(&self.state, entity);
                } else if component == COLLIDER3D || component == WALK_SURFACE {
                    self.caches.borrow_mut().mark_spatial3d_dirty();
                }
            }
            Effect::SetVisible { entity, visible } => {
                if self.contains(entity) {
                    let _ = self.set_visible(entity, visible);
                }
            }
            Effect::SetEnabled { entity, enabled } => {
                if self.contains(entity) {
                    let _ = self.set_enabled(entity, enabled);
                }
            }
            // A handler's scene change waits for the step to end. Between
            // steps there is nothing to wait for.
            Effect::LoadScene(prefab) => match cause {
                Some(_) => {
                    if let Some(trace) = &mut self.trace {
                        trace.scene(&prefab);
                    }
                    self.state.pending_scene = Some(prefab);
                }
                None => return self.load_scene(&prefab).err(),
            },
            Effect::PlaySound(cue) => self.push_sound_cue(cue),
        }
        None
    }

    /// Start the trace's record of an event that is about to be delivered.
    fn trace_event(&mut self, event: &Queued, link: usize) {
        let cause = self.chain.get(link).and_then(|caused| {
            let parent = self.chain.get(caused.parent?)?;
            let (entity, line) = caused.by?;
            Some(TraceCause {
                id: parent.traced?,
                event: parent.event.clone(),
                entity,
                behaviour: caused.sender.clone()?,
                line,
            })
        });
        let def = self.defs.events.get(&event.name);
        let tick = self.state.tick;
        if let Some(trace) = &mut self.trace {
            let id = trace.begin_event(tick, def, event, cause);
            if let Some(link) = self.chain.get_mut(link) {
                link.traced = Some(id);
            }
        }
    }

    /// Report something a behaviour did, once per source location for as
    /// long as its script stays loaded. `module` is the Nybl module the
    /// location is in: empty for the behaviour's own file.
    fn report(
        &mut self,
        behaviour: &str,
        module: &str,
        line: Option<u32>,
        kind: DiagnosticKind,
        message: String,
    ) {
        let first = self
            .scripts
            .get(behaviour)
            .is_none_or(|script| script.borrow_mut().first_report(module, line.unwrap_or(0)));
        // The trace keeps every failure of the handler it is recording,
        // however often the same line has failed before.
        if !first && self.trace.is_none() {
            return;
        }
        let file = match module {
            "" | "#chain" | "#step" => self
                .defs
                .behaviours
                .get(behaviour)
                .map_or("", |def| def.file.as_str()),
            // A game module is reported by its file; an engine module has
            // none, and keeps its name.
            module => self
                .defs
                .modules
                .get(module)
                .map_or(module, |def| def.file.as_str()),
        };
        let diagnostic = Diagnostic {
            kind,
            file: file.to_string(),
            line: line.filter(|line| *line > 0),
            message,
        };
        if let Some(trace) = &mut self.trace {
            trace.failed(&diagnostic);
        }
        if first {
            self.diagnostics.report(diagnostic);
        }
    }
}

/// A chain of event names, shortened in the middle when long.
fn summary(names: &[&str]) -> String {
    if names.len() <= 8 {
        return names.join(" -> ");
    }
    format!(
        "{} -> ... -> {} ({} events)",
        names[..4].join(" -> "),
        names[names.len() - 2..].join(" -> "),
        names.len()
    )
}
