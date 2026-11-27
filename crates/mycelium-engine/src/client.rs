//! The client: the world drawn in a window or on a canvas, driven by the
//! input devices. Standalone the world is its own; connected to a server it
//! is a copy of the server's, and the input goes there.

use mycelium_client::{
    ActionState, App, Bindings, ClientConfig, Color, Ctx, Drawable, Frame, Stepping,
};
use mycelium_core::{Diagnostic, DiagnosticKind, Role, Settings, Value, World};

use crate::audio::AudioPlayer;
use crate::draw;
use crate::process::{Process, Source};
use crate::remote::{Arrived, Remote};

pub(crate) type Observer = Box<dyn FnMut(&mut World)>;

/// Run the client as with [`crate::run`], calling `observer` after every
/// completed standalone step, including steps requested by the editor.
/// The observer runs on the game thread before drawing. Its writes are
/// visible to the next step. A client connected to a server skips it.
pub fn run_with_observer(
    content_dir: &str,
    observer: impl FnMut(&mut World) + 'static,
) -> Result<(), crate::Error> {
    #[cfg(target_arch = "wasm32")]
    use crate::web::launch;
    launch(content_dir, Some(Box::new(observer)))
}

/// Run the game until its window closes: as a client of the server that
/// `--connect <host[:port]>` names, and standalone without it. Any other
/// argument is ignored: a launcher may add its own.
///
/// A build without the `editor` feature reads `game.bundle` (the packed
/// content that export writes) when it is beside the executable, or from
/// `Contents/Resources/game.bundle` inside a macOS `.app` bundle. Otherwise,
/// and always in an editor build, it reads `content_dir`, relative to the
/// working directory, which under the dev host is the project root (usually
/// `"game"`).
#[cfg(not(target_arch = "wasm32"))]
pub fn run(content_dir: &str) -> Result<(), crate::Error> {
    launch(content_dir, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn launch(content_dir: &str, observer: Option<Observer>) -> Result<(), crate::Error> {
    use crate::process::{content, content_label, seed};

    let server = server(std::env::args().skip(1)).map_err(crate::Error::Arguments)?;
    let label = content_label(content_dir);
    let source = content(content_dir).map_err(crate::Error::Content)?;
    #[allow(unused_mut)]
    let mut game = Game::new(source, label, seed(), server.as_deref());
    #[cfg(feature = "editor")]
    game.process.connect();
    game.play(observer)
}

/// The server the arguments name: `--connect <host[:port]>`, or none.
/// Arguments that are not this one are not the game's to refuse.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn server(mut args: impl Iterator<Item = String>) -> Result<Option<String>, String> {
    let mut server = None;
    while let Some(arg) = args.next() {
        if arg != "--connect" {
            continue;
        }
        let address = args
            .next()
            .ok_or("`--connect` needs a server's address after it: `--connect <host[:port]>`")?;
        server = Some(address);
    }
    Ok(server)
}

/// The engine's [`App`]: the process's world, how it is drawn, in the
/// client role its session with the server, and in editor builds the tools
/// that need the window or the input devices.
pub(crate) struct Game {
    pub(crate) process: Process,
    pub(crate) config: ClientConfig,
    pub(crate) bindings: Bindings,
    /// The canvas background from `game.ron`.
    background: Color,
    pub(crate) drawing: draw::Drawing,
    pub(crate) audio: AudioPlayer,
    /// The interpolated camera that drew what the player is pointing at.
    #[cfg(feature = "render-3d")]
    drawn_camera: Option<mycelium_client::Camera3d>,
    /// The session with the server, when this process is a client.
    pub(crate) remote: Option<Remote>,
    /// Installed by the game shell only for standalone play.
    pub(crate) observer: Option<Observer>,
    #[cfg(feature = "editor")]
    pub(crate) tools: crate::client_tools::ClientTools,
}

impl Game {
    /// Load the content into a new world: a client's, of the server at
    /// `server`, or a standalone one.
    pub(crate) fn new(source: Source, label: String, seed: u64, server: Option<&str>) -> Self {
        let role = match server {
            Some(_) => Role::Client,
            None => Role::Standalone,
        };
        let mut process = Process::new(source, label, seed, role);
        let settings = process.world.definitions().settings.clone();
        let remote =
            server.map(|address| Remote::new(address, process.content_hash(), settings.tick_rate));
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
            audio: AudioPlayer::headless(),
            #[cfg(feature = "render-3d")]
            drawn_camera: None,
            remote,
            observer: None,
            #[cfg(feature = "editor")]
            tools: crate::client_tools::ClientTools::default(),
        };
        game.present(&settings);
        let [r, g, b, _] = game.background;
        game.config.clear_color = [r, g, b];
        game
    }

    pub(crate) fn play(mut self, observer: Option<Observer>) -> Result<(), crate::Error> {
        self.set_observer(observer);
        Ok(mycelium_client::run(self.config.clone(), self)?)
    }

    pub(crate) fn set_observer(&mut self, observer: Option<Observer>) {
        if self.remote.is_none() {
            self.observer = observer;
        }
    }

    fn sample_pointer(&mut self, actions: &ActionState) {
        let world = &mut self.process.world;
        let entities: Vec<_> = world.entities_with(&["pointer"]).collect();
        if entities.is_empty() {
            return;
        }
        let position = actions.pointer();
        #[cfg(feature = "render-3d")]
        let ray = position
            .and_then(|p| self.drawn_camera?.ray(p, self.config.canvas))
            .map(|(origin, direction)| {
                let value =
                    |v: mycelium_client::Vec3| Value::Vec3(v.x.into(), v.y.into(), v.z.into());
                (value(origin), value(direction))
            });
        #[cfg(not(feature = "render-3d"))]
        let ray = None;
        let (origin, direction) = ray.unwrap_or((Value::Vec3(0., 0., 0.), Value::Vec3(0., 0., 0.)));
        let point = position.unwrap_or_default();
        let press = actions.pointer_press().unwrap_or_default();
        let motion = actions.pointer_motion();
        let fields = [
            ("focused", Value::Bool(actions.focused())),
            ("captured", Value::Bool(actions.pointer_captured())),
            ("motion", Value::Vec2(motion.x.into(), motion.y.into())),
            ("inside", Value::Bool(position.is_some())),
            ("position", Value::Vec2(point.x.into(), point.y.into())),
            (
                "press_inside",
                Value::Bool(actions.pointer_press().is_some()),
            ),
            (
                "press_position",
                Value::Vec2(press.x.into(), press.y.into()),
            ),
            ("ray_origin", origin),
            ("ray_direction", direction),
        ];
        for id in entities {
            for (field, value) in &fields {
                world
                    .set_field(id, "pointer", field, value.clone())
                    .expect("local built-in pointer field");
            }
        }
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

    #[cfg(feature = "render-3d")]
    pub(crate) fn load_models(&mut self, ctx: &mut Ctx<'_>) {
        let updates =
            self.drawing
                .models
                .load(&self.process.world, self.process.source.as_ref(), ctx);
        for (path, result) in updates {
            #[cfg(feature = "editor")]
            self.process.tools.model_result(&path, &result);
            if let Err(message) = result {
                self.process.reports.push(Diagnostic {
                    kind: DiagnosticKind::Content,
                    file: path,
                    line: None,
                    message,
                });
            }
        }
    }

    /// In the client role, before the world steps: take what the server
    /// sent, and report a change in where the session stands.
    fn receive(&mut self) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        let world = &mut self.process.world;
        // Where things are drawn now is where they move on from.
        let shown = self.drawing.shown(world, remote.blend());
        let arrived = remote.receive(world);
        match arrived {
            Arrived::Nothing => {}
            Arrived::Step => self.drawing.start_from(shown),
            Arrived::Jump => self.drawing.start_from(Default::default()),
        }
        if !matches!(arrived, Arrived::Nothing) || self.process.world.has_sound_cues() {
            self.audio
                .sync(&mut self.process.world, self.process.source.as_ref());
        }
        if let Some(line) = remote.changed() {
            #[cfg(feature = "editor")]
            {
                self.process.tools.connection = Some(line.clone());
            }
            self.process.reports.push(Diagnostic {
                kind: DiagnosticKind::Log,
                file: String::new(),
                line: None,
                message: line,
            });
        }
    }
}

