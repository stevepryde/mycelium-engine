//! The windowed driver: winit window, sgl-2d renderer, input translation.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use sgl_2d::canvas::{Context, Renderer};
use sgl_input::{EventType, GamepadId, Gamepads};
use web_time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

use crate::Error;
use crate::app::{App, ClientConfig, Driver};
use crate::scene::Scene;

struct Graphics {
    context: Context,
    scene: Scene,
}

/// Filled once the GPU is up (asynchronously in a browser).
type ReadyGraphics = Rc<RefCell<Option<Result<Graphics, Error>>>>;

struct Runner<A> {
    config: ClientConfig,
    app: A,
    driver: Driver,
    window: Option<Arc<Window>>,
    graphics: ReadyGraphics,
    pads: Option<Gamepads>,
    pad_ids: BTreeMap<GamepadId, u32>,
    next_pad: u32,
    last_frame: Option<Instant>,
    focused: bool,
    occluded: bool,
    error: Option<Error>,
}

/// Open a window and run `app` until it quits or the window closes.
///
/// Natively this blocks. In a browser it starts the app on the page and
/// returns at once; the canvas is appended to the document body.
pub fn run<A: App + 'static>(config: ClientConfig, app: A) -> Result<(), Error> {
    let event_loop = EventLoop::new().map_err(|e| Error::Platform(e.to_string()))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let runner = Runner {
        driver: Driver::new(&config),
        config,
        app,
        window: None,
        graphics: Rc::default(),
        // A host without controller support still runs on keyboard and mouse.
        pads: Gamepads::new().ok(),
        pad_ids: BTreeMap::new(),
        next_pad: 0,
        last_frame: None,
        focused: true,
        occluded: false,
        error: None,
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut runner = runner;
        event_loop
            .run_app(&mut runner)
            .map_err(|e| Error::Platform(e.to_string()))?;
        runner.error.map_or(Ok(()), Err)
    }
    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::EventLoopExtWebSys;
        event_loop.spawn_app(runner);
        Ok(())
    }
}

fn install(ready: &ReadyGraphics, config: &ClientConfig, context: Result<Context, Error>) {
    let graphics = context.map(|context| {
        let (w, h) = config.canvas;
        let renderer = Renderer::new(&context, w, h, config.clear_color);
        let scene = Scene::new(&context, renderer);
        Graphics { context, scene }
    });
    *ready.borrow_mut() = Some(graphics);
}

impl<A: App> Runner<A> {
    fn poll_pads(&mut self) {
        let Some(pads) = &mut self.pads else {
            return;
        };
        let input = &mut self.driver.input;
        for event in pads.poll() {
            if event.event == EventType::Connected {
                self.pad_ids.insert(event.id, self.next_pad);
                self.next_pad += 1;
                continue;
            }
            let Some(&pad) = self.pad_ids.get(&event.id) else {
                continue;
            };
            match event.event {
                EventType::Disconnected => {
                    self.pad_ids.remove(&event.id);
                    input.pad_disconnected(pad);
                }
                EventType::ButtonReleased(button) => input.pad_button(pad, button, false),
                // Unfocused, controller input is drained but not acted on.
                EventType::ButtonPressed(button) if self.focused => {
                    input.pad_button(pad, button, true);
                }
                EventType::AxisChanged(axis, value) if self.focused => {
                    input.pad_axis(pad, axis, value);
                }
                _ => {}
            }
        }
    }

    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        let ready = Rc::clone(&self.graphics);
        let mut ready = ready.borrow_mut();
        let graphics = match ready.as_mut() {
            None => return,
            Some(Ok(graphics)) => graphics,
            Some(Err(_)) => {
                if let Some(Err(error)) = ready.take() {
                    self.error = Some(error);
                }
                event_loop.exit();
                return;
            }
        };
        let now = Instant::now();
        let elapsed = self.last_frame.map_or(Duration::ZERO, |last| now - last);
        self.last_frame = Some(now);
        self.poll_pads();

        self.driver.advance(
            &mut self.app,
            Some((&graphics.context, &mut graphics.scene)),
            elapsed,
        );
        if let (Some(title), Some(window)) = (self.driver.title.take(), &self.window) {
            window.set_title(&title);
        }
        let surface = graphics.context.acquire();
        graphics
            .scene
            .render_window(&graphics.context, surface.as_ref());
        if let Some(surface) = surface {
            if let Some(window) = &self.window {
                window.pre_present_notify();
            }
            surface.present();
        }
        if self.driver.quit {
            event_loop.exit();
        }
    }

    /// A hidden or covered window may get no redraw requests, so its frames
    /// are paced by a timer instead.
    fn timer_paced(&self) -> bool {
        !self.config.visible || self.occluded
    }
}

impl<A: App> ApplicationHandler for Runner<A> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h) = self.config.window_size.unwrap_or(self.config.canvas);
        let attributes = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_inner_size(LogicalSize::new(w, h))
            .with_visible(self.config.visible);
        #[cfg(target_arch = "wasm32")]
        let attributes = {
            use winit::platform::web::WindowAttributesExtWebSys;
            attributes.with_append(true)
        };
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                self.error = Some(Error::Platform(e.to_string()));
                event_loop.exit();
                return;
            }
        };
        self.window = Some(Arc::clone(&window));

        #[cfg(not(target_arch = "wasm32"))]
        {
            let context = Context::try_new(Arc::clone(&window), self.config.vsync)
                .map_err(|e| Error::Gpu(e.to_string()));
            install(&self.graphics, &self.config, context);
            window.request_redraw();
        }
        #[cfg(target_arch = "wasm32")]
        {
            let ready = Rc::clone(&self.graphics);
            let config = self.config.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let context = Context::try_new_async(Arc::clone(&window), config.vsync)
                    .await
                    .map_err(|e| Error::Gpu(e.to_string()));
                install(&ready, &config, context);
                window.request_redraw();
            });
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let input = &mut self.driver.input;
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(Ok(graphics)) = self.graphics.borrow_mut().as_mut() {
                    graphics.context.resize(size.width, size.height);
                }
            }
            WindowEvent::Occluded(occluded) => self.occluded = occluded,
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                if !focused {
                    input.release_all();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    input.key(key, event.state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                input.mouse(button, state == ElementState::Pressed);
            }
            WindowEvent::RedrawRequested => self.frame(event_loop),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.timer_paced() {
            self.frame(event_loop);
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + self.driver.tick_duration(),
            ));
        } else {
            event_loop.set_control_flow(ControlFlow::Poll);
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }
}
