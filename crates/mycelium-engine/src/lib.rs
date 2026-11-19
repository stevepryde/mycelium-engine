//! Facade that games depend on: a game's shell calls [`run`] with its
//! content directory, and the engine does the rest. Built for the browser,
//! `run` reads the game bundle beside the page instead.
//!
//! The engine loads the content into a [`World`], opens the client and, each
//! fixed step, advances the world. Each rendered frame it draws the world's
//! drawing components. With the `editor` feature it also connects to the dev
//! host and answers its tools. `README.md` beside this crate has the details.

mod draw;
#[cfg(feature = "editor")]
mod editor;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "wasm32")]
mod web;

use std::sync::Arc;

use mycelium_client::{
    ActionState, App, Bindings, ClientConfig, Color, Ctx, Drawable, Frame, Stepping,
};
use mycelium_core::{ContentSource, Diagnostic, DiagnosticKind, Settings, World};

#[cfg(target_arch = "wasm32")]
pub use web::run;

/// Why a game could not run.
#[derive(Debug)]
pub enum Error {
    /// The game could not be read: no bundle and no content directory, or a
    /// bundle that cannot be read or unpacked.
    Content(String),
    /// The window, the GPU or the renderer failed.
    Client(mycelium_client::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Content(problem) => write!(f, "This game could not be loaded: {problem}"),
            Self::Client(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<mycelium_client::Error> for Error {
    fn from(error: mycelium_client::Error) -> Self {
        Self::Client(error)
    }
}

/// Run the game as a standalone process until its window closes.
///
/// A build without the `editor` feature reads `game.bundle` (the packed
/// content that export writes) when it is beside the executable. Otherwise,
/// and always in an editor build, it reads `content_dir`, relative to the
/// working directory, which under the dev host is the project root (usually
/// `"game"`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run(content_dir: &str) -> Result<(), Error> {
    let label = content_label(content_dir);
    let source = content(content_dir).map_err(Error::Content)?;
    #[allow(unused_mut)]
    let mut game = Game::new(source, label, seed());
    #[cfg(feature = "editor")]
    {
        let link = mycelium_editor::EditorLink::connect("standalone", &game.config.title);
        game.editor.link = link;
    }
    let config = game.config.clone();
    Ok(mycelium_client::run(config, game)?)
}

/// Where [`run`] reads the game from.
#[cfg(not(target_arch = "wasm32"))]
fn content(content_dir: &str) -> Result<Source, String> {
    #[cfg(not(feature = "editor"))]
    {
        let exe = std::env::current_exe()
            .map_err(|error| format!("cannot locate the executable: {error}"))?;
        let beside = exe.parent().unwrap_or(std::path::Path::new("."));
        if let Some(bundle) = bundle_in(beside)? {
            return Ok(Arc::new(bundle));
        }
        if !std::path::Path::new(content_dir).is_dir() {
            return Err(format!(
                "no {} beside {} and no content directory `{content_dir}`",
                mycelium_core::BUNDLE_FILE,
                exe.display()
            ));
        }
    }
    Ok(Arc::new(mycelium_core::DiskSource::new(content_dir)))
}

/// The game bundle in `dir`, if there is one.
#[cfg(all(not(target_arch = "wasm32"), any(test, not(feature = "editor"))))]
fn bundle_in(dir: &std::path::Path) -> Result<Option<mycelium_core::MemorySource>, String> {
    let path = dir.join(mycelium_core::BUNDLE_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => mycelium_core::unpack_bundle(&bytes)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// The content directory as the dev host names files under it: `game/`.
#[cfg(not(target_arch = "wasm32"))]
fn content_label(content_dir: &str) -> String {
    let dir = content_dir.replace('\\', "/");
    let dir = dir.trim_start_matches("./").trim_end_matches('/');
    format!("{dir}/")
}

/// A fresh random stream each run.
#[cfg(not(target_arch = "wasm32"))]
fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}

/// Content as the engine holds it: shared with the thread that runs game
/// tests in editor builds.
pub(crate) type Source = Arc<dyn ContentSource + Send + Sync>;

/// The engine's [`App`]: the world, how it is drawn, and in editor builds
/// the control channel.
pub(crate) struct Game {
    world: World,
    source: Source,
    /// Prefix that turns a content path into a project path: `game/`.
    label: String,
    config: ClientConfig,
    bindings: Bindings,
    /// The canvas background from `game.ron`.
    background: Color,
    drawing: draw::Drawing,
    /// Reports made by the engine itself, waiting for [`Game::flush`].
    reports: Vec<Diagnostic>,
    /// When set (by tests), reports are collected here instead of printed.
    collected: Option<Vec<Diagnostic>>,
    #[cfg(feature = "editor")]
    editor: editor::Editor,
}

impl Game {
    /// Load the content into a new world.
    pub(crate) fn new(source: Source, label: String, seed: u64) -> Self {
        let mut world = World::new(seed);
        world.load_project(source.as_ref());
        // Editor builds keep the trace for `read_trace`.
        #[cfg(feature = "editor")]
        world.set_tracing(true);
        let settings = world.definitions().settings.clone();
        let config = ClientConfig {
            title: title(&settings).to_string(),
            canvas: settings.canvas,
            tick_hz: settings.tick_rate as f32,
            ..ClientConfig::default()
        };
        let mut game = Self {
            world,
            source,
            label,
            config,
            bindings: Bindings::default(),
            background: [0.0, 0.0, 0.0, 1.0],
            drawing: draw::Drawing::default(),
            reports: Vec::new(),
            collected: None,
            #[cfg(feature = "editor")]
            editor: editor::Editor::default(),
        };
        game.present(&settings);
        let [r, g, b, _] = game.background;
        game.config.clear_color = [r, g, b];
        #[cfg(feature = "editor")]
        game.editor.started(&mut game.world, game.source.as_ref());
        game
    }

    /// Take the bindings and background from `settings`, reporting binding
    /// names the client does not know.
    fn present(&mut self, settings: &Settings) {
        let (bindings, unknown) = Bindings::from_names(&settings.actions);
        self.bindings = bindings;
        for message in unknown {
            self.reports.push(Diagnostic {
                kind: DiagnosticKind::Content,
                file: "game.ron".to_string(),
                line: None,
                message,
            });
        }
        // Core accepts only `#rrggbb`, so this parses.
        self.background = draw::parse_color(&settings.background).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    }

    /// Print every report made since the last flush to stderr and, in
    /// editor builds, send it to the dev host.
    fn flush(&mut self) {
        let mut reports = std::mem::take(&mut self.reports);
        reports.extend(self.world.drain_diagnostics());
        for report in reports {
            if let Some(collected) = &mut self.collected {
                #[cfg(feature = "editor")]
                self.editor.remember(self.world.tick(), &report);
                collected.push(report);
                continue;
            }
            let file = if report.file.is_empty() {
                String::new()
            } else {
                let line = report.line.map(|l| format!(":{l}")).unwrap_or_default();
                format!(" {}{}{line}", self.label, report.file)
            };
            // A dev host captures stderr too, so a report it is sent
            // directly would appear twice in its logs.
            #[cfg(feature = "editor")]
            let direct = self.editor.link.is_some();
            #[cfg(not(feature = "editor"))]
            let direct = false;
            if !direct {
                let line = format!("{:?}{file}: {}", report.kind, report.message);
                #[cfg(not(target_arch = "wasm32"))]
                eprintln!("{line}");
                #[cfg(target_arch = "wasm32")]
                web::report(report.kind, &line);
            }
            #[cfg(feature = "editor")]
            self.editor
                .send_report(&self.label, self.world.tick(), report);
        }
    }
}

impl App for Game {
    fn init(&mut self, ctx: &mut Ctx<'_>) {
        ctx.input().set_bindings(self.bindings.clone());
        self.flush();
    }

    fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        #[cfg(feature = "editor")]
        let stepping = self.editor_frame(ctx);
        #[cfg(not(feature = "editor"))]
        let stepping = Stepping::Run;
        self.drawing
            .load_textures(&self.world, self.source.as_ref(), ctx, &mut self.reports);
        self.flush();
        stepping
    }

    fn step(&mut self, actions: &ActionState, _dt: f32) {
        #[cfg(feature = "editor")]
        let started = std::time::Instant::now();
        let declared: Vec<String> = self
            .world
            .definitions()
            .settings
            .actions
            .keys()
            .cloned()
            .collect();
        for name in declared {
            let action = actions.get(&name);
            // The world sends an event when `held` changes; remember who
            // changed it, for the trace.
            // A press and release between two steps is still a press: the
            // world sees it held for this one step and released the next.
            let held = action.held || action.pressed;
            let value = if action.held {
                f64::from(action.value)
            } else if held {
                1.0
            } else {
                0.0
            };
            #[cfg(feature = "editor")]
            if action.pressed || (action.released && !held) {
                self.editor
                    .action_changed(self.world.tick() + 1, &name, held, action.injected);
            }
            self.world.set_action(&name, held, value);
        }
        self.drawing.remember(&self.world);
        self.world.step();
        #[cfg(feature = "editor")]
        self.editor.stepped(started.elapsed());
        self.flush();
    }

    fn draw(&mut self, frame: &mut Frame, alpha: f32) {
        self.drawing
            .draw(&self.world, frame, alpha, &mut self.reports);
        // The background, under everything in view: drawn rather than set
        // as the clear colour so that a reloaded `game.ron` shows at once.
        let view = frame.canvas_size() / frame.camera.zoom;
        let center = frame.camera.center;
        frame.push(f32::MIN, Drawable::rect(center, view, self.background));
        #[cfg(feature = "editor")]
        self.editor.draw_status(frame);
    }
}

/// The window title `settings` asks for.
fn title(settings: &Settings) -> &str {
    if settings.title.is_empty() {
        "Mycelium"
    } else {
        &settings.title
    }
}
