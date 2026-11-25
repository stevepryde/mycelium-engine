//! Driving an app with no window: the caller supplies frame time, so runs
//! are deterministic.

use std::time::Duration;

use sgl_2d::canvas::Gpu;

use crate::app::{App, ClientConfig, Driver};
use crate::input::Input;
use crate::scene::Scene;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Capture, Error};

/// Runs an [`App`] frame by frame without a window. With a GPU it renders
/// every frame offscreen and can capture it; without one it only steps.
pub struct Headless {
    driver: Driver,
    graphics: Option<(Gpu, Scene)>,
}

impl Headless {
    /// A headless client that renders offscreen on whatever GPU adapter the
    /// host offers. Native only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new(config: &ClientConfig) -> Result<Self, Error> {
        use sgl_2d::canvas::LightingSpace;
        use sgl_2d::canvas::Renderer;

        #[cfg(feature = "render-3d")]
        let gpu = crate::present3d::headless()?;
        #[cfg(not(feature = "render-3d"))]
        let gpu = Gpu::headless().map_err(|e| Error::Gpu(e.to_string()))?;
        let renderer = Renderer::headless(
            &gpu,
            config.canvas.0,
            config.canvas.1,
            config.clear_color,
            LightingSpace::Gamma,
        );
        let scene = Scene::new(&gpu, renderer);
        Ok(Self {
            driver: Driver::new(config),
            graphics: Some((gpu, scene)),
        })
    }

    /// A headless client with no renderer: frames run the hook and the
    /// fixed steps only; [`App::draw`] is not called.
    pub fn without_gpu(config: &ClientConfig) -> Self {
        Self {
            driver: Driver::new(config),
            graphics: None,
        }
    }

    /// Run one frame as if `elapsed` had passed since the last one, and
    /// render it when there is a renderer.
    pub fn advance<A: App + ?Sized>(&mut self, app: &mut A, elapsed: Duration) {
        let graphics = self.graphics.as_mut().map(|(gpu, scene)| (&*gpu, scene));
        self.driver.advance(app, graphics, elapsed);
        if let Some((gpu, scene)) = &mut self.graphics {
            scene.render_offscreen(gpu);
        }
    }

    /// The length of one fixed step: `advance(app, headless.tick())` runs
    /// exactly one step of a running app.
    pub fn tick(&self) -> Duration {
        self.driver.tick_duration()
    }

    pub fn input(&mut self) -> &mut Input {
        &mut self.driver.input
    }

    /// Whether the app has called [`Ctx::quit`](crate::Ctx::quit).
    pub fn quit_requested(&self) -> bool {
        self.driver.quit
    }

    /// Read back the most recently rendered frame.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture(&self) -> Result<Capture, Error> {
        let (gpu, scene) = self
            .graphics
            .as_ref()
            .ok_or_else(|| Error::Gpu("this client has no renderer".to_owned()))?;
        scene.capture(gpu)
    }
}
