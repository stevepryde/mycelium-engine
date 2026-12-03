//! Loading a game from its content directory.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use nybl::InstanceGroup;

use crate::defs::{
    AskDef, BehaviourDef, Definitions, FileKind, ModuleDef, PrefabDef, RecordDef, Settings,
    check_name, check_prefab_references,
};
use crate::diagnostics::{Diagnostic, DiagnosticKind};
use crate::ron;
use crate::script::{Script, load_module};
use crate::source::ContentSource;
use crate::wiring;
use crate::world::World;

/// The order definitions load in: each kind after the kinds it refers to.
pub(crate) const LOAD_ORDER: [FileKind; 7] = [
    FileKind::Settings,
    FileKind::Component,
    FileKind::Event,
    FileKind::Ask,
    FileKind::Module,
    FileKind::Behaviour,
    FileKind::Prefab,
];

/// The content files, by what each defines.
pub(crate) struct Files {
    /// Kind, then definition name, to the path of the file that defines it.
    defined: BTreeMap<FileKind, BTreeMap<String, String>>,
    /// The files that cannot be used, each with why.
    pub rejected: Vec<(String, String)>,
}

impl Files {
    /// Decide what each file is from its name. Where two files define the
    /// same thing, the first path in order does.
    pub fn index(mut paths: Vec<String>) -> Self {
        paths.sort();
        let mut files = Self {
            defined: BTreeMap::new(),
            rejected: Vec::new(),
        };
        for path in paths {
            let Some((kind, name)) = FileKind::of(&path) else {
                // A test file is run by the test runner and is no part of
                // the game.
                let test = crate::testing::test_name(&path).is_some();
                if !test && (path.ends_with(".ron") || path.ends_with(".nybl")) {
                    let why = "the file name does not say what this is; expected game.ron, <name>.component.ron, <name>.event.ron, <name>.ask.ron, <name>.prefab.ron, <name>.behaviour.nybl, <name>.module.nybl or <name>.test.nybl";
                    files.rejected.push((path, why.to_string()));
                }
                continue;
            };
            if let Err(problem) = check_name(name) {
                files.rejected.push((path, problem));
                continue;
            }
            let of_kind = files.defined.entry(kind).or_default();
            if let Some(first) = of_kind.get(name) {
                let why = format!(
                    "`{name}` is already defined by {first}; names are unique across the whole game"
                );
                files.rejected.push((path, why));
                continue;
            }
            of_kind.insert(name.to_string(), path);
        }
        files
    }

    /// The path of the file that defines `name`.
    pub fn path(&self, kind: FileKind, name: &str) -> Option<&str> {
        Some(self.defined.get(&kind)?.get(name)?.as_str())
    }

    pub fn has(&self, kind: FileKind, name: &str) -> bool {
        self.path(kind, name).is_some()
    }

    /// The name and path of every definition of one kind, in name order.
    pub fn of(&self, kind: FileKind) -> impl Iterator<Item = (&str, &str)> {
        self.defined
            .get(&kind)
            .into_iter()
            .flatten()
            .map(|(name, path)| (name.as_str(), path.as_str()))
    }

    /// The names of the prefabs that have a file, loaded or not.
    pub fn prefabs(&self) -> BTreeSet<String> {
        self.of(FileKind::Prefab)
            .map(|(name, _)| name.to_string())
            .collect()
    }
}

/// One definition read from its file.
pub(crate) enum Loaded {
    Settings(Settings),
    Component(RecordDef),
    Event(RecordDef),
    Ask(AskDef),
    Module(ModuleDef),
    Behaviour(Box<Script>, BehaviourDef),
    Prefab(PrefabDef),
}

/// Why a file did not load.
pub(crate) type Problems = Vec<Diagnostic>;

