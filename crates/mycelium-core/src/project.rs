//! Loading a game from its content directory.

use std::collections::{BTreeMap, BTreeSet};

use crate::defs::{
    FileKind, PrefabDef, REMOVED, RecordDef, SCENE_LOADED, SPAWNED, Settings, TICK, TRANSFORM,
    check_name, check_prefab_references,
};
use crate::diagnostics::DiagnosticKind;
use crate::ron::{self, Node};
use crate::script::Script;
use crate::source::ContentSource;
use crate::world::World;

impl World {
    /// Load a game's content: settings, definitions, behaviours and prefabs,
    /// then build the root entity and load the start scene. Call it once, on
    /// a new world.
    ///
    /// A file that cannot be loaded is reported and left out; everything
    /// else still loads, so one bad file does not take the game down.
    /// Returns whether every file loaded cleanly.
    pub fn load_project(&mut self, source: &dyn ContentSource) -> bool {
        let mut loader = Loader {
            world: self,
            source,
            clean: true,
        };
        loader.load();
        loader.clean
    }
}

struct Loader<'a> {
    world: &'a mut World,
    source: &'a dyn ContentSource,
    clean: bool,
}

impl Loader<'_> {
    fn fail(&mut self, file: &str, line: Option<u32>, message: impl Into<String>) {
        self.clean = false;
        self.world
            .diagnostics
            .push(DiagnosticKind::Content, file, line, message);
    }

    fn fail_at(&mut self, file: &str, error: ron::Error) {
        self.fail(file, Some(error.line), error.message);
    }

    fn text(&mut self, file: &str) -> Option<String> {
        let bytes = match self.source.read(file) {
            Ok(bytes) => bytes,
            Err(problem) => {
                self.fail(file, None, problem);
                return None;
            }
        };
        match String::from_utf8(bytes) {
            Ok(text) => Some(text),
            Err(_) => {
                self.fail(file, None, "the file is not UTF-8 text");
                None
            }
        }
    }

    fn ron(&mut self, file: &str) -> Option<Node> {
        let text = self.text(file)?;
        match ron::parse(&text) {
            Ok(node) => Some(node),
            Err(error) => {
                self.fail_at(file, error);
                None
            }
        }
    }

    fn load(&mut self) {
        let mut paths = match self.source.list() {
            Ok(paths) => paths,
            Err(problem) => {
                self.fail("", None, problem);
                return;
            }
        };
        paths.sort();
        let files = self.classify(&paths);
        let of = |kind: FileKind| {
            files
                .iter()
                .filter(move |(_, file_kind, _)| *file_kind == kind)
                .map(|(name, _, path)| (name.as_str(), path.as_str()))
        };

        let settings = match of(FileKind::Settings).next() {
            Some((_, path)) => self.ron(path),
            None => {
                self.fail("game.ron", None, "the content directory has no game.ron");
                None
            }
        };
        if let Some(node) = &settings {
            match Settings::from_ron(node) {
                Ok(settings) => self.world.defs.settings = settings,
                Err(error) => self.fail_at("game.ron", error),
            }
        }

        for (name, path) in of(FileKind::Component) {
            if name == TRANSFORM || name == "id" {
                self.fail(path, None, format!("`{name}` is declared by the engine"));
            } else if let Some(node) = self.ron(path) {
                match RecordDef::from_ron(name, path, &node, "fields") {
                    Ok(def) => {
                        self.world.defs.components.insert(name.to_string(), def);
                    }
                    Err(error) => self.fail_at(path, error),
                }
            }
        }

        for (name, path) in of(FileKind::Event) {
            if [TICK, SPAWNED, REMOVED, SCENE_LOADED].contains(&name) {
                self.fail(path, None, format!("`{name}` is declared by the engine"));
            } else if let Some(node) = self.ron(path) {
                match RecordDef::from_ron(name, path, &node, "payload") {
                    Ok(def) => {
                        self.world.defs.events.insert(name.to_string(), def);
                    }
                    Err(error) => self.fail_at(path, error),
                }
            }
        }

        for (name, path) in of(FileKind::Behaviour) {
            let Some(text) = self.text(path) else {
                continue;
            };
            match Script::load(name, path, &text, &self.world.defs) {
                Ok((script, def)) => {
                    self.world.scripts.insert(name.to_string(), script);
                    self.world.defs.behaviours.insert(name.to_string(), def);
                }
                Err(problems) => {
                    for (line, message) in problems {
                        self.fail(path, line, message);
                    }
                }
            }
        }

        let behaviour_files: BTreeSet<&str> =
            of(FileKind::Behaviour).map(|(name, _)| name).collect();
        for (name, path) in of(FileKind::Prefab) {
            let Some(node) = self.ron(path) else {
                continue;
            };
            match PrefabDef::from_ron(name, path, &node, &self.world.defs.components) {
                Ok(def) => {
                    let mut unknown = Vec::new();
                    def.root.walk(&mut |node| {
                        for behaviour in &node.behaviours {
                            if !behaviour_files.contains(behaviour.as_str()) {
                                unknown
                                    .push((node.line, format!("unknown behaviour `{behaviour}`")));
                            }
                        }
                    });
                    for (line, message) in unknown {
                        self.fail(path, Some(line), message);
                    }
                    self.world.defs.prefabs.insert(name.to_string(), def);
                }
                Err(error) => self.fail_at(path, error),
            }
        }
        let prefab_files: BTreeSet<String> = of(FileKind::Prefab)
            .map(|(name, _)| name.to_string())
            .collect();
        for (file, line, message) in
            check_prefab_references(&self.world.defs.prefabs, &prefab_files)
        {
            self.fail(&file, Some(line), message);
        }

        let root = self.start_prefab(settings.as_ref(), "root", &prefab_files);
        if let Some(prefab) = root {
            let id = self.world.state.root;
            self.world.build_onto(id, &prefab, &Vec::new(), None);
        }
        let scene = self.start_prefab(settings.as_ref(), "start_scene", &prefab_files);
        if let Some(prefab) = scene {
            let _ = self.world.load_scene(&prefab);
        }
    }

    /// The prefab `game.ron` names under `key`, if it can be used.
    fn start_prefab(
        &mut self,
        settings: Option<&Node>,
        key: &str,
        prefab_files: &BTreeSet<String>,
    ) -> Option<String> {
        let defs = &self.world.defs;
        let name = match key {
            "root" => defs.settings.root.clone()?,
            _ => defs.settings.start_scene.clone()?,
        };
        if defs.prefabs.contains_key(&name) {
            return Some(name);
        }
        // A prefab file that failed to load has already been reported.
        if !prefab_files.contains(&name) {
            let line = settings
                .and_then(|node| node.as_fields().ok())
                .and_then(|fields| fields.iter().find(|field| field.name == key))
                .map(|field| field.line);
            self.fail(
                "game.ron",
                line,
                format!("`{key}` names an unknown prefab `{name}`"),
            );
        }
        None
    }

    /// Decide what each file is from its name. Returns (definition name,
    /// kind, path) for every file to load, reporting names that cannot be
    /// used.
    fn classify(&mut self, paths: &[String]) -> Vec<(String, FileKind, String)> {
        let mut files = Vec::new();
        let mut seen: BTreeMap<(FileKind, &str), &str> = BTreeMap::new();
        for path in paths {
            let Some((kind, name)) = FileKind::of(path) else {
                if path.ends_with(".ron") || path.ends_with(".nybl") {
                    self.fail(
                        path,
                        None,
                        "the file name does not say what this is; expected game.ron, <name>.component.ron, <name>.event.ron, <name>.ask.ron, <name>.prefab.ron, <name>.behaviour.nybl or <name>.module.nybl",
                    );
                }
                continue;
            };
            if let Err(problem) = check_name(name) {
                self.fail(path, None, problem);
                continue;
            }
            if let Some(first) = seen.get(&(kind, name)) {
                self.fail(
                    path,
                    None,
                    format!("`{name}` is already defined by {first}; names are unique across the whole game"),
                );
                continue;
            }
            seen.insert((kind, name), path);
            files.push((name.to_string(), kind, path.clone()));
        }
        files
    }
}
