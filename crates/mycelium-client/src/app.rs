//! The app trait and the frame loop shared by the window and headless
//! drivers.

use std::time::Duration;

use sgl_2d::canvas::Gpu;
use sgl_core::time::{CatchUp, FixedClock};

use crate::Error;
use crate::draw::Frame;
use crate::input::{ActionState, Input};
use crate::scene::{Scene, TextureId};

/// Most fixed steps one rendered frame runs. Time owed beyond them after a
/// stall is dropped, so the simulation slows instead of spiralling.
const MAX_STEPS_PER_FRAME: u32 = 5;

/// How the client starts.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub title: String,
    /// The logical canvas the game draws on, in pixels. It is letterboxed
    /// into the window at any window size.
    pub canvas: (u32, u32),
    /// Initial window size in logical pixels; the canvas size when `None`.
    pub window_size: Option<(u32, u32)>,
    /// Fixed simulation steps per second.
    pub tick_hz: f32,
    /// Canvas background, sRGB.
    pub clear_color: [f32; 3],
    /// Show the window. A hidden window still renders and captures.
    pub visible: bool,
    pub vsync: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            title: "Mycelium".to_owned(),
            canvas: (960, 540),
            window_size: None,
            tick_hz: 60.0,
            clear_color: [0.0, 0.0, 0.0],
            visible: true,
            vsync: true,
        }
    }
}

/// What the simulation does this frame, chosen by [`App::frame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepping {
    /// Run as many fixed steps as elapsed time calls for.
    Run,
    /// Run no steps. Elapsed time is not accumulated.
    Pause,
    /// Run exactly this many steps now, whatever the elapsed time.
    Steps(u32),
    /// Run up to `steps` steps now, whatever the elapsed time, but stop
    /// once `budget` has passed since the first began, so the frame is
    /// drawn on time. At least one step runs. The app counts the steps
    /// that ran in [`App::step`].
    StepsWithin { steps: u32, budget: Duration },
}

/// A game or tool driven by the client. Per rendered frame the client calls
/// [`frame`](Self::frame), then [`step`](Self::step) zero or more times,
/// then [`draw`](Self::draw).
pub trait App {
    /// Called once, before the first frame, when textures can be loaded.
    fn init(&mut self, _ctx: &mut Ctx<'_>) {}

    /// Called every frame, before any step, whether or not the app steps.
    /// Poll control channels, inject actions, capture or quit here.
    fn frame(&mut self, _ctx: &mut Ctx<'_>) -> Stepping {
        Stepping::Run
    }

    /// One fixed simulation step of `dt` seconds (`1 / tick_hz`) with the
    /// input sampled for this step.
    fn step(&mut self, actions: &ActionState, dt: f32);

    /// Describe this frame. `alpha` in `0..=1` is how far time has moved
    /// from the previous step's state towards the latest one: draw
    /// `lerp(previous, latest, alpha)`. Paused and manually stepped frames
    /// draw with alpha 1. Not called when the client has no renderer.
    fn draw(&mut self, frame: &mut Frame, alpha: f32);

    /// Called once when a native run ends: the window closed, the app quit,
    /// or the system is ending the process. macOS's Quit (Cmd+Q) ends the
    /// process without returning from `run`, so the app is never dropped:
    /// close here what a peer waits on, such as a network connection.
    fn exit(&mut self) {}

    /// Called once in a browser when the client cannot start or go on (no
    /// WebGPU, no canvas), before the page shows it in place of the game.
    /// Natively [`run`](crate::run) returns the error instead.
    #[cfg(target_arch = "wasm32")]
    fn failed(&mut self, _error: &Error) {}
}

/// What an app can do from [`App::init`] and [`App::frame`].
pub struct Ctx<'a> {
    graphics: Option<(&'a Gpu, &'a mut Scene)>,
    input: &'a mut Input,
    quit: &'a mut bool,
    title: &'a mut Option<String>,
    /// The window's renderer, for a capture that outlives the frame.
    #[cfg(target_arch = "wasm32")]
    shared: Option<&'a crate::window::ReadyGraphics>,
}

