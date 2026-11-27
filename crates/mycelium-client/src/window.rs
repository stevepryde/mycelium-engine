//! The windowed driver: winit window, sgl-2d renderer, input translation.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "render-3d")]
use crate::present3d::Context;
#[cfg(not(feature = "render-3d"))]
use sgl_2d::canvas::Context;
use sgl_2d::canvas::Renderer;
use sgl_input::{EventType, GamepadId, Gamepads};
use web_time::Instant;
use winit::application::ApplicationHandler;
#[cfg(not(target_arch = "wasm32"))]
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{DeviceEvent, DeviceId, ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{CursorGrabMode, Window, WindowId};

use crate::Error;
use crate::app::{App, ClientConfig, Driver};
use crate::scene::Scene;

pub(crate) struct Graphics {
    context: Context,
    scene: Scene,
}

/// Filled once the GPU is up (asynchronously in a browser).
pub(crate) type ReadyGraphics = Rc<RefCell<Option<Result<Graphics, Error>>>>;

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
    #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
    next_frame_at: Option<Instant>,
    occluded: bool,
    capture_requested: bool,
    pointer_captured: bool,
    capture_retry_at: Option<Instant>,
    /// A window size that arrived while the renderer was away: still
    /// starting, or lent to a capture.
    resize: Option<(u32, u32)>,
    #[cfg(not(target_arch = "wasm32"))]
    error: Option<Error>,
}

/// Open a window and run `app` until it quits or the window closes.
///
/// Natively this blocks. In a browser it starts the app on the page and
/// returns at once: the canvas is appended to the document body and fills
/// the viewport, and a failure to start is shown on the page
/// ([`show_failure`](crate::show_failure)).
pub fn run<A: App + 'static>(config: ClientConfig, app: A) -> Result<(), Error> {
    let event_loop = EventLoop::new().map_err(|e| Error::Platform(e.to_string()))?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let graphics = ReadyGraphics::default();
    #[allow(unused_mut)]
    let mut driver = Driver::new(&config);
    #[cfg(target_arch = "wasm32")]
    {
        driver.shared = Some(Rc::clone(&graphics));
    }
    let runner = Runner {
        driver,
        config,
        app,
        window: None,
        graphics,
        // A host without controller support still runs on keyboard and mouse.
        pads: Gamepads::new().ok(),
        pad_ids: BTreeMap::new(),
        next_pad: 0,
        last_frame: None,
        #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
        next_frame_at: None,
        occluded: false,
        capture_requested: false,
        pointer_captured: false,
        capture_retry_at: None,
        resize: None,
        #[cfg(not(target_arch = "wasm32"))]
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
        #[cfg(feature = "render-3d")]
        let renderer = Renderer::headless(
            &context,
            w,
            h,
            config.clear_color,
            sgl_2d::canvas::LightingSpace::Gamma,
        );
        #[cfg(not(feature = "render-3d"))]
        let renderer = Renderer::new(&context, w, h, config.clear_color);
        let scene = Scene::new(&context, renderer);
        Graphics { context, scene }
    });
    *ready.borrow_mut() = Some(graphics);
}

/// Read the most recently rendered canvas back in a browser. The renderer is
/// taken out of `ready` until the page has mapped the copy, so no frame runs
/// meanwhile.
#[cfg(target_arch = "wasm32")]
pub(crate) async fn capture(ready: ReadyGraphics) -> Result<crate::Capture, Error> {
    /// Puts the renderer back when the capture ends, however it ends.
    struct Lease {
        home: ReadyGraphics,
        graphics: Option<Graphics>,
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            *self.home.borrow_mut() = self.graphics.take().map(Ok);
        }
    }

    let unavailable = || Error::Gpu("the renderer is starting, drawing or capturing".to_owned());
    let graphics = {
        let mut slot = ready.try_borrow_mut().map_err(|_| unavailable())?;
        match slot.take() {
            Some(Ok(graphics)) => graphics,
            other => {
                *slot = other;
                return Err(unavailable());
            }
        }
    };
    let lease = Lease {
        home: ready,
        graphics: Some(graphics),
    };
    let graphics = lease.graphics.as_ref().expect("just leased");
    graphics.scene.capture_async(&graphics.context).await
}

