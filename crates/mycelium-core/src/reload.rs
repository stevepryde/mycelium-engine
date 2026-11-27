//! Hot reload: bringing a running world to what its content files now say.
//!
//! A reload reads again the files that changed, the files that failed last
//! time, and what derives from either. Everything is read and checked
//! against a copy of the definitions first. A definition that reads cleanly
//! replaces the one running; one that does not leaves the running one in
//! place and is reported. Only then is the world touched: scripts are
//! swapped, and live entities are brought to the new definitions.
//!
//! Live state meets a changed definition by one rule, field by field. A
//! field that still holds the value its prefab gave it follows the prefab
//! to the new value. A field the game has changed keeps its value, if that
//! value fits the field's type as now declared. Anything else takes the
//! newly authored value, or the declared default.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::defs::{
    Definitions, FileKind, PrefabNode, RecordDef, SPAWNED, Settings, check_inherited_key_conflicts,
    check_prefab_references,
};
use crate::diagnostics::Diagnostic;
use crate::project::{Files, LOAD_ORDER, Loaded, Problems, no_settings, read};
use crate::script::Script;
use crate::source::ContentSource;
use crate::step::Target;
use crate::value::{EntityId, Value};
use crate::wiring;
use crate::world::{Authored, Origin, OriginStep, State, World, child_steps, expand};

/// One definition a reload replaced, added or removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Reloaded {
    pub kind: FileKind,
    pub name: String,
    pub file: String,
    /// The definition is gone, because its file is.
    pub removed: bool,
}

/// What a reload did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ReloadReport {
    /// What now runs from new content, in the order it was loaded: the
    /// definitions whose files changed, and the definitions that derive
    /// from them.
    pub reloaded: Vec<Reloaded>,
    /// Every file whose present content is not what is running, with why.
    /// The last version of it that loaded is still in use. This is the
    /// whole list after the reload, not only what this reload added.
    pub failed: Vec<Diagnostic>,
    /// The settings this reload read from `game.ron` that wait for the
    /// world to be built again: `tick_rate` when it is not the rate the
    /// world runs at, `start_scene` and `root` when this reload changed
    /// them.
    pub restart: Vec<String>,
}

impl World {
    /// Apply changes to the content directory to the running world. Call it
    /// between steps. `changed` holds the paths, relative to the content
    /// root, of the files that were created, modified or deleted.
    ///
    /// Only what derives from a change is reloaded, and entities keep their
    /// state. A file that fails to load changes nothing: its last good
    /// version keeps running, and it is tried again on every later reload
    /// until it loads. Each failure is in the returned report and, when it
    /// is new, is also queued for [`World::drain_diagnostics`].
    pub fn reload(&mut self, source: &dyn ContentSource, changed: &[String]) -> ReloadReport {
        let files = match source.list() {
            Ok(paths) => Files::index(paths),
            Err(problem) => {
                let problem = Diagnostic::content("", None, problem);
                self.diagnostics.report(problem.clone());
                return ReloadReport {
                    failed: vec![problem],
                    ..ReloadReport::default()
                };
            }
        };
        let touched = |path: &str| changed.iter().any(|changed| changed == path);
        let mut round = Round {
            source,
            files: &files,
            old: &self.defs,
            state: &self.state,
            defs: self.defs.clone(),
            scripts: BTreeMap::new(),
            reloaded: Vec::new(),
            restart: Vec::new(),
            failed: BTreeMap::new(),
            dirty: BTreeSet::new(),
            prefabs_read: BTreeSet::new(),
            gone: Vec::new(),
            pending_deletions: BTreeSet::new(),
        };
        for (path, why) in &files.rejected {
            if touched(path) || self.stale.contains_key(path) {
                let problem = Diagnostic::content(path, None, why.as_str());
                round.failed.insert(path.clone(), vec![problem]);
            }
        }
        for path in changed.iter().chain(self.stale.keys()) {
            if let Some((kind, name)) = FileKind::of(path) {
                round.dirty.insert((kind, name.to_string()));
            }
        }
        round.run();
        let Round {
            defs,
            scripts,
            reloaded,
            restart,
            failed,
            pending_deletions,
            ..
        } = round;

        // Everything has been read. From here on nothing can fail.
        let cycles = wiring::cycles(&self.defs.behaviours);
        let old = std::mem::replace(&mut self.defs, defs);
        self.scripts
            .retain(|name, _| self.defs.behaviours.contains_key(name));
        let loaded: BTreeSet<String> = scripts.keys().cloned().collect();
        self.state
            .exports
            .retain(|name, _| self.defs.behaviours.contains_key(name));
        for (name, script) in scripts {
            self.adopt_exports(&name);
            self.scripts.insert(name, RefCell::new(script));
        }
        self.adopt(&old);
        self.report_cycles(&cycles, &loaded);

        // A failure is news when its file, or a file it points at, was just
        // changed, or when it is not the failure that file had before.
        let stale = std::mem::take(&mut self.stale);
        self.report_failures(&failed, |path| {
            touched(path)
                || failed[path].iter().any(|problem| touched(&problem.file))
                || stale.get(path) != failed.get(path)
        });
        let mut report = ReloadReport {
            reloaded,
            failed: Vec::new(),
            restart,
        };
        for problem in failed.values().flatten() {
            if !report.failed.contains(problem) {
                report.failed.push(problem.clone());
            }
        }
        self.stale = failed;
        self.live_blocked_prefabs = pending_deletions
            .iter()
            .filter(|(kind, name)| {
                *kind == FileKind::Prefab && prefab_in_use_by_world(&self.state, name)
            })
            .map(|(_, name)| name.clone())
            .collect();
        self.pending_deletions = pending_deletions;
        report
    }