/// Read the definition `name` of `kind` from `path`, against what `defs`
/// already holds. Returns it with any problem that does not stop it being
/// used, or the problems that do.
pub(crate) fn read(
    source: &dyn ContentSource,
    files: &Files,
    defs: &Definitions,
    kind: FileKind,
    name: &str,
    path: &str,
    group: &InstanceGroup,
) -> Result<(Loaded, Problems), Problems> {
    let fail = |line: Option<u32>, message: String| vec![Diagnostic::content(path, line, message)];
    let at = |error: ron::Error| fail(Some(error.line), error.message);
    let text = || {
        let bytes = source.read(path).map_err(|problem| fail(None, problem))?;
        String::from_utf8(bytes).map_err(|_| fail(None, "the file is not UTF-8 text".to_string()))
    };
    let node = || ron::parse(&text()?).map_err(at);
    let engine = || fail(None, format!("`{name}` is declared by the engine"));
    let mut doubts = Vec::new();
    let loaded = match kind {
        FileKind::Settings => {
            let node = node()?;
            let settings = Settings::from_ron(&node).map_err(at)?;
            for (key, prefab) in [
                ("root", &settings.root),
                ("start_scene", &settings.start_scene),
            ] {
                // A prefab file that failed to load has its own report.
                if let Some(prefab) = prefab
                    && !files.has(FileKind::Prefab, prefab)
                {
                    let line = node
                        .as_fields()
                        .ok()
                        .and_then(|fields| fields.iter().find(|field| field.name == key))
                        .map(|field| field.line);
                    doubts.push(Diagnostic::content(
                        path,
                        line,
                        format!("`{key}` names an unknown prefab `{prefab}`"),
                    ));
                }
            }
            Loaded::Settings(settings)
        }
        FileKind::Component => {
            let by_engine = |def: &RecordDef| def.file.is_none();
            if name == "id" || defs.components.get(name).is_some_and(by_engine) {
                return Err(engine());
            }
            Loaded::Component(RecordDef::from_ron(name, path, &node()?, "fields").map_err(at)?)
        }
        FileKind::Event => {
            if defs.events.get(name).is_some_and(|def| def.file.is_none()) {
                return Err(engine());
            }
            Loaded::Event(RecordDef::from_ron(name, path, &node()?, "payload").map_err(at)?)
        }
        FileKind::Ask => Loaded::Ask(AskDef::from_ron(name, path, &node()?).map_err(at)?),
        FileKind::Module => Loaded::Module(load_module(name, path, &text()?, files)?),
        FileKind::Behaviour => {
            let (script, def) = Script::load(name, path, &text()?, defs, files, group)?;
            Loaded::Behaviour(Box::new(script), def)
        }
        FileKind::Prefab => {
            let def = PrefabDef::from_ron(name, path, &node()?, &defs.components).map_err(at)?;
            def.root.walk(&mut |node| {
                for behaviour in &node.behaviours {
                    // A behaviour whose file failed to load has its own
                    // report.
                    let known = files.has(FileKind::Behaviour, behaviour)
                        || defs.behaviours.contains_key(behaviour);
                    if !known {
                        doubts.push(Diagnostic::content(
                            path,
                            Some(node.line),
                            format!("unknown behaviour `{behaviour}`"),
                        ));
                    }
                }
            });
            Loaded::Prefab(def)
        }
    };
    Ok((loaded, doubts))
}

impl Loaded {
    /// Whether `defs` already holds exactly this under `name`. A script is
    /// never the same as the one running: it is a new instance.
    pub fn is_held(&self, defs: &Definitions, name: &str) -> bool {
        match self {
            Loaded::Settings(settings) => defs.settings == *settings,
            Loaded::Component(def) => defs.components.get(name) == Some(def),
            Loaded::Event(def) => defs.events.get(name) == Some(def),
            Loaded::Ask(def) => defs.asks.get(name) == Some(def),
            Loaded::Module(def) => defs.modules.get(name) == Some(def),
            Loaded::Behaviour(..) => false,
            Loaded::Prefab(def) => defs.prefabs.get(name) == Some(def),
        }
    }

    /// Put this into `defs` under `name`. Returns the script of a
    /// behaviour.
    pub fn install(self, defs: &mut Definitions, name: &str) -> Option<Script> {
        let name = name.to_string();
        match self {
            Loaded::Settings(settings) => defs.settings = settings,
            Loaded::Component(def) => drop(defs.components.insert(name, def)),
            Loaded::Event(def) => drop(defs.events.insert(name, def)),
            Loaded::Ask(def) => drop(defs.asks.insert(name, def)),
            Loaded::Module(def) => drop(defs.modules.insert(name, def)),
            Loaded::Prefab(def) => drop(defs.prefabs.insert(name, def)),
            Loaded::Behaviour(script, def) => {
                defs.behaviours.insert(name, def);
                return Some(*script);
            }
        }
        None
    }
}