impl App for Game {
    fn init(&mut self, ctx: &mut Ctx<'_>) {
        ctx.input().set_bindings(self.bindings.clone());
        #[cfg(not(test))]
        {
            self.audio = AudioPlayer::open();
        }
        self.process.flush();
    }

    fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        self.receive();
        #[cfg(feature = "editor")]
        let stepping = self.editor_frame(ctx);
        #[cfg(not(feature = "editor"))]
        let stepping = Stepping::Run;
        let world = &self.process.world;
        let capture = !matches!(stepping, Stepping::Pause)
            && world.entities_with(&["pointer"]).any(|id| {
                matches!(
                    world.field(id, "pointer", "capture"),
                    Some(Value::Bool(true))
                )
            });
        ctx.input().capture_pointer(capture);
        self.drawing.load_textures(
            &self.process.world,
            self.process.source.as_ref(),
            ctx,
            &mut self.process.reports,
        );
        #[cfg(feature = "render-3d")]
        {
            self.load_models(ctx);
            self.process
                .reports
                .extend(ctx.scene_errors().into_iter().map(|message| Diagnostic {
                    kind: DiagnosticKind::Content,
                    file: String::new(),
                    line: None,
                    message,
                }));
        }
        #[cfg(all(feature = "editor", target_arch = "wasm32"))]
        self.capture(ctx);
        self.process.flush();
        stepping
    }

    fn step(&mut self, actions: &ActionState, _dt: f32) {
        self.sample_pointer(actions);
        let world = &mut self.process.world;
        let declared: Vec<String> = world
            .definitions()
            .settings
            .actions
            .keys()
            .cloned()
            .collect();
        let mut given = Vec::with_capacity(declared.len());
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
                self.process.tools.action_changed(
                    world.tick().saturating_add(1),
                    &name,
                    held,
                    action.injected,
                );
            }
            world.set_action(&name, held, value);
            given.push((name, held, value));
        }
        match &mut self.remote {
            // The server is told what this world was: its step decides.
            Some(remote) => remote.input(
                given
                    .iter()
                    .map(|(name, held, value)| (name.as_str(), *held, *value)),
            ),
            // Nothing moves in a client's own step: see `receive`.
            None => self.drawing.remember(world),
        }
        self.process.step();
        if let Some(observer) = &mut self.observer {
            observer(&mut self.process.world);
        }
        let real_gesture = actions.pointer_press().is_some()
            || actions
                .iter()
                .any(|(_, a)| !a.injected && (a.pressed || a.held));
        if real_gesture {
            self.audio.resume();
        }
        self.audio
            .sync(&mut self.process.world, self.process.source.as_ref());
    }

    fn draw(&mut self, frame: &mut Frame, alpha: f32) {
        let alpha = self.remote.as_ref().map_or(alpha, Remote::blend);
        self.drawing
            .draw(&self.process.world, frame, alpha, &mut self.process.reports);
        #[cfg(feature = "render-3d")]
        {
            let [r, g, b, _] = self.background;
            frame.scene3d.background = [r, g, b];
            self.drawn_camera = frame.scene3d.camera;
        }
        // The background, under everything in view: drawn rather than set
        // as the clear colour so that a reloaded `game.ron` shows at once.
        let view = frame.canvas_size() / frame.camera.zoom;
        let center = frame.camera.center;
        frame.push(
            f32::MIN,
            Drawable::Rect {
                center,
                size: view,
                rotation: frame.camera.rotation,
                color: self.background,
            },
        );
        if let Some(message) = self.remote.as_ref().and_then(Remote::message) {
            draw::message(frame, &message);
        }
        #[cfg(feature = "editor")]
        self.draw_status(frame);
    }

    /// Ending the session tells the server this player has gone, at once
    /// rather than after its timeout, even when the process then ends
    /// without dropping the game.
    fn exit(&mut self) {
        self.remote = None;
        self.audio = AudioPlayer::headless();
    }

    /// A page tells its dev host why it cannot run the game, which the page
    /// itself shows: the host sees no console.
    #[cfg(all(target_arch = "wasm32", feature = "editor"))]
    fn failed(&mut self, error: &mycelium_client::Error) {
        mycelium_editor::fail(&format!("this page cannot run the game: {error}"));
    }
}
