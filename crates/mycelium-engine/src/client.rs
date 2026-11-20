//! The client: the world drawn in a window or on a canvas, driven by the
//! input devices.

use mycelium_client::{
    ActionState, App, Bindings, ClientConfig, Color, Ctx, Drawable, Frame, Stepping,
};
use mycelium_core::{Diagnostic, DiagnosticKind, Role, Settings};

use crate::draw;
use crate::process::{Process, Source};

/// Run the game as a standalone process until its window closes.
///
/// A build without the `editor` feature reads `game.bundle` (the packed
/// content that export writes) when it is beside the executable. Otherwise,
/// and always in an editor build, it reads `content_dir`, relative to the
/// working directory, which under the dev host is the project root (usually
/// `"game"`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run(content_dir: &str) -> Result<(), crate::Error> {
    use crate::process::{content, content_label, seed};

    let label = content_label(content_dir);
    let source = content(content_dir).map_err(crate::Error::Content)?;
    #[allow(unused_mut)]
    let mut game = Game::new(source, label, seed());
    #[cfg(feature = "editor")]
    game.process.connect();
    let config = game.config.clone();
    Ok(mycelium_client::run(config, game)?)
}

/// The engine's [`App`]: the process's world, how it is drawn, and in
/// editor builds the tools that need the window or the input devices.
pub(crate) struct Game {
    pub(crate) process: Process,
    pub(crate) config: ClientConfig,
    pub(crate) bindings: Bindings,
    /// The canvas background from `game.ron`.
    background: Color,
    pub(crate) drawing: draw::Drawing,
    #[cfg(feature = "editor")]
    pub(crate) tools: crate::client_tools::ClientTools,
}

impl Game {
    /// Load the content into a new standalone world.
    pub(crate) fn new(source: Source, label: String, seed: u64) -> Self {
        let process = Process::new(source, label, seed, Role::Standalone);
        let settings = process.world.definitions().settings.clone();
        let config = ClientConfig {
            title: process.title().to_string(),
            canvas: settings.canvas,
            tick_hz: settings.tick_rate as f32,
            ..ClientConfig::default()
        };
        let mut game = Self {
            process,
            config,
            bindings: Bindings::default(),
            background: [0.0, 0.0, 0.0, 1.0],
            drawing: draw::Drawing::default(),
            #[cfg(feature = "editor")]
            tools: crate::client_tools::ClientTools::default(),
        };
        game.present(&settings);
        let [r, g, b, _] = game.background;
        game.config.clear_color = [r, g, b];
        game
    }

    /// Take the bindings and background from `settings`, reporting binding
    /// names the client does not know.
    pub(crate) fn present(&mut self, settings: &Settings) {
        let (bindings, unknown) = Bindings::from_names(&settings.actions);
        self.bindings = bindings;
        for message in unknown {
            self.process.reports.push(Diagnostic {
                kind: DiagnosticKind::Content,
                file: "game.ron".to_string(),
                line: None,
                message,
            });
        }
        // Core accepts only `#rrggbb`, so this parses.
        self.background = draw::parse_color(&settings.background).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    }
}

impl App for Game {
    fn init(&mut self, ctx: &mut Ctx<'_>) {
        ctx.input().set_bindings(self.bindings.clone());
        self.process.flush();
    }

    fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        #[cfg(feature = "editor")]
        let stepping = self.editor_frame(ctx);
        #[cfg(not(feature = "editor"))]
        let stepping = Stepping::Run;
        self.drawing.load_textures(
            &self.process.world,
            self.process.source.as_ref(),
            ctx,
            &mut self.process.reports,
        );
        self.process.flush();
        stepping
    }

    fn step(&mut self, actions: &ActionState, _dt: f32) {
        let world = &mut self.process.world;
        let declared: Vec<String> = world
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
                self.process
                    .tools
                    .action_changed(world.tick() + 1, &name, held, action.injected);
            }
            world.set_action(&name, held, value);
        }
        self.drawing.remember(world);
        self.process.step();
    }

    fn draw(&mut self, frame: &mut Frame, alpha: f32) {
        self.drawing
            .draw(&self.process.world, frame, alpha, &mut self.process.reports);
        // The background, under everything in view: drawn rather than set
        // as the clear colour so that a reloaded `game.ron` shows at once.
        let view = frame.canvas_size() / frame.camera.zoom;
        let center = frame.camera.center;
        frame.push(f32::MIN, Drawable::rect(center, view, self.background));
        #[cfg(feature = "editor")]
        self.draw_status(frame);
    }
}