    /// Whether any deleted definition is still retained because something was
    /// using it on the last reload.
    pub fn has_pending_deletions(&self) -> bool {
        !self.pending_deletions.is_empty()
    }

    /// Re-evaluate pending definition deletions once a deleted prefab's last
    /// live use (entity or pending scene change) has disappeared. Returns
    /// `None` without touching `source` when nothing is pending or every
    /// live-blocked deletion is still in use.
    pub fn retry_pending_deletions(&mut self, source: &dyn ContentSource) -> Option<ReloadReport> {
        let ready = self
            .live_blocked_prefabs
            .iter()
            .any(|name| !prefab_in_use_by_world(&self.state, name));
        if !ready {
            return None;
        }
        Some(self.reload(source, &[]))
    }

    /// Bring live state to the definitions just swapped in, given the ones
    /// that were running.
    fn adopt(&mut self, old: &Definitions) {
        for player in self.state.players.values_mut() {
            player
                .actions
                .retain(|name, _| self.defs.settings.actions.contains_key(name));
        }
        self.state.queue.retain_mut(|queued| {
            match (
                old.events.get(&queued.name),
                self.defs.events.get(&queued.name),
            ) {
                (_, None) => false,
                (Some(was), Some(now)) if was != now => {
                    queued.payload = merge(was, now, &queued.payload, None, None);
                    true
                }
                _ => true,
            }
        });

        // The components whose declaration is not what it was.
        let changed: BTreeSet<&String> = old
            .components
            .keys()
            .chain(self.defs.components.keys())
            .filter(|name| old.components.get(*name) != self.defs.components.get(*name))
            .collect();

        // Each entity a prefab was built at, with what that prefab came to
        // before and comes to now. An entity on its way out holds no place:
        // a child the prefab lost and has again is built anew.
        let mut roots = Vec::new();
        let mut placed = BTreeMap::new();
        for (id, entity) in &self.state.entities {
            let (false, Some(origin)) = (entity.removing, &entity.origin) else {
                continue;
            };
            placed.insert(origin.clone(), *id);
            if let (true, Some(prefab)) = (origin.path.is_empty(), &entity.prefab) {
                roots.push((*id, prefab.clone()));
            }
        }
        let mut expansions: BTreeMap<&str, (Option<Authored>, Option<Authored>)> = BTreeMap::new();
        for (_, prefab) in &roots {
            expansions.entry(prefab).or_insert_with(|| {
                let authored = |defs| expand(defs, prefab).map(|(authored, _)| authored);
                (authored(old), authored(&self.defs))
            });
        }
        let mut patch = Patch {
            old,
            new: &self.defs,
            state: &mut self.state,
            placed,
            handled: BTreeSet::new(),
            created: Vec::new(),
            lost: Vec::new(),
        };
        for (id, prefab) in &roots {
            let (Some(was), Some(now)) = &expansions[prefab.as_str()] else {
                continue;
            };
            if was != now || !changed.is_empty() {
                let origin = Origin {
                    root: *id,
                    path: Vec::new(),
                };
                patch.entity(*id, was, now, &origin);
            }
        }
        let Patch {
            mut handled,
            created,
            lost,
            ..
        } = patch;
        // An entity this reload built is already what the new definitions
        // say: it holds nothing from before to carry over.
        handled.extend(&created);

        // A behaviour goes only once no prefab attaches it. An entity that
        // still has it then is one no prefab accounts for, and loses it, so
        // that an entity never names a behaviour that is not loaded. On a
        // client an entity's behaviours are the server's to change.
        if self.role.is_authority()
            && old
                .behaviours
                .keys()
                .any(|name| !self.defs.behaviours.contains_key(name))
        {
            for entity in self.state.entities.values_mut() {
                entity
                    .behaviours
                    .retain(|name| self.defs.behaviours.contains_key(name));
            }
        }

        // Entities no prefab accounts for keep what they hold, as far as
        // the changed declarations allow.
        if !changed.is_empty() {
            for (id, entity) in &mut self.state.entities {
                if handled.contains(id) {
                    continue;
                }
                for name in &changed {
                    let Some(live) = entity.components.get(*name) else {
                        continue;
                    };
                    match (old.components.get(*name), self.defs.components.get(*name)) {
                        (Some(was), Some(now)) => {
                            let merged = merge(was, now, live, None, None);
                            entity.components.insert((*name).clone(), merged);
                        }
                        _ => drop(entity.components.remove(*name)),
                    }
                }
            }
        }
        for id in lost {
            if self.contains(id) {
                self.remove_tree(id, None);
            }
        }
        for id in created {
            if self.handles(id, SPAWNED) {
                self.enqueue(SPAWNED, Target::Entity(id), Vec::new(), None);
            }
        }
        self.invalidate_caches();
        self.adopt_replica();
    }
}