impl World {
    /// Load a game's content: settings, definitions, behaviours and prefabs,
    /// then build the root entity and load the start scene. Call it once, on
    /// a new world. A client loads the content and builds nothing: its
    /// entities are the server's. In a standalone world the local player's
    /// `player_joined` is queued behind the start scene's events.
    ///
    /// A file that cannot be loaded is reported and left out; everything
    /// else still loads, so one bad file does not take the game down.
    /// Returns whether every file loaded cleanly.
    pub fn load_project(&mut self, source: &dyn ContentSource) -> bool {
        self.load_content(source, true)
    }

    /// Load a game's content. With `start`, build the root entity from its
    /// prefab and load the start scene; without, the world holds the bare
    /// root entity and nothing else.
    pub(crate) fn load_content(&mut self, source: &dyn ContentSource, start: bool) -> bool {
        let files = match source.list() {
            Ok(paths) => Files::index(paths),
            Err(problem) => {
                self.diagnostics
                    .push(DiagnosticKind::Content, "", None, problem);
                return false;
            }
        };
        let mut failed: BTreeMap<String, Problems> = BTreeMap::new();
        for (path, why) in &files.rejected {
            let problem = Diagnostic::content(path, None, why.as_str());
            failed.insert(path.clone(), vec![problem]);
        }
        if !files.has(FileKind::Settings, "game") {
            failed.insert("game.ron".to_string(), vec![no_settings()]);
        }
        for kind in LOAD_ORDER {
            for (name, path) in files.of(kind) {
                let problems = match read(source, &files, &self.defs, kind, name, path, &self.group)
                {
                    Ok((loaded, doubts)) => {
                        if let Some(script) = loaded.install(&mut self.defs, name) {
                            self.adopt_exports(name);
                            self.scripts.insert(name.to_string(), RefCell::new(script));
                        }
                        doubts
                    }
                    Err(problems) => problems,
                };
                if !problems.is_empty() {
                    failed.insert(path.to_string(), problems);
                }
            }
        }
        for (file, line, message) in check_prefab_references(&self.defs.prefabs, &files.prefabs()) {
            let problem = Diagnostic::content(&file, Some(line), message);
            failed.entry(file).or_default().push(problem);
        }

        if start {
            self.start_project();
        } else if self.role.is_authority() {
            // Bare world (game tests): local player is present and its
            // `player_joined` is delivered on the first step unless
            // `boot_project` boots the game first.
            for player in self.players().collect::<Vec<_>>() {
                self.announce(crate::defs::PLAYER_JOINED, player);
            }
        }

        self.load_collision_models(source, &[]);
        self.report_failures(&failed, |_| true);
        self.report_cycles(&BTreeSet::new(), &BTreeSet::new());
        let clean = failed.is_empty();
        self.stale = failed;
        self.pending_deletions.clear();
        self.live_blocked_prefabs.clear();
        clean
    }

    /// Boot the configured game on a fresh bare world, as
    /// [`World::load_project`] does: build the `root` prefab onto
    /// [`World::root`], load `start_scene`, and queue their startup events
    /// ahead of initial `player_joined` events.
    ///
    /// Refused if this world is not authoritative, has already been booted,
    /// or is no longer bare (a scene is loaded, entities were created, the
    /// root entity was modified, steps have run, or players/events changed).
    pub fn boot_project(&mut self) -> Result<(), String> {
        if !self.role.is_authority() {
            return Err("a client cannot boot the game: its entities are the server's".to_string());
        }
        if self.booted {
            return Err(
                "boot_game() was already called; call it once on a fresh test world before spawning or loading a scene"
                    .to_string(),
            );
        }
        if let Some(reason) = self.non_bare_reason() {
            return Err(format!(
                "boot_game() must be called on a fresh test world before spawning or loading a scene ({reason})"
            ));
        }
        // Drop the initial bare-world `player_joined` announcement(s) so
        // `start_project` queues them behind `spawned` and `scene_loaded`,
        // matching standalone startup (`load_project`) identically.
        self.state.queue.clear();
        self.start_project();
        Ok(())
    }

