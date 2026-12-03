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
    grab: PointerGrab,
    frame_clock: FrameClock,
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
    let vsync = config.vsync;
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
        grab: PointerGrab::default(),
        frame_clock: FrameClock::new(vsync),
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

/// How long to wait before asking again for a grab the platform refused.
const GRAB_RETRY: Duration = Duration::from_millis(250);

/// The cursor operations pointer capture uses, apart from the window so the
/// capture rules can be tested.
trait Cursor {
    /// Put the cursor in the middle of the window.
    fn center(&self);
    /// Pin the cursor where it is; motion still arrives as device deltas.
    /// False when the platform refuses.
    fn lock(&self) -> bool;
    /// Let the cursor move again. False when the platform refuses.
    fn release(&self) -> bool;
    fn set_visible(&self, visible: bool);
}

impl Cursor for Window {
    fn center(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let size = self.inner_size();
            let center = PhysicalPosition::new(size.width as f64 / 2., size.height as f64 / 2.);
            let _ = self.set_cursor_position(center);
        }
    }

    fn lock(&self) -> bool {
        self.set_cursor_grab(CursorGrabMode::Locked)
            .or_else(|_| self.set_cursor_grab(CursorGrabMode::Confined))
            .is_ok()
    }

    fn release(&self) -> bool {
        self.set_cursor_grab(CursorGrabMode::None).is_ok()
    }

    fn set_visible(&self, visible: bool) {
        self.set_cursor_visible(visible);
    }
}

/// Whether the OS cursor is held for the app, and when to take it back.
///
/// The cursor is centred before it is locked, never after: on macOS moving
/// the cursor re-associates it with the mouse, which undoes the lock and
/// lets a hidden cursor wander out of the window. After the window loses
/// focus the cursor is taken back only by a click inside the window, or by
/// the app asking for capture anew, so focusing the window by its title bar
/// does not snatch the cursor mid-drag.
#[derive(Debug, Default)]
struct PointerGrab {
    /// The app's latest request, to notice it being made anew.
    requested: bool,
    /// The cursor is locked and hidden.
    captured: bool,
    /// Focus was lost while capture was wanted.
    awaiting_click: bool,
    retry_at: Option<Instant>,
}

impl PointerGrab {
    /// Bring the cursor in line with the app's request and what the window
    /// allows (focused, shown, taking real input). Returns the new captured
    /// state when it changed.
    fn update(
        &mut self,
        requested: bool,
        allowed: bool,
        now: Instant,
        cursor: &impl Cursor,
    ) -> Option<bool> {
        if requested != self.requested {
            self.requested = requested;
            self.retry_at = None;
            if requested {
                self.awaiting_click = false;
            }
        }
        let wanted = requested && allowed && !self.awaiting_click;
        if wanted == self.captured || self.retry_at.is_some_and(|retry| now < retry) {
            return None;
        }
        let done = if wanted {
            cursor.center();
            cursor.lock()
        } else {
            cursor.release()
        };
        if !done {
            self.retry_at = Some(now + GRAB_RETRY);
            return None;
        }
        self.retry_at = None;
        self.captured = wanted;
        cursor.set_visible(!wanted);
        Some(wanted)
    }

    /// The window lost focus; the caller then releases with `update`.
    fn focus_lost(&mut self) {
        if self.requested {
            self.awaiting_click = true;
        }
    }

    /// A mouse button went down in the window. True when the press only
    /// takes the pointer back and is not input for the app.
    fn pressed(&mut self, cursor: &impl Cursor) -> bool {
        if self.captured {
            // Cheap, and repairs a lock the system dropped behind our back.
            cursor.lock();
            return false;
        }
        let resumed = self.awaiting_click && self.requested;
        self.awaiting_click = false;
        resumed
    }

    /// The cursor left the window, which a locked cursor cannot do: the
    /// lock was lost, so pin it again in the middle.
    fn cursor_left(&mut self, cursor: &impl Cursor) {
        if self.captured {
            cursor.center();
            cursor.lock();
        }
    }
}

/// Frame time for the simulation, snapped to whole display refreshes.
///
/// With vsync every frame stays on screen for a whole number of refreshes,
/// but the time measured at the start of each frame wobbles around that by
/// however long the previous present blocked. Fed straight into the fixed
/// clock the wobble moves `alpha` unevenly and interpolated motion judders,
/// worst at high refresh rates. While the measured rate sits on a multiple
/// of the refresh interval each frame advances by whole intervals instead;
/// the difference is carried, so the simulation keeps real time.
#[derive(Debug)]
struct FrameClock {
    vsync: bool,
    /// The display's refresh interval, in seconds, when known.
    interval: Option<f64>,
    /// Smoothed measured frame time, in seconds.
    average: Option<f64>,
    /// Measured time not yet handed out (negative: handed out early).
    debt: f64,
}