/// One component's values under its new declaration. `live` is what the
/// entity holds, laid out as `old` declares. `was` and `now` are what the
/// entity's prefab gave this component before and gives it now, if a prefab
/// accounts for the entity.
fn merge(
    old: &RecordDef,
    new: &RecordDef,
    live: &[Value],
    was: Option<&Vec<Value>>,
    now: Option<&Vec<Value>>,
) -> Vec<Value> {
    new.fields
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let authored = now.and_then(|values| values.get(index));
            let fresh = || authored.unwrap_or(&field.default).clone();
            let before = old.field_index(&field.name);
            let Some(live) = before.and_then(|index| live.get(index)) else {
                return fresh();
            };
            let untouched =
                before.and_then(|index| was?.get(index)) == Some(live) && authored.is_some();
            if untouched {
                return fresh();
            }
            field.ty.check(live.clone()).unwrap_or_else(|_| fresh())
        })
        .collect()
}

/// Brings the entities built from one prefab to what it now describes.
struct Patch<'a> {
    old: &'a Definitions,
    new: &'a Definitions,
    state: &'a mut State,
    /// Every prefab-built entity, by its place in its build.
    placed: BTreeMap<Origin, EntityId>,
    /// The entities a prefab accounted for.
    handled: BTreeSet<EntityId>,
    /// Entities created for children the prefab gained.
    created: Vec<EntityId>,
    /// Entities to remove, for children the prefab lost.
    lost: Vec<EntityId>,
}