impl Ctx<'_> {
    /// The input: replace bindings, inject action presses and releases.
    pub fn input(&mut self) -> &mut Input {
        self.input
    }

    /// Create a texture from encoded image bytes (PNG).
    pub fn load_texture(&mut self, bytes: &[u8]) -> Result<TextureId, Error> {
        let (gpu, scene) = self.graphics()?;
        scene.load_texture(gpu, bytes)
    }

    /// Decode and upload a shared static GLB. Retrieve its result with `model_updates`.
    #[cfg(feature = "render-3d")]
    pub fn load_model(&mut self, path: &str, bytes: Vec<u8>) -> Result<(), Error> {
        let (gpu, scene) = self.graphics()?;
        let world = scene.world3d(gpu);
        world
            .models
            .load(&mut world.scene, &gpu.device, &gpu.queue, path, bytes);
        Ok(())
    }

    /// Call from each [`App::frame`] to install completed browser decodes and
    /// collect load and replacement results by game-relative path.
    #[cfg(feature = "render-3d")]
    pub fn model_updates(&mut self) -> Vec<(String, Result<(), String>)> {
        self.graphics()
            .map(|(gpu, scene)| scene.model_updates(gpu))
            .unwrap_or_default()
    }

    /// The rig of the model loaded at `path`: its nodes, joints and clips.
    /// Empty for a model that does not deform.
    #[cfg(feature = "render-3d")]
    pub fn model_rig(&mut self, path: &str) -> Option<std::sync::Arc<sgl_3d::deformation::Rig>> {
        let (_, scene) = self.graphics().ok()?;
        scene.loaded_world3d()?.models.rig(path)
    }

    /// Stop an outstanding model decode. Its last successful upload stays available.
    #[cfg(feature = "render-3d")]
    pub fn cancel_model_load(&mut self, path: &str) {
        if let Ok((_, scene)) = self.graphics()
            && let Some(world) = scene.loaded_world3d()
        {
            world.models.cancel(path);
        }
    }

    /// Stop loading this path and release its model after its last instance is removed.
    #[cfg(feature = "render-3d")]
    pub fn unload_model(&mut self, path: &str) {
        if let Ok((_, scene)) = self.graphics()
            && let Some(world) = scene.loaded_world3d()
        {
            world.models.unload(path);
        }
    }

    /// Recoverable 3D placement and resource failures from the last draws.
    #[cfg(feature = "render-3d")]
    pub fn scene_errors(&mut self) -> Vec<String> {
        self.graphics()
            .ok()
            .and_then(|(_, scene)| scene.loaded_world3d())
            .map(|world| std::mem::take(&mut world.reports))
            .unwrap_or_default()
    }

    /// A texture's size in pixels.
    pub fn texture_size(&self, texture: TextureId) -> Option<(u32, u32)> {
        self.graphics
            .as_ref()
            .and_then(|(_, scene)| scene.texture_size(texture))
    }

    /// The logical canvas size, or `None` without a renderer.
    pub fn canvas(&self) -> Option<(u32, u32)> {
        self.graphics.as_ref().map(|(_, scene)| scene.canvas())
    }

    /// Read back the most recently rendered frame from the canvas render
    /// target (not the screen), so it works with the window hidden or
    /// covered. Called from [`App::frame`] it returns the previous frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture(&mut self) -> Result<crate::Capture, Error> {
        let (gpu, scene) = self.graphics()?;
        scene.capture(gpu)
    }

    /// Read a rendered frame back from the canvas render target in a
    /// browser, where a readback cannot block. The future starts work when
    /// first polled, which must be after [`App::frame`] returns (spawn it),
    /// and reads the frame most recently rendered by then: the frame it was
    /// asked for in, when spawned from `App::frame`. Until it resolves the
    /// client runs no frames; the time is made up in later steps like any
    /// other stall.
    #[cfg(target_arch = "wasm32")]
    pub fn capture_async(
        &self,
    ) -> impl Future<Output = Result<crate::Capture, Error>> + 'static + use<> {
        let shared = self.shared.cloned();
        async move {
            match shared {
                Some(ready) => crate::window::capture(ready).await,
                None => Err(Error::Gpu("this client has no renderer".to_owned())),
            }
        }
    }

    /// End the run after this frame.
    pub fn quit(&mut self) {
        *self.quit = true;
    }

    /// Rename the window. Headless clients ignore it.
    pub fn set_title(&mut self, title: &str) {
        *self.title = Some(title.to_owned());
    }

    fn graphics(&mut self) -> Result<(&Gpu, &mut Scene), Error> {
        self.graphics
            .as_mut()
            .map(|(gpu, scene)| (*gpu, &mut **scene))
            .ok_or_else(|| Error::Gpu("this client has no renderer".to_owned()))
    }
}

/// The per-frame sequence: hook, fixed steps, draw.
pub(crate) struct Driver {
    clock: FixedClock,
    pub(crate) input: Input,
    frame: Frame,
    started: bool,
    pub(crate) quit: bool,
    /// A new window title asked for by the app, not yet applied.
    pub(crate) title: Option<String>,
    /// The window's renderer, set by the windowed driver.
    #[cfg(target_arch = "wasm32")]
    pub(crate) shared: Option<crate::window::ReadyGraphics>,
}

impl Driver {
    pub(crate) fn new(config: &ClientConfig) -> Self {
        Self {
            clock: FixedClock::with_catch_up(
                config.tick_hz,
                CatchUp {
                    max_steps_per_frame: MAX_STEPS_PER_FRAME,
                    max_debt_steps: 0,
                },
            ),
            input: Input::default(),
            frame: Frame::new(config.canvas),
            started: false,
            quit: false,
            title: None,
            #[cfg(target_arch = "wasm32")]
            shared: None,
        }
    }

    pub(crate) fn tick_duration(&self) -> Duration {
        self.clock.fixed_step()
    }