impl FrameClock {
    /// Refreshes one frame may span and still be snapped.
    const MAX_REFRESHES: f64 = 8.0;

    fn new(vsync: bool) -> Self {
        Self {
            vsync,
            interval: None,
            average: None,
            debt: 0.0,
        }
    }

    fn set_refresh_rate(&mut self, millihertz: Option<u32>) {
        self.interval = millihertz
            .filter(|&mhz| mhz > 0)
            .map(|mhz| 1000.0 / f64::from(mhz));
    }

    /// Forget the cadence: frames are paced by a timer, not the display.
    fn reset(&mut self) {
        self.average = None;
        self.debt = 0.0;
    }

    fn elapsed(&mut self, measured: Duration) -> Duration {
        let seconds = measured.as_secs_f64();
        let total = self.debt + seconds;
        self.debt = 0.0;
        let Some(interval) = self.interval.filter(|_| self.vsync) else {
            return Duration::from_secs_f64(total.max(0.0));
        };
        if seconds > interval * Self::MAX_REFRESHES {
            // A stall: neither a cadence nor something to smooth.
            return Duration::from_secs_f64(total.max(0.0));
        }
        let average = self
            .average
            .map_or(seconds, |average| average + (seconds - average) * 0.1);
        self.average = Some(average);
        let ratio = average / interval;
        let locked = ratio.round() >= 1.0 && (ratio - ratio.round()).abs() < 0.15;
        if locked {
            let refreshes = (total / interval).round().clamp(1.0, Self::MAX_REFRESHES);
            let snapped = refreshes * interval;
            if total - snapped >= -interval {
                self.debt = total - snapped;
                return Duration::from_secs_f64(snapped);
            }
        }
        Duration::from_secs_f64(total.max(0.0))
    }
}

/// When the frame after one started at `started` may begin, at most `fps`
/// frames a second. Deadlines follow on from the last one so late wake-ups
/// do not slow the average rate; after falling a whole frame behind the
/// schedule restarts.
#[cfg(any(test, all(feature = "render-3d", not(target_arch = "wasm32"))))]
fn next_frame_deadline(previous: Option<Instant>, started: Instant, fps: u32) -> Instant {
    let period = Duration::from_secs_f64(1.0 / f64::from(fps.max(1)));
    match previous {
        Some(deadline) if started < deadline + period => deadline + period,
        _ => started + period,
    }
}

impl<A: App> Runner<A> {
    fn update_pointer_capture(&mut self) {
        let Some(window) = &self.window else { return };
        let input = &self.driver.input;
        let allowed = cfg!(not(target_arch = "wasm32"))
            && self.config.visible
            && !self.occluded
            && input.accepts_real();
        if let Some(captured) = self.grab.update(
            input.capture_requested(),
            allowed,
            Instant::now(),
            &**window,
        ) {
            self.driver.input.set_pointer_captured(captured);
        }
    }