impl Patch<'_> {
    /// Bring entity `id` from what its prefab described, `was`, to what it
    /// describes `now`. `origin` is the entity's place in its build.
    fn entity(&mut self, id: EntityId, was: &Authored, now: &Authored, origin: &Origin) {
        // An entity on its way out is left as it is.
        let Some(entity) = self
            .state
            .entities
            .get_mut(&id)
            .filter(|entity| !entity.removing)
        else {
            return;
        };
        self.handled.insert(id);
        let names: BTreeSet<String> = entity
            .components
            .keys()
            .chain(now.components.keys())
            .cloned()
            .collect();
        for name in names {
            let Some(def) = self.new.components.get(&name) else {
                entity.components.remove(&name);
                continue;
            };
            let (given, gives) = (was.components.get(&name), now.components.get(&name));
            match entity.components.get(&name) {
                // The prefab gave this component and no longer does.
                Some(_) if given.is_some() && gives.is_none() => {
                    entity.components.remove(&name);
                }
                Some(live) => {
                    let old = self.old.components.get(&name).unwrap_or(def);
                    let merged = merge(old, def, live, given, gives);
                    entity.components.insert(name, merged);
                }
                None => {
                    if let Some(values) = gives {
                        entity.components.insert(name, values.clone());
                    }
                }
            }
        }
        // Only a prefab attaches behaviours, so the prefab's list is the
        // entity's.
        entity.behaviours = now.behaviours.clone();
        entity.prefab = now.prefab.clone();
        // Follow authored scene-graph metadata when untouched at runtime.
        if entity.name == was.name {
            entity.name = now.name.clone();
        }
        if entity.visible == was.visible {
            entity.visible = now.visible;
        }
        if entity.enabled == was.enabled {
            entity.enabled = now.enabled;
        }
        if entity.persistent == was.persistent {
            entity.persistent = now.persistent;
        }

        // Children are matched by author key when given, else by position
        // among unkeyed siblings. One the game has removed stays removed.
        let was_list = child_steps(&was.children);
        let was_by_step: BTreeMap<&OriginStep, &Authored> = was_list
            .iter()
            .map(|(step, child)| (step, *child))
            .collect();
        let now_list = child_steps(&now.children);
        let mut kept_steps = BTreeSet::new();
        for (step, now_child) in &now_list {
            let place = origin.child(step.clone());
            let child = self.placed.get(&place).copied();
            match (was_by_step.get(step), child) {
                (Some(was_child), Some(child)) => self.entity(child, was_child, now_child, &place),
                (None, None) => {
                    let child = self.state.allocate();
                    self.state.insert(child, Some(id));
                    self.created.push(child);
                    self.state
                        .instantiate(child, now_child, &place, &mut self.created, None);
                }
                _ => {}
            }
            kept_steps.insert(step);
        }
        for (step, _) in &was_list {
            if !kept_steps.contains(step)
                && let Some(&child) = self.placed.get(&origin.child(step.clone()))
            {
                self.lost.push(child);
            }
        }
    }
}

/// One reload's reading: everything is read into `defs`, a copy, and
/// nothing running is touched.
struct Round<'a> {
    source: &'a dyn ContentSource,
    files: &'a Files,
    /// What is running.
    old: &'a Definitions,
    /// The live world, which uses definitions too.
    state: &'a State,
    /// What will be running.
    defs: Definitions,
    /// The scripts loaded this round, by behaviour.
    scripts: BTreeMap<String, Script>,
    reloaded: Vec<Reloaded>,
    /// The settings read this round that wait for a restart.
    restart: Vec<String>,
    /// The files that did not load, each with why.
    failed: BTreeMap<String, Problems>,
    /// The definitions to read again.
    dirty: BTreeSet<(FileKind, String)>,
    /// The prefabs read this round.
    prefabs_read: BTreeSet<String>,
    /// The definitions whose files are gone.
    gone: Vec<(FileKind, String)>,
    /// The deleted definitions that could not be removed yet because
    /// something still uses them.
    pending_deletions: BTreeSet<(FileKind, String)>,
}