    /// Build the configured `root` prefab onto `world.root()`, load
    /// `start_scene`, and queue `player_joined` for initial players behind
    /// their startup events. Shared by [`World::load_project`] and
    /// [`World::boot_project`].
    fn start_project(&mut self) {
        if !self.role.is_authority() {
            return;
        }
        self.booted = true;
        let usable = |prefab: &Option<String>| {
            prefab
                .clone()
                .filter(|prefab| self.defs.prefabs.contains_key(prefab))
        };
        let (root, scene) = (
            usable(&self.defs.settings.root),
            usable(&self.defs.settings.start_scene),
        );
        if let Some(prefab) = root {
            let id = self.state.root;
            self.build_onto(id, &prefab, &Vec::new(), None);
        }
        if let Some(prefab) = scene {
            let _ = self.load_scene(&prefab);
        }
        // The players a world starts with have joined a game that is there
        // to hear it. On a client no player joins: its own is the server's.
        for player in self.players().collect::<Vec<_>>() {
            self.announce(crate::defs::PLAYER_JOINED, player);
        }
    }

    /// Why this world is no longer a fresh bare world suitable for
    /// [`World::boot_project`], or `None` if it is still bare.
    fn non_bare_reason(&self) -> Option<&'static str> {
        if self.state.tick != 0 {
            return Some("the world has already stepped");
        }
        if self.state.scene.is_some()
            || self.state.scene_name.is_some()
            || self.state.pending_scene.is_some()
        {
            return Some("a scene is already loaded");
        }
        if self.state.entities.len() != 1 || self.state.next_id != 2 {
            return Some("entities have already been created");
        }
        let Some(root) = self.state.entities.get(&self.state.root) else {
            return Some("root entity is missing");
        };
        if !root.components.is_empty()
            || !root.behaviours.is_empty()
            || !root.children.is_empty()
            || root.prefab.is_some()
            || root.name.is_some()
            || !root.visible
            || !root.enabled
            || root.persistent
            || root.removing
        {
            return Some("root entity has already been modified");
        }
        let expected_players: Vec<crate::value::PlayerId> = self.local.into_iter().collect();
        if self.state.players.len() != expected_players.len()
            || !expected_players.iter().all(|id| {
                self.state
                    .players
                    .get(id)
                    .is_some_and(|player| player.actions.is_empty())
            })
        {
            return Some("players or input actions have already been modified");
        }
        let expected_queue_len = if self.defs.handled(crate::defs::PLAYER_JOINED, self.role) {
            expected_players.len()
        } else {
            0
        };
        let queue_matches = self.state.queue.len() == expected_queue_len
            && self
                .state
                .queue
                .iter()
                .zip(&expected_players)
                .all(|(event, player)| {
                    event.name == crate::defs::PLAYER_JOINED
                        && event.target == crate::step::Target::Broadcast
                        && event.payload == [crate::value::Value::Int(i64::from(player.0))]
                        && event.link.is_none()
                });
        if !queue_matches {
            return Some("events have already been queued");
        }
        None
    }

    /// Queue the reports in `failed` whose file `wanted` picks, each once.
    pub(crate) fn report_failures(
        &mut self,
        failed: &BTreeMap<String, Problems>,
        wanted: impl Fn(&str) -> bool,
    ) {
        let mut reported = BTreeSet::new();
        for (path, problems) in failed {
            if !wanted(path) {
                continue;
            }
            for problem in problems {
                if reported.insert((&problem.file, problem.line, &problem.message)) {
                    self.diagnostics.report(problem.clone());
                }
            }
        }
    }

    /// Report each cycle in the event wiring that is not in `before`, at
    /// the handler of one of its steps: one in `loaded`, the behaviours
    /// just loaded, where there is one.
    pub(crate) fn report_cycles(
        &mut self,
        before: &BTreeSet<wiring::WiringCycle>,
        loaded: &BTreeSet<String>,
    ) {
        for cycle in wiring::cycles(&self.defs.behaviours).difference(before) {
            let step = cycle
                .steps
                .iter()
                .find(|step| loaded.contains(&step.behaviour))
                .unwrap_or(&cycle.steps[0]);
            let file = self.defs.behaviours.get(&step.behaviour);
            let line = self
                .scripts
                .get(&step.behaviour)
                .and_then(|script| script.borrow().handler_line(&step.event));
            self.diagnostics.push(
                DiagnosticKind::Wiring,
                file.map_or("", |def: &BehaviourDef| def.file.as_str()),
                line,
                cycle.describe(),
            );
        }
    }
}

/// The report for a content directory without a `game.ron`.
pub(crate) fn no_settings() -> Diagnostic {
    Diagnostic::content("game.ron", None, "the content directory has no game.ron")
}
