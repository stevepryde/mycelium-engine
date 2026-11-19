//! Facade that games depend on: a game's shell calls [`run`] with its
//! content directory, and the engine does the rest.
//!
//! The engine loads the content into a [`World`], opens the client and, each
//! fixed step, advances the world. Each rendered frame it draws the world's
//! drawing components. With the `editor` feature it also connects to the dev
//! host and answers its tools. `README.md` beside this crate has the details.

// `run` reads content from disk, so it is native only; a browser entry point
// comes with packed bundles. Until then the rest is unused on wasm32.
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

mod draw;
#[cfg(feature = "editor")]
mod editor;
mod seams;
#[cfg(test)]
mod tests;

use mycelium_client::{ActionState, App, Bindings, ClientConfig, Ctx, Frame, Stepping};
use mycelium_core::{ContentSource, Diagnostic, DiagnosticKind, World};

pub use mycelium_client::Error;

/// Run the game whose content is in `content_dir`, as a standalone process,
/// until its window closes. `content_dir` is relative to the working
/// directory, which under the dev host is the project root (usually
/// `"game"`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run(content_dir: &str) -> Result<(), Error> {
    let label = content_label(content_dir);
    let source = mycelium_core::DiskSource::new(content_dir);
    #[allow(unused_mut)]
    let mut game = Game::new(Box::new(source), label, seed());
    #[cfg(feature = "editor")]
    {
        let link = mycelium_editor::EditorLink::connect("standalone", &game.config.title);
        game.editor.link = link;
    }
    let config = game.config.clone();
    mycelium_client::run(config, game)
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

/// The engine's [`App`]: the world, how it is drawn, and in editor builds
/// the control channel.
pub(crate) struct Game {
    world: World,
    source: Box<dyn ContentSource>,
    /// Prefix that turns a content path into a project path: `game/`.
    label: String,
    config: ClientConfig,
    bindings: Bindings,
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
    pub(crate) fn new(source: Box<dyn ContentSource>, label: String, seed: u64) -> Self {
        let mut world = World::new(seed);
        world.load_project(source.as_ref());
        let settings = &world.definitions().settings;
        let presentation = seams::presentation(settings);
        let mut reports = Vec::new();
        let mut report = |message: String| {
            reports.push(Diagnostic {
                kind: DiagnosticKind::Content,
                file: "game.ron".to_string(),
                line: None,
                message,
            });
        };
        let clear_color = match draw::parse_color(&presentation.background) {
            Some([r, g, b, _]) => [r, g, b],
            None => {
                report(format!(
                    "background `{}` is not #rrggbb",
                    presentation.background
                ));
                [0.0; 3]
            }
        };
        let (bindings, unknown) = Bindings::from_names(&presentation.actions);
        unknown.into_iter().for_each(&mut report);
        let config = ClientConfig {
            title: if settings.title.is_empty() {
                "Mycelium".to_string()
            } else {
                settings.title.clone()
            },
            canvas: presentation.canvas,
            tick_hz: settings.tick_rate as f32,
            clear_color,
            ..ClientConfig::default()
        };
        Self {
            world,
            source,
            label,
            config,
            bindings,
            drawing: draw::Drawing::default(),
            reports,
            collected: None,
            #[cfg(feature = "editor")]
            editor: editor::Editor::default(),
        }
    }

    /// Print every report made since the last flush to stderr and, in
    /// editor builds, send it to the dev host.
    fn flush(&mut self) {
        let mut reports = std::mem::take(&mut self.reports);
        reports.extend(self.world.drain_diagnostics());
        for report in reports {
            if let Some(collected) = &mut self.collected {
                collected.push(report);
                continue;
            }
            let file = if report.file.is_empty() {
                String::new()
            } else {
                let line = report.line.map(|l| format!(":{l}")).unwrap_or_default();
                format!(" {}{}{line}", self.label, report.file)
            };
            eprintln!("{:?}{file}: {}", report.kind, report.message);
            #[cfg(feature = "editor")]
            self.editor.send_report(&self.label, report);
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
        seams::feed_actions(&mut self.world, actions);
        self.drawing.remember(&self.world);
        self.world.step();
        #[cfg(feature = "editor")]
        self.editor.stepped(started.elapsed());
        self.flush();
    }

    fn draw(&mut self, frame: &mut Frame, alpha: f32) {
        self.drawing
            .draw(&self.world, frame, alpha, &mut self.reports);
    }
}