impl Round<'_> {
    fn run(&mut self) {
        for kind in LOAD_ORDER {
            let names: Vec<String> = self
                .dirty
                .iter()
                .filter(|(dirty, _)| *dirty == kind)
                .map(|(_, name)| name.clone())
                .collect();
            for name in names {
                if self.read_again(kind, &name) {
                    self.mark_dependents(kind, &name);
                }
                if kind == FileKind::Prefab {
                    self.prefabs_read.insert(name);
                }
            }
        }
        self.check_prefab_references();
        self.remove_gone();
        self.remap_prefabs();
    }

    /// Read one definition again. Returns whether it replaced what `defs`
    /// held.
    fn read_again(&mut self, kind: FileKind, name: &str) -> bool {
        let Some(path) = self.files.path(kind, name) else {
            if kind == FileKind::Settings {
                self.failed
                    .insert("game.ron".to_string(), vec![no_settings()]);
            } else if declared(&self.defs, kind, name).is_some() {
                self.gone.push((kind, name.to_string()));
            }
            return false;
        };
        match read(self.source, self.files, &self.defs, kind, name, path) {
            Ok((mut loaded, doubts)) if doubts.is_empty() => {
                if let Loaded::Settings(settings) = &mut loaded {
                    self.hold_back(settings);
                }
                if loaded.is_held(&self.defs, name) {
                    return false;
                }
                if let Some(script) = loaded.install(&mut self.defs, name) {
                    self.scripts.insert(name.to_string(), script);
                }
                self.reloaded.push(Reloaded {
                    kind,
                    name: name.to_string(),
                    file: path.to_string(),
                    removed: false,
                });
                true
            }
            Ok((_, problems)) | Err(problems) => {
                self.failed.insert(path.to_string(), problems);
                false
            }
        }
    }

    /// Keep what a running world cannot take from settings just read, and
    /// note it. The app steps the world at the rate it started with, so the
    /// world goes on counting time at that rate. The root and the first
    /// scene are built once, when the world is.
    fn hold_back(&mut self, settings: &mut Settings) {
        let running = &self.old.settings;
        let waits = [
            ("tick_rate", settings.tick_rate != running.tick_rate),
            ("start_scene", settings.start_scene != running.start_scene),
            ("root", settings.root != running.root),
        ];
        settings.tick_rate = running.tick_rate;
        self.restart = waits
            .iter()
            .filter(|(_, waits)| *waits)
            .map(|(name, _)| name.to_string())
            .collect();
    }

    /// Mark what derives from a definition that was replaced, so that it
    /// is read again too. Every dependent is of a kind that loads later.
    fn mark_dependents(&mut self, kind: FileKind, name: &str) {
        let behaviours = self.defs.behaviours.values();
        let dependents: Vec<(FileKind, String)> = match kind {
            // A script's step limit is fixed when it loads.
            FileKind::Settings
                if self.old.settings.max_script_steps != self.defs.settings.max_script_steps =>
            {
                behaviours
                    .map(|behaviour| (FileKind::Behaviour, behaviour.name.clone()))
                    .collect()
            }
            // A behaviour's script instance holds its own copy of every
            // module it imports.
            FileKind::Module => behaviours
                .filter(|behaviour| behaviour.modules.contains(name))
                .map(|behaviour| (FileKind::Behaviour, behaviour.name.clone()))
                .collect(),
            // A prefab's values are checked against the declaration.
            FileKind::Component => self
                .defs
                .prefabs
                .values()
                .filter(|prefab| {
                    let mut uses = false;
                    prefab.root.walk(&mut |node| {
                        uses |= node.components.iter().any(|(used, _)| used == name);
                    });
                    uses
                })
                .map(|prefab| (FileKind::Prefab, prefab.name.clone()))
                .collect(),
            _ => Vec::new(),
        };
        self.dirty.extend(dependents);
    }

    /// Remove the definitions whose files are gone, once nothing loaded
    /// uses them. One that is still used stays, and each use is reported:
    /// taking it away would break what uses it.
    fn remove_gone(&mut self) {
        let mut gone = std::mem::take(&mut self.gone);
        loop {
            let waiting = gone.len();
            gone.retain(|(kind, name)| {
                if !self.uses(*kind, name).is_empty() {
                    return true;
                }
                if let Some(file) = declared(&self.defs, *kind, name) {
                    remove(&mut self.defs, *kind, name);
                    self.reloaded.push(Reloaded {
                        kind: *kind,
                        name: name.clone(),
                        file,
                        removed: true,
                    });
                }
                false
            });
            if gone.len() == waiting {
                break;
            }
        }
        for (kind, name) in gone {
            if let Some(file) = declared(&self.defs, kind, &name) {
                self.failed.insert(file, self.uses(kind, &name));
                self.pending_deletions.insert((kind, name));
            }
        }
    }

    /// A report for each use of a definition by something loaded, and one
    /// for its use by the live world.
    fn uses(&self, kind: FileKind, name: &str) -> Problems {
        let what = match kind {
            FileKind::Settings => "settings",
            FileKind::Component => "component",
            FileKind::Event => "event",
            FileKind::Ask => "ask",
            FileKind::Module => "module",
            FileKind::Behaviour => "behaviour",
            FileKind::Prefab => "prefab",
        };
        let mut uses = Vec::new();
        let mut report = |file: &str, line: Option<u32>, how: &str| {
            let message = format!(
                "this still {how} {what} `{name}`, whose file is gone. `{name}` stays loaded until nothing uses it"
            );
            uses.push(Diagnostic::content(file, line, message));
        };
        for behaviour in self.defs.behaviours.values() {
            let how = match kind {
                FileKind::Component if behaviour.components.iter().any(|used| used == name) => {
                    "declares"
                }
                FileKind::Event if behaviour.events.contains(name) => "handles",
                FileKind::Ask if behaviour.answers.contains(name) => "answers",
                FileKind::Module if behaviour.modules.contains(name) => "imports",
                _ => continue,
            };
            report(&behaviour.file, None, how);
        }
        for module in self.defs.modules.values() {
            if kind == FileKind::Module && module.imports.contains(name) {
                let line = module.wiring.uses.iter().find(|(path, _)| path == name);
                report(&module.file, line.map(|(_, line)| *line), "imports");
            }
        }
        for prefab in self.defs.prefabs.values() {
            prefab.root.walk(&mut |node| {
                let how = match kind {
                    FileKind::Component if node.components.iter().any(|(used, _)| used == name) => {
                        "uses"
                    }
                    FileKind::Behaviour if node.behaviours.iter().any(|used| used == name) => {
                        "attaches"
                    }
                    FileKind::Prefab if node.prefab.as_deref() == Some(name) => "starts from",
                    _ => return,
                };
                report(&prefab.file, Some(node.line), how);
            });
        }

        // The live world uses a prefab too: the entity each build of it
        // began at is brought to its edits by its name, and what attaches
        // that entity's behaviours is the prefab. A scene change that is
        // waiting needs its prefab.
        if kind != FileKind::Prefab {
            return uses;
        }
        let file = declared(&self.defs, kind, name).unwrap_or_default();
        let mut built = live_prefab_roots(self.state, name);
        if let Some(first) = built.next() {
            let others = match built.count() {
                0 => String::new(),
                1 => " and 1 other".to_string(),
                more => format!(" and {more} others"),
            };
            uses.push(Diagnostic::content(
                &file,
                None,
                format!(
                    "entity {first}{others} is still built from prefab `{name}`, whose file is gone. `{name}` stays loaded until nothing uses it"
                ),
            ));
        }
        if self.state.pending_scene.as_deref() == Some(name) {
            uses.push(Diagnostic::content(
                &file,
                None,
                format!(
                    "the scene change a script asked for still needs prefab `{name}`, whose file is gone. `{name}` stays loaded until nothing uses it"
                ),
            ));
        }
        uses
    }

    /// Fail the prefabs read this round whose references cannot be
    /// followed, putting back what was running.
    fn check_prefab_references(&mut self) {
        // A prefab whose file is gone counts while it is still loaded.
        let mut known = self.files.prefabs();
        known.extend(self.defs.prefabs.keys().cloned());
        loop {
            let mut put_back = false;
            let active_edits: BTreeSet<String> = self
                .prefabs_read
                .iter()
                .filter(|name| self.defs.prefabs.get(*name) != self.old.prefabs.get(*name))
                .cloned()
                .collect();
            let mut problems = check_prefab_references(&self.defs.prefabs, &known);
            problems.extend(check_inherited_key_conflicts(
                &self.defs.prefabs,
                &active_edits,
            ));
            for (file, line, message) in problems {
                let Some((FileKind::Prefab, name)) = FileKind::of(&file) else {
                    continue;
                };
                if !self.prefabs_read.contains(name) {
                    continue;
                }
                let problem = Diagnostic::content(&file, Some(line), message);
                let problems = self.failed.entry(file.clone()).or_default();
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
                let running = self.old.prefabs.get(name);
                if self.defs.prefabs.get(name) != running {
                    match running {
                        Some(running) => {
                            drop(self.defs.prefabs.insert(name.to_string(), running.clone()))
                        }
                        None => drop(self.defs.prefabs.remove(name)),
                    }
                    self.reloaded.retain(|entry| {
                        (entry.kind, entry.name.as_str()) != (FileKind::Prefab, name)
                    });
                    put_back = true;
                }
            }
            if !put_back {
                break;
            }
        }
    }

    /// A prefab holds each value by the position of its field. Where a
    /// component's declaration changed and the prefab was not replaced by a
    /// fresh reading, move its values to the fields' new positions, and
    /// drop those whose field is gone or no longer fits.
    fn remap_prefabs(&mut self) {
        let Definitions {
            components,
            prefabs,
            ..
        } = &mut self.defs;
        let old = self.old;
        let changed = old
            .components
            .iter()
            .any(|(name, def)| components.get(name) != Some(def));
        if !changed {
            return;
        }
        for (name, prefab) in prefabs {
            if old.prefabs.get(name) == Some(prefab) {
                remap(&mut prefab.root, &old.components, components);
            }
        }
    }
}