    fn refresh_rate_changed(&mut self) {
        let rate = self
            .window
            .as_ref()
            .and_then(|window| window.current_monitor())
            .and_then(|monitor| monitor.refresh_rate_millihertz());
        self.frame_clock.set_refresh_rate(rate);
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
        let elapsed = match self.last_frame {
            Some(last) if !self.timer_paced() => self.frame_clock.elapsed(now - last),
            Some(last) => {
                self.frame_clock.reset();
                now - last
            }
            None => Duration::ZERO,
        };
        self.last_frame = Some(now);
        self.poll_pads();

        self.driver.advance(
            &mut self.app,
            Some((&graphics.context, &mut graphics.scene)),
            elapsed,
        );
        #[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
        {
            // Vsync already holds frames to the display's rate: a timer at
            // that rate would only make some frames miss their refresh.
            let display = self
                .frame_clock
                .interval
                .filter(|_| self.config.vsync)
                .map(|interval| 1.0 / interval);
            self.next_frame_at = graphics
                .scene
                .frame_rate_limit()
                .filter(|&fps| display.is_none_or(|hz| f64::from(fps) < hz * 0.98))
                .map(|fps| next_frame_deadline(self.next_frame_at, now, fps));
        }
        self.update_pointer_capture();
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
        self.refresh_rate_changed();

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
                self.refresh_rate_changed();
            }
            // Possibly onto another display, with another refresh rate.
            WindowEvent::Moved(_) => self.refresh_rate_changed(),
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
            WindowEvent::CursorLeft { .. } => {
                input.cursor_left();
                if let Some(window) = &self.window {
                    self.grab.cursor_left(&**window);
                }
            }
            WindowEvent::Occluded(occluded) => {
                self.occluded = occluded;
                self.update_pointer_capture();
            }
            WindowEvent::Focused(focused) => {
                input.set_window_focused(focused);
                if !focused {
                    self.grab.focus_lost();
                }
                self.update_pointer_capture();
            }
            WindowEvent::KeyboardInput { event, .. } if !event.repeat => {
                if let PhysicalKey::Code(key) = event.physical_key {
                    input.key(key, event.state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                let took_pointer = pressed
                    && input.accepts_real()
                    && self
                        .window
                        .as_ref()
                        .is_some_and(|window| self.grab.pressed(&**window));
                if took_pointer {
                    self.update_pointer_capture();
                } else {
                    input.mouse(button, pressed);
                }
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
        if let Some(window) = &self.window {
            self.grab.retry_at = None;
            self.grab.update(false, false, Instant::now(), &**window);
        }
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

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// A cursor that records what was asked of it.
    #[derive(Default)]
    struct FakeCursor {
        calls: RefCell<Vec<&'static str>>,
        refuse_lock: Cell<bool>,
        visible: Cell<Option<bool>>,
    }

    impl FakeCursor {
        fn take(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.calls.borrow_mut())
        }
    }

    impl Cursor for FakeCursor {
        fn center(&self) {
            self.calls.borrow_mut().push("center");
        }
        fn lock(&self) -> bool {
            self.calls.borrow_mut().push("lock");
            !self.refuse_lock.get()
        }
        fn release(&self) -> bool {
            self.calls.borrow_mut().push("release");
            true
        }
        fn set_visible(&self, visible: bool) {
            self.visible.set(Some(visible));
        }
    }

    #[test]
    fn the_cursor_is_centred_before_it_is_locked_and_never_moved_after() {
        let cursor = FakeCursor::default();
        let mut grab = PointerGrab::default();
        let now = Instant::now();
        assert_eq!(grab.update(true, true, now, &cursor), Some(true));
        // macOS re-associates the mouse when the cursor is moved: centring
        // after the lock would free the cursor again.
        assert_eq!(cursor.take(), ["center", "lock"]);
        assert_eq!(cursor.visible.get(), Some(false));
        assert_eq!(grab.update(true, true, now, &cursor), None);
        assert!(cursor.take().is_empty(), "a held grab is left alone");
    }

    #[test]
    fn focus_loss_releases_and_only_a_click_inside_takes_the_cursor_back() {
        let cursor = FakeCursor::default();
        let mut grab = PointerGrab::default();
        let now = Instant::now();
        grab.update(true, true, now, &cursor);
        cursor.take();

        grab.focus_lost();
        assert_eq!(grab.update(true, false, now, &cursor), Some(false));
        assert_eq!(cursor.take(), ["release"]);
        assert_eq!(cursor.visible.get(), Some(true));

        // Focus returns (perhaps by the title bar): the cursor stays free.
        assert_eq!(grab.update(true, true, now, &cursor), None);
        assert!(cursor.take().is_empty());

        // A click in the window takes it back and is not game input.
        assert!(grab.pressed(&cursor));
        assert_eq!(grab.update(true, true, now, &cursor), Some(true));
        assert_eq!(cursor.take(), ["center", "lock"]);

        // Later clicks are game input and re-assert the lock.
        assert!(!grab.pressed(&cursor));
        assert_eq!(cursor.take(), ["lock"]);
    }

    #[test]
    fn a_new_request_after_pausing_captures_without_a_click() {
        let cursor = FakeCursor::default();
        let mut grab = PointerGrab::default();
        let now = Instant::now();
        grab.update(true, true, now, &cursor);
        grab.focus_lost();
        grab.update(true, false, now, &cursor);
        // Paused (Esc), then unpaused by the keyboard once focused again.
        assert_eq!(grab.update(false, true, now, &cursor), None);
        assert!(!grab.pressed(&cursor), "a click while paused is game input");
        assert_eq!(grab.update(true, true, now, &cursor), Some(true));
        cursor.take();

        // Pausing releases at once, focus or not.
        assert_eq!(grab.update(false, true, now, &cursor), Some(false));
        assert_eq!(cursor.take(), ["release"]);
    }

    #[test]
    fn a_cursor_that_escapes_while_captured_is_pinned_again() {
        let cursor = FakeCursor::default();
        let mut grab = PointerGrab::default();
        grab.cursor_left(&cursor);
        assert!(cursor.take().is_empty(), "a free cursor may leave");
        grab.update(true, true, Instant::now(), &cursor);
        cursor.take();
        grab.cursor_left(&cursor);
        assert_eq!(cursor.take(), ["center", "lock"]);
    }

    #[test]
    fn a_refused_grab_is_retried_after_a_pause() {
        let cursor = FakeCursor::default();
        cursor.refuse_lock.set(true);
        let mut grab = PointerGrab::default();
        let now = Instant::now();
        assert_eq!(grab.update(true, true, now, &cursor), None);
        assert_eq!(grab.update(true, true, now + GRAB_RETRY / 2, &cursor), None);
        assert_eq!(cursor.take(), ["center", "lock"], "no retry yet");
        cursor.refuse_lock.set(false);
        assert_eq!(
            grab.update(true, true, now + GRAB_RETRY, &cursor),
            Some(true)
        );
    }

    /// Feed `frames` measured frame times (ms) and return what the clock gave.
    fn run(clock: &mut FrameClock, frames: &[f64]) -> Vec<f64> {
        frames
            .iter()
            .map(|&ms| {
                clock
                    .elapsed(Duration::from_secs_f64(ms / 1000.0))
                    .as_secs_f64()
                    * 1000.0
            })
            .collect()
    }

    fn at_120hz() -> FrameClock {
        let mut clock = FrameClock::new(true);
        clock.set_refresh_rate(Some(120_000));
        // Settle on the display's cadence.
        run(&mut clock, &[8.333; 30]);
        clock
    }

    #[test]
    fn wobbling_frame_times_at_120hz_become_whole_refreshes_and_keep_real_time() {
        let mut clock = at_120hz();
        // Presents that unblock early and late, and two frames bunched
        // together, all shown one refresh apart.
        let measured = [7.1, 9.6, 8.0, 8.7, 1.2, 15.4, 9.1, 7.6];
        let given = run(&mut clock, &measured);
        for ms in &given {
            assert!((ms - 8.333).abs() < 0.01, "{given:?}");
        }
        let real: f64 = measured.iter().sum();
        let total: f64 = given.iter().sum();
        assert!((real - total).abs() < 8.34, "drifted: {real} vs {total}");
    }

    #[test]
    fn frames_at_60_on_a_120hz_display_snap_to_two_refreshes() {
        let mut clock = at_120hz();
        // Locked to every other refresh, wobbling around 16.67 ms.
        let measured: Vec<f64> = (0..40)
            .map(|i| if i % 2 == 0 { 15.9 } else { 17.43 })
            .collect();
        let given = run(&mut clock, &measured);
        for ms in &given[20..] {
            assert!((ms - 16.667).abs() < 0.01, "{given:?}");
        }
    }

    #[test]
    fn without_vsync_a_known_refresh_or_a_steady_cadence_time_passes_through() {
        let mut free = FrameClock::new(false);
        free.set_refresh_rate(Some(120_000));
        assert_eq!(run(&mut free, &[3.0, 5.0]), [3.0, 5.0]);

        let mut unknown = FrameClock::new(true);
        assert_eq!(run(&mut unknown, &[7.0, 9.0]), [7.0, 9.0]);

        // A display reporting 60 Hz while frames come at 120: not a
        // multiple, so nothing is snapped and no time is invented.
        let mut wrong = FrameClock::new(true);
        wrong.set_refresh_rate(Some(60_000));
        let given = run(&mut wrong, &[8.333; 60]);
        let total: f64 = given.iter().sum();
        assert!((total - 8.333 * 60.0).abs() < 17.0, "{total}");
        assert!((given[59] - 8.333).abs() < 0.01);

        // A stall passes through whole.
        let mut clock = at_120hz();
        let given = run(&mut clock, &[250.0]);
        assert!((given[0] - 250.0).abs() < 8.34, "{given:?}");
    }

    #[test]
    fn a_frame_limit_keeps_its_average_rate_through_late_wakeups() {
        let start = Instant::now();
        let period = Duration::from_secs_f64(1.0 / 60.0);
        let mut deadline = None;
        let mut started = start;
        for _ in 0..60 {
            let next = next_frame_deadline(deadline, started, 60);
            deadline = Some(next);
            // Every wake-up comes a millisecond late.
            started = next + Duration::from_millis(1);
        }
        let last = deadline.unwrap();
        assert!(last - start <= period * 60 + Duration::from_millis(2));

        // Far behind schedule, it restarts from now instead of rushing.
        let late = start + Duration::from_secs(1);
        assert_eq!(next_frame_deadline(Some(start), late, 60), late + period);
    }
}
