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
//!
//! Delivery takes events first in, first out. One event goes to its
//! recipients in ascending entity id, and on one entity to its behaviours
//! in attachment order. After each handler returns normally, the components
//! it returned are written and then its requests are applied, in the order
//! it made them, before the next handler runs. A handler never runs inside
//! another.

use serde::Serialize;

use crate::defs::{ACTION_PRESSED, ACTION_RELEASED, REMOVED, TICK};
use crate::diagnostics::DiagnosticKind;
use crate::script::Effect;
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

    /// Set an input action's state, before a step. `held` is whether it
    /// counts as pressed and `value` its analog value. The state stays as
    /// set until it is set again. When `held` changes, `action_pressed` or
    /// `action_released` is queued for every entity, to be delivered in the
    /// next step. An action `game.ron` does not declare is reported and
    /// ignored.
    pub fn set_action(&mut self, action: &str, held: bool, value: f64) {
        let problem = if !self.defs.settings.actions.contains_key(action) {
            Some("is not declared: add it to `actions` in game.ron")
        } else if !value.is_finite() {
            Some("was given a value that is not a finite number")
        } else {
            None
        };
        if let Some(problem) = problem {
            self.diagnostics.push(
                DiagnosticKind::Input,
                "game.ron",
                None,
                format!("input action `{action}` {problem}"),
            );
            return;
        }
        let state = self.state.actions.entry(action.to_string()).or_default();
        let was_held = std::mem::replace(&mut state.held, held);
        state.value = value;
        if was_held != held {
            let event = if held {
                ACTION_PRESSED
            } else {
                ACTION_RELEASED
            };
            if self.defs.handled(event) {
                let payload = vec![Value::Str(action.to_string())];
                self.enqueue(event, Target::Broadcast, payload, None);
            }
        }
    }

    /// Advance the simulation by one fixed step.
    pub fn step(&mut self) {
        self.state.tick += 1;
        if let Some(scene) = self.state.pending_scene.take()
            && let Err(problem) = self.load_scene(&scene)
        {
            self.diagnostics
                .push(DiagnosticKind::Script, "", None, problem);
        }
        if self.defs.handled(TICK) {
            let dt = Value::Float(self.dt());
            self.enqueue(TICK, Target::Broadcast, vec![dt], None);
        }
        self.deliver_queue();

        // The systems are taken out so each can be handed the world.
        let mut systems = std::mem::take(&mut self.systems);
        for system in &mut systems {
            system.run(self);
        }
        systems.append(&mut self.systems);
        self.systems = systems;
        self.deliver_queue();

        self.finish_removals();
        self.chain.clear();
        self.delivered = 0;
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
                });
                self.chain.len() - 1
            });
            self.deliver(&event, link);
        }
    }

    /// Run every handler one event reaches.
    fn deliver(&mut self, event: &Queued, link: usize) {
        if !self.defs.handled(&event.name) {
            return;
        }
        // An entity being removed hears `removed` and nothing else.
        let hears = |removing: bool| removing == (event.name == REMOVED);
        let mut recipients = Vec::new();
        let mut collect = |id: EntityId| {
            let Some(entity) = self.state.entities.get(&id) else {
                return;
            };
            if !hears(entity.removing) {
                return;
            }
            for behaviour in &entity.behaviours {
                let handles = self
                    .defs
                    .behaviours
                    .get(behaviour)
                    .is_some_and(|def| def.events.contains(&event.name));
                if handles {
                    recipients.push((id, behaviour.clone()));
                }
            }
        };
        match event.target {
            Target::Entity(id) => collect(id),
            Target::Broadcast => self.state.entities.keys().copied().for_each(collect),
        }
        for (id, behaviour) in recipients {
            // An earlier handler of this same event may have removed it.
            let still_hears = self
                .state
                .entities
                .get(&id)
                .is_some_and(|entity| hears(entity.removing));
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
        let outcome =
            script
                .borrow_mut()
                .call(&self.defs, &self.state, &self.scripts, def, id, event);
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
                self.state.rng = returned.rng;
                self.state.next_id = returned.next_id;
                if let Some(entity) = self.state.entities.get_mut(&id) {
                    entity.components.extend(returned.components);
                }
                for (effect, line) in returned.effects {
                    let cause = Cause {
                        link,
                        behaviour,
                        line,
                    };
                    self.apply(effect, cause);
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
    }

    /// Carry out one request a handler made.
    fn apply(&mut self, effect: Effect, cause: Cause<'_>) {
        let skipped = match effect {
            Effect::Spawn {
                id,
                parent,
                prefab,
                overrides,
            } => {
                if self.contains(parent) {
                    self.build(id, Some(parent), &prefab, &overrides, Some(cause));
                    return;
                }
                format!("spawn of `{prefab}` skipped: its parent, entity {parent}, is gone")
            }
            Effect::Remove(id) => {
                // Removing what is already gone is the ordinary race.
                if self.contains(id) {
                    self.remove_tree(id, Some(cause));
                }
                return;
            }
            Effect::Send {
                event,
                target,
                payload,
            } => {
                self.enqueue(&event, target, payload, Some(cause));
                return;
            }
            Effect::Set {
                entity,
                component,
                field,
                value,
            } => {
                let Some(target) = self
                    .state
                    .entities
                    .get_mut(&entity)
                    .filter(|entity| !entity.removing)
                else {
                    return;
                };
                match target
                    .components
                    .get_mut(&component)
                    .and_then(|values| values.get_mut(field))
                {
                    Some(slot) => {
                        *slot = value;
                        return;
                    }
                    None => format!("set skipped: entity {entity} has no `{component}`"),
                }
            }
            Effect::LoadScene(prefab) => {
                self.state.pending_scene = Some(prefab);
                return;
            }
        };
        self.report(
            cause.behaviour,
            "",
            Some(cause.line),
            DiagnosticKind::Script,
            skipped,
        );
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
        if !first {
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
        self.diagnostics.push(kind, file, line, message);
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