fn remap(
    node: &mut PrefabNode,
    old: &BTreeMap<String, RecordDef>,
    new: &BTreeMap<String, RecordDef>,
) {
    node.components.retain_mut(|(name, fields)| {
        let (Some(was), Some(now)) = (old.get(name), new.get(name)) else {
            return new.contains_key(name);
        };
        if was != now {
            *fields = std::mem::take(fields)
                .into_iter()
                .filter_map(|(index, value)| {
                    let index = now.field_index(&was.fields.get(index)?.name)?;
                    Some((index, now.fields[index].ty.check(value).ok()?))
                })
                .collect();
        }
        true
    });
    for child in &mut node.children {
        remap(child, old, new);
    }
}

/// Live root entities whose build began from prefab `name`.
fn live_prefab_roots<'a>(state: &'a State, name: &'a str) -> impl Iterator<Item = EntityId> + 'a {
    state
        .entities
        .iter()
        .filter(move |(_, entity)| {
            let begins_a_build = entity
                .origin
                .as_ref()
                .is_some_and(|origin| origin.path.is_empty());
            begins_a_build && !entity.removing && entity.prefab.as_deref() == Some(name)
        })
        .map(|(id, _)| *id)
}

/// Whether the live world still uses prefab `name`: either a live entity
/// built from it exists, or a pending scene change names it.
fn prefab_in_use_by_world(state: &State, name: &str) -> bool {
    state.pending_scene.as_deref() == Some(name) || live_prefab_roots(state, name).next().is_some()
}

/// The file a definition the game declares came from. `None` for what the
/// engine declares and for what is not declared at all.
fn declared(defs: &Definitions, kind: FileKind, name: &str) -> Option<String> {
    match kind {
        FileKind::Settings => None,
        FileKind::Component => defs.components.get(name)?.file.clone(),
        FileKind::Event => defs.events.get(name)?.file.clone(),
        FileKind::Ask => defs.asks.get(name)?.params.file.clone(),
        FileKind::Module => Some(defs.modules.get(name)?.file.clone()),
        FileKind::Behaviour => Some(defs.behaviours.get(name)?.file.clone()),
        FileKind::Prefab => Some(defs.prefabs.get(name)?.file.clone()),
    }
}

fn remove(defs: &mut Definitions, kind: FileKind, name: &str) {
    match kind {
        FileKind::Settings => {}
        FileKind::Component => drop(defs.components.remove(name)),
        FileKind::Event => drop(defs.events.remove(name)),
        FileKind::Ask => drop(defs.asks.remove(name)),
        FileKind::Module => drop(defs.modules.remove(name)),
        FileKind::Behaviour => drop(defs.behaviours.remove(name)),
        FileKind::Prefab => drop(defs.prefabs.remove(name)),
    }
}