    /// Run one frame of `app` and, with a renderer, prepare its draw list.
    pub(crate) fn advance<A: App + ?Sized>(
        &mut self,
        app: &mut A,
        mut graphics: Option<(&Gpu, &mut Scene)>,
        elapsed: Duration,
    ) {
        let stepping = {
            let mut ctx = Ctx {
                graphics: graphics.as_mut().map(|(gpu, scene)| (*gpu, &mut **scene)),
                input: &mut self.input,
                quit: &mut self.quit,
                title: &mut self.title,
                #[cfg(target_arch = "wasm32")]
                shared: self.shared.as_ref(),
            };
            if !self.started {
                self.started = true;
                app.init(&mut ctx);
            }
            app.frame(&mut ctx)
        };
        let dt = self.clock.fixed_dt();
        let (alpha, frame_dt) = match stepping {
            Stepping::Run => {
                self.clock.begin_frame(elapsed);
                while self.clock.step() {
                    app.step(self.input.step(), dt);
                }
                self.clock.finish();
                (
                    self.clock.alpha,
                    elapsed.saturating_sub(self.clock.dropped_dt).as_secs_f32(),
                )
            }
            Stepping::Pause => (1.0, 0.0),
            Stepping::Steps(n) => {
                for _ in 0..n {
                    app.step(self.input.step(), dt);
                }
                (1.0, n as f32 * dt)
            }
            Stepping::StepsWithin { steps, budget } => {
                let started = web_time::Instant::now();
                let mut ran = 0u32;
                for _ in 0..steps {
                    app.step(self.input.step(), dt);
                    ran += 1;
                    if started.elapsed() >= budget {
                        break;
                    }
                }
                (1.0, ran as f32 * dt)
            }
        };
        if let Some((gpu, scene)) = graphics {
            self.frame.reset();
            #[cfg(feature = "render-3d")]
            {
                self.frame.scene3d.dt = frame_dt;
            }
            #[cfg(not(feature = "render-3d"))]
            let _ = frame_dt;
            app.draw(&mut self.frame, alpha);
            scene.prepare(gpu, &self.frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Binding, Bindings};
    use winit::keyboard::KeyCode;

    /// Records what the driver asked of it.
    struct Probe {
        stepping: Stepping,
        frames: u32,
        steps: Vec<bool>,
        /// How long each step takes.
        step_time: Duration,
    }

    impl App for Probe {
        fn init(&mut self, ctx: &mut Ctx<'_>) {
            ctx.input()
                .set_bindings(Bindings::default().bind("go", Binding::Key(KeyCode::Space)));
        }
        fn frame(&mut self, _ctx: &mut Ctx<'_>) -> Stepping {
            self.frames += 1;
            self.stepping
        }
        fn step(&mut self, actions: &ActionState, _dt: f32) {
            self.steps.push(actions.pressed("go"));
            std::thread::sleep(self.step_time);
        }
        fn draw(&mut self, _frame: &mut Frame, _alpha: f32) {}
    }

    #[test]
    fn steps_follow_elapsed_time_and_the_hook_runs_while_paused() {
        let config = ClientConfig {
            tick_hz: 10.0,
            ..ClientConfig::default()
        };
        let mut driver = Driver::new(&config);
        let mut app = Probe {
            stepping: Stepping::Run,
            frames: 0,
            steps: Vec::new(),
            step_time: Duration::ZERO,
        };
        // 0.35 s at 10 Hz is three steps; the press lands in the first only.
        driver.input.key(KeyCode::Space, true);
        driver.advance(&mut app, None, Duration::from_millis(350));
        assert_eq!(app.steps, [true, false, false]);
        assert!((driver.clock.alpha - 0.5).abs() < 1e-3);

        app.stepping = Stepping::Pause;
        for _ in 0..3 {
            driver.advance(&mut app, None, Duration::from_secs(1));
        }
        assert_eq!(app.frames, 4, "the hook runs every frame");
        assert_eq!(app.steps.len(), 3, "a paused app does not step");

        app.stepping = Stepping::Steps(2);
        driver.advance(&mut app, None, Duration::ZERO);
        assert_eq!(app.steps.len(), 5, "single-stepping ignores elapsed time");

        // Paused time was not banked: resuming runs only the new frame's
        // step (plus the 0.05 s left over from the first frame).
        app.stepping = Stepping::Run;
        driver.advance(&mut app, None, Duration::from_millis(60));
        assert_eq!(app.steps.len(), 6);
    }

    #[test]
    fn budgeted_steps_spread_over_frames_and_none_are_lost() {
        let mut driver = Driver::new(&ClientConfig::default());
        let mut app = Probe {
            stepping: Stepping::Pause,
            frames: 0,
            steps: Vec::new(),
            step_time: Duration::from_millis(2),
        };
        let budget = Duration::from_millis(5);
        let mut frames = 0;
        while app.steps.len() < 40 {
            let before = app.steps.len();
            app.stepping = Stepping::StepsWithin {
                steps: 40 - before as u32,
                budget,
            };
            driver.advance(&mut app, None, Duration::ZERO);
            let ran = app.steps.len() - before;
            // Each step takes at least 2 ms, so the third crosses 5 ms.
            assert!((1..=3).contains(&ran), "{ran} steps in one frame");
            frames += 1;
        }
        assert_eq!(app.steps.len(), 40);
        assert!(frames >= 14, "spread over {frames} frames");
    }
}