impl<A: App> Runner<A> {
    fn update_pointer_capture(&mut self, requested: bool) {
        if requested != self.capture_requested {
            self.capture_requested = requested;
            self.capture_retry_at = None;
        }
        if requested == self.pointer_captured {
            return;
        }
        let now = Instant::now();
        if self.capture_retry_at.is_some_and(|retry| now < retry) {
            return;
        }
        let Some(window) = &self.window else { return };
        let result = if requested {
            window
                .set_cursor_grab(CursorGrabMode::Locked)
                .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
        } else {
            window.set_cursor_grab(CursorGrabMode::None)
        };
        if result.is_err() {
            self.capture_retry_at = Some(now + Duration::from_millis(250));
            return;
        }
        self.capture_retry_at = None;
        self.pointer_captured = requested;
        if requested {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let size = window.inner_size();
                let center = PhysicalPosition::new(size.width as f64 / 2., size.height as f64 / 2.);
                let _ = window.set_cursor_position(center);
            }
        }
        window.set_cursor_visible(!self.pointer_captured);
        self.driver
            .input
            .set_pointer_captured(self.pointer_captured);
    }

    /// The app cannot go on: natively `run` returns the error, in a browser
    /// the page shows it.
    fn fail(&mut self, error: Error) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.error = Some(error);
        }
        #[cfg(target_arch = "wasm32")]
        self.app.failed(&error);
        #[cfg(target_arch = "wasm32")]
        match error {
            Error::Gpu(detail) => {
                crate::web::log_error(&format!("WebGPU: {detail}"));
                crate::web::show_failure(
                    "This game needs WebGPU, which this browser does not provide.",
                );
            }
            other => crate::web::show_failure(&other.to_string()),
        }
    }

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
                EventType::ButtonPressed(button) => {
                    input.pad_button(pad, button, true);
                }
                EventType::AxisChanged(axis, value) => {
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
                    self.fail(error);
                }
                event_loop.exit();
                return;
            }
        };
        if let Some((width, height)) = self.resize.take() {
            graphics.context.resize(width, height);
        }
        #[cfg(feature = "render-3d")]
        {
            graphics.scene.presentation = graphics.context.surface_size();
            if let Some(window) = &self.window {
                graphics.scene.device_scale = window.scale_factor() as f32;
            }
        }
        #[cfg(not(feature = "render-3d"))]
        {
            graphics.scene.presentation = graphics.context.size();
        }
        let now = Instant::now();
        let elapsed = self.last_frame.map_or(Duration::ZERO, |last| now - last);
        self.last_frame = Some(now);
        self.poll_pads();

        self.driver.advance(
            &mut self.app,
            Some((&graphics.context, &mut graphics.scene)),
            elapsed,
        );
        #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
        {
            self.next_frame_at = graphics
                .scene
                .frame_rate_limit()
                .map(|fps| now + Duration::from_secs_f64(1.0 / f64::from(fps)));
        }
        self.update_pointer_capture(
            cfg!(not(target_arch = "wasm32"))
                && self.config.visible
                && !self.occluded
                && self.driver.input.wants_pointer_capture(),
        );
        if let (Some(title), Some(window)) = (self.driver.title.take(), &self.window) {
            window.set_title(&title);
        }
        #[cfg(feature = "render-3d")]
        {
            graphics.scene.render_offscreen(&graphics.context);
            if let Some(window) = &self.window {
                graphics.context.present(
                    graphics.scene.presentation_view(),
                    graphics.scene.canvas(),
                    window,
                );
            }
        }
        #[cfg(not(feature = "render-3d"))]
        {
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
        let attributes = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_visible(self.config.visible);
        #[cfg(not(target_arch = "wasm32"))]
        let attributes = {
            let (w, h) = self.config.window_size.unwrap_or(self.config.canvas);
            attributes.with_inner_size(LogicalSize::new(w, h))
        };
        // In a browser the window is the viewport: the canvas takes its size
        // from the page, not from the config.
        #[cfg(target_arch = "wasm32")]
        let attributes = {
            use winit::platform::web::WindowAttributesExtWebSys;
            attributes.with_append(true)
        };
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Arc::new(window),
            Err(e) => {
                self.fail(Error::Platform(e.to_string()));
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
            use winit::platform::web::WindowExtWebSys;
            if let Some(canvas) = window.canvas() {
                crate::web::fill_viewport(&canvas);
            }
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
                if let Some(window) = &self.window {
                    input.resize_pointer(
                        (size.width, size.height),
                        self.config.canvas,
                        window.scale_factor() as f32,
                    );
                }
                match self.graphics.borrow_mut().as_mut() {
                    Some(Ok(graphics)) => graphics.context.resize(size.width, size.height),
                    _ => self.resize = Some((size.width, size.height)),
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    input.resize_pointer(
                        (size.width, size.height),
                        self.config.canvas,
                        scale_factor as f32,
                    );
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    input.cursor_moved(
                        crate::Vec2::new(position.x as f32, position.y as f32),
                        (size.width, size.height),
                        self.config.canvas,
                        window.scale_factor() as f32,
                    );
                }
            }
            WindowEvent::CursorLeft { .. } => input.cursor_left(),
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                if occluded {
                    self.update_pointer_capture(false);
                }
            }
            WindowEvent::Focused(focused) => {
                input.set_window_focused(focused);
                if !focused {
                    self.update_pointer_capture(false);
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

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event {
            self.driver
                .input
                .relative_pointer(crate::Vec2::new(x as f32, y as f32));
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.capture_retry_at = None;
        self.update_pointer_capture(false);
        self.app.exit();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.timer_paced() {
            self.frame(event_loop);
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + self.driver.tick_duration(),
            ));
        } else {
            // A browser calls back once per display frame for a requested
            // redraw; polling between them would only spin.
            #[cfg(not(target_arch = "wasm32"))]
            {
                #[cfg(feature = "render-3d")]
                if let Some(next) = self.next_frame_at
                    && Instant::now() < next
                {
                    event_loop.set_control_flow(ControlFlow::WaitUntil(next));
                    return;
                }
                event_loop.set_control_flow(ControlFlow::Poll);
            }
            #[cfg(target_arch = "wasm32")]
            event_loop.set_control_flow(ControlFlow::Wait);
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }
}
