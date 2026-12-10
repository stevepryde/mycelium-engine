//! Interactive `winit::application::ApplicationHandler` window runner, raw device-event routing,
//! and pointer-lock state machine for desktop and browser (`REN-1`, `REN-13`, `ARCH-10`).

#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
use std::sync::Arc;

use web_time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, TouchPhase, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use crate::bridge::RenderBridge;

/// Configuration for an interactive game or director window.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
    pub chunk_size: f32,
    pub resizable: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "Mycelium Engine".to_owned(),
            width: 1280,
            height: 720,
            vsync: true,
            chunk_size: 32.0,
            resizable: true,
        }
    }
}

/// Callback implemented by host applications to step simulation and render each frame.
pub trait FrameCallback {
    /// Called once after [`RenderBridge`] and the GPU surface are initialized.
    fn on_init(&mut self, _bridge: &mut RenderBridge) {}

    /// Forward `winit` `WindowEvent`s (keyboard/mouse/focus routing).
    fn on_window_event(&mut self, _bridge: Option<&mut RenderBridge>, _event: &WindowEvent) {}

    /// Forward raw `winit` `DeviceEvent`s (e.g. `DeviceEvent::MouseMotion` for mouse look).
    fn on_device_event(&mut self, _event: &DeviceEvent, _pointer_locked: bool) {}

    /// Whether active gameplay currently requests OS/Web pointer lock (`REN-13`).
    fn wants_pointer_capture(&self) -> bool {
        false
    }

    /// Whether in-game Director Mode is currently active and needs a free visible cursor.
    fn is_director_active(&self) -> bool {
        false
    }

    /// Advance simulation and issue rendering; return `false` to exit cleanly.
    fn on_frame(&mut self, bridge: &mut RenderBridge, dt_seconds: f32) -> bool;
}

/// Abstraction over `winit::window::Window` cursor grab/visibility calls for deterministic testing (`REN-13`).
pub trait CursorGrabTarget {
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), String>;
    fn set_cursor_visible(&self, visible: bool);
}

impl CursorGrabTarget for Window {
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), String> {
        Window::set_cursor_grab(self, mode).map_err(|err| err.to_string())
    }

    fn set_cursor_visible(&self, visible: bool) {
        Window::set_cursor_visible(self, visible);
    }
}

/// Pure OS/Web pointer-lock state machine handling `Locked -> Confined` fallback, focus loss,
/// `Escape` unlock, Director `Tab` override, click re-acquire consumption, and warp-spike suppression (`REN-13`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerLockController {
    focused: bool,
    gameplay_wants_capture: bool,
    director_active: bool,
    awaiting_click_reacquire: bool,
    grabbed_mode: CursorGrabMode,
    suppress_next_motion_spike: bool,
}

impl Default for PointerLockController {
    fn default() -> Self {
        Self::new()
    }
}

impl PointerLockController {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            focused: true,
            gameplay_wants_capture: false,
            director_active: false,
            awaiting_click_reacquire: false,
            grabbed_mode: CursorGrabMode::None,
            suppress_next_motion_spike: false,
        }
    }

    /// Whether the OS/browser cursor is currently captured (`Locked` or `Confined`).
    #[must_use]
    pub const fn is_grabbed(&self) -> bool {
        !matches!(self.grabbed_mode, CursorGrabMode::None)
    }

    /// Active OS cursor grab mode (`None`, `Locked`, or `Confined`).
    #[must_use]
    pub const fn grabbed_mode(&self) -> CursorGrabMode {
        self.grabbed_mode
    }

    /// Whether a user left-click inside the window is required before re-acquiring capture.
    #[must_use]
    pub const fn is_awaiting_click_reacquire(&self) -> bool {
        self.awaiting_click_reacquire
    }

    /// Synchronize capture state against gameplay's `wants_pointer_capture()` and Director Mode.
    pub fn sync(
        &mut self,
        target: &impl CursorGrabTarget,
        gameplay_wants_capture: bool,
        director_active: bool,
    ) {
        if self.gameplay_wants_capture != gameplay_wants_capture {
            self.awaiting_click_reacquire = false;
        }
        self.gameplay_wants_capture = gameplay_wants_capture;
        self.director_active = director_active;
        self.apply_desired_state(target);
    }

    /// Handle `WindowEvent::Focused(focused)`.
    pub fn on_focus_changed(&mut self, target: &impl CursorGrabTarget, focused: bool) {
        self.focused = focused;
        if !focused && self.gameplay_wants_capture {
            self.awaiting_click_reacquire = true;
        }
        self.apply_desired_state(target);
    }

    /// Handle a non-repeat `KeyCode::Escape` press: releases active capture and waits for click re-acquire.
    pub fn on_escape_pressed(&mut self, target: &impl CursorGrabTarget) {
        if self.is_grabbed() {
            self.awaiting_click_reacquire = true;
            self.apply_desired_state(target);
        }
    }

    /// Reconcile controller state with the browser's actual `document.pointerLockElement` truth
    /// on `wasm32` (handles browser-intercepted `Escape` unlock and asynchronous lock completion).
    pub fn sync_external_lock_state(
        &mut self,
        target: &impl CursorGrabTarget,
        externally_locked: bool,
    ) {
        if externally_locked {
            if !self.is_grabbed() {
                self.grabbed_mode = CursorGrabMode::Locked;
                self.awaiting_click_reacquire = false;
                self.suppress_next_motion_spike = true;
                target.set_cursor_visible(false);
            }
        } else if self.is_grabbed() {
            self.grabbed_mode = CursorGrabMode::None;
            self.suppress_next_motion_spike = false;
            target.set_cursor_visible(true);
            if self.gameplay_wants_capture && !self.director_active {
                self.awaiting_click_reacquire = true;
            }
        }
    }

    /// Handle `MouseButton::Left` press. Returns `true` if the click was consumed to re-acquire capture
    /// (preventing a misfired weapon action when clicking back into the window).
    pub fn on_left_click_pressed(&mut self, target: &impl CursorGrabTarget) -> bool {
        if self.focused
            && self.gameplay_wants_capture
            && !self.director_active
            && !self.is_grabbed()
        {
            self.awaiting_click_reacquire = false;
            self.apply_desired_state_inner(target, true);
            return self.is_grabbed();
        }
        false
    }

    /// Filter a raw `DeviceEvent::MouseMotion` delta, dropping the single post-lock OS warp spike (`>250`).
    #[must_use]
    pub fn filter_mouse_motion(&mut self, dx: f64, dy: f64) -> Option<(f64, f64)> {
        if self.suppress_next_motion_spike {
            self.suppress_next_motion_spike = false;
            if dx.abs() > 250.0 || dy.abs() > 250.0 {
                return None;
            }
        }
        Some((dx, dy))
    }

    fn apply_desired_state(&mut self, target: &impl CursorGrabTarget) {
        self.apply_desired_state_inner(target, false);
    }

    fn apply_desired_state_inner(
        &mut self,
        target: &impl CursorGrabTarget,
        from_user_gesture: bool,
    ) {
        let should_grab = self.focused
            && self.gameplay_wants_capture
            && !self.director_active
            && !self.awaiting_click_reacquire;

        if !self.is_grabbed() && should_grab {
            // On wasm32, winit's `set_cursor_grab(Locked)` calls `requestPointerLock()` and
            // returns `Ok(())` unconditionally even outside a user gesture; defer non-gesture
            // acquisition to a click so the browser never rejects silently.
            #[cfg(target_arch = "wasm32")]
            if !from_user_gesture {
                self.grabbed_mode = CursorGrabMode::None;
                target.set_cursor_visible(true);
                self.awaiting_click_reacquire = true;
                self.suppress_next_motion_spike = false;
                return;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let _ = from_user_gesture;

            if target.set_cursor_grab(CursorGrabMode::Locked).is_ok() {
                self.grabbed_mode = CursorGrabMode::Locked;
                target.set_cursor_visible(false);
                self.suppress_next_motion_spike = true;
            } else if target.set_cursor_grab(CursorGrabMode::Confined).is_ok() {
                self.grabbed_mode = CursorGrabMode::Confined;
                target.set_cursor_visible(false);
                self.suppress_next_motion_spike = true;
            } else {
                self.grabbed_mode = CursorGrabMode::None;
                target.set_cursor_visible(true);
                self.awaiting_click_reacquire = true;
                self.suppress_next_motion_spike = false;
            }
        } else if self.is_grabbed() && !should_grab {
            let _ = target.set_cursor_grab(CursorGrabMode::None);
            target.set_cursor_visible(true);
            self.grabbed_mode = CursorGrabMode::None;
            self.suppress_next_motion_spike = false;
        }
    }
}

/// `winit::application::ApplicationHandler` driving [`RenderBridge`], [`PointerLockController`], and [`FrameCallback`].
pub struct WindowRunner<C: FrameCallback> {
    config: WindowConfig,
    callback: C,
    window: Option<Arc<Window>>,
    bridge: Option<RenderBridge>,
    pointer_lock: PointerLockController,
    last_frame: Instant,
    init_error: Option<String>,
    #[cfg(target_arch = "wasm32")]
    pending_bridge: Option<Rc<RefCell<Option<Result<RenderBridge, String>>>>>,
}

impl<C: FrameCallback> WindowRunner<C> {
    #[must_use]
    pub fn new(config: WindowConfig, callback: C) -> Self {
        Self {
            config,
            callback,
            window: None,
            bridge: None,
            pointer_lock: PointerLockController::new(),
            last_frame: Instant::now(),
            init_error: None,
            #[cfg(target_arch = "wasm32")]
            pending_bridge: None,
        }
    }

    #[must_use]
    pub fn take_error(&mut self) -> Option<String> {
        self.init_error.take()
    }

    #[cfg(target_arch = "wasm32")]
    fn poll_pending_bridge(&mut self, event_loop: &ActiveEventLoop) {
        let ready = self
            .pending_bridge
            .as_ref()
            .and_then(|slot| slot.borrow_mut().take());
        let Some(result) = ready else {
            return;
        };
        self.pending_bridge = None;
        match result {
            Ok(mut bridge) => {
                self.callback.on_init(&mut bridge);
                if let Some(window) = &self.window {
                    self.pointer_lock.sync(
                        window.as_ref(),
                        self.callback.wants_pointer_capture(),
                        self.callback.is_director_active(),
                    );
                }
                self.bridge = Some(bridge);
                self.last_frame = Instant::now();
            }
            Err(err) => {
                self.init_error = Some(err);
                event_loop.exit();
            }
        }
    }
}

impl<C: FrameCallback> ApplicationHandler for WindowRunner<C> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_inner_size(LogicalSize::new(self.config.width, self.config.height))
            .with_resizable(self.config.resizable);

        #[cfg(target_arch = "wasm32")]
        {
            use wasm_bindgen::JsCast;
            use winit::platform::web::WindowAttributesExtWebSys;
            let canvas = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.get_element_by_id("mycelium-canvas"))
                .and_then(|el| el.dyn_into::<web_sys::HtmlCanvasElement>().ok());
            if let Some(canvas) = canvas {
                attrs = attrs.with_canvas(Some(canvas));
            } else {
                attrs = attrs.with_append(true);
            }
        }

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                self.init_error = Some(format!("failed to create window: {err}"));
                event_loop.exit();
                return;
            }
        };

        #[cfg(not(target_arch = "wasm32"))]
        {
            match RenderBridge::new_windowed(
                Arc::clone(&window),
                self.config.vsync,
                self.config.chunk_size,
            ) {
                Ok(mut bridge) => {
                    self.callback.on_init(&mut bridge);
                    self.pointer_lock.sync(
                        window.as_ref(),
                        self.callback.wants_pointer_capture(),
                        self.callback.is_director_active(),
                    );
                    self.bridge = Some(bridge);
                    self.window = Some(window);
                    self.last_frame = Instant::now();
                }
                Err(err) => {
                    self.init_error = Some(err);
                    event_loop.exit();
                }
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            let slot: Rc<RefCell<Option<Result<RenderBridge, String>>>> =
                Rc::new(RefCell::new(None));
            let slot_clone = Rc::clone(&slot);
            let win_clone = Arc::clone(&window);
            let vsync = self.config.vsync;
            let chunk_size = self.config.chunk_size;
            wasm_bindgen_futures::spawn_local(async move {
                let res = RenderBridge::new_windowed_async(win_clone, vsync, chunk_size).await;
                *slot_clone.borrow_mut() = Some(res);
            });
            self.pending_bridge = Some(slot);
            self.window = Some(window);
            self.last_frame = Instant::now();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if is_audio_unlock_gesture(&event)
            && let Some(bridge) = &mut self.bridge
        {
            bridge.unlock_web_audio();
        }
        if let Some(window) = &self.window {
            #[cfg(target_arch = "wasm32")]
            {
                let browser_locked = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.pointer_lock_element())
                    .is_some();
                self.pointer_lock
                    .sync_external_lock_state(window.as_ref(), browser_locked);
            }
            match &event {
                WindowEvent::Focused(focused) => {
                    self.pointer_lock
                        .on_focus_changed(window.as_ref(), *focused);
                }
                WindowEvent::KeyboardInput { event: key_ev, .. }
                    if matches!(key_ev.physical_key, PhysicalKey::Code(KeyCode::Escape))
                        && key_ev.state.is_pressed()
                        && !key_ev.repeat =>
                {
                    self.pointer_lock.on_escape_pressed(window.as_ref());
                }
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    button: MouseButton::Left,
                    ..
                } if self.pointer_lock.on_left_click_pressed(window.as_ref()) => {
                    return;
                }
                _ => {}
            }
        }

        self.callback.on_window_event(self.bridge.as_mut(), &event);

        if let Some(window) = &self.window {
            self.pointer_lock.sync(
                window.as_ref(),
                self.callback.wants_pointer_capture(),
                self.callback.is_director_active(),
            );
        }

        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let (Some(bridge), Some(window)) = (&mut self.bridge, &self.window) {
                    bridge.resize(size.width, size.height, window.scale_factor() as f32);
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let (Some(bridge), Some(window)) = (&mut self.bridge, &self.window) {
                    let size = window.inner_size();
                    bridge.resize(size.width, size.height, scale_factor as f32);
                }
            }
            WindowEvent::RedrawRequested => {
                #[cfg(target_arch = "wasm32")]
                self.poll_pending_bridge(event_loop);

                let now = Instant::now();
                let dt = (now - self.last_frame).as_secs_f32().clamp(0.0, 0.25);
                self.last_frame = now;
                if let Some(bridge) = &mut self.bridge {
                    bridge.elapsed_seconds += f64::from(dt);
                    bridge.frame_time_ms = (dt * 1000.0).max(0.01);
                    if !self.callback.on_frame(bridge, dt) {
                        event_loop.exit();
                        return;
                    }
                    if let Some(window) = &self.window {
                        self.pointer_lock.sync(
                            window.as_ref(),
                            self.callback.wants_pointer_capture(),
                            self.callback.is_director_active(),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event
            && self.pointer_lock.filter_mouse_motion(dx, dy).is_none()
        {
            return;
        }
        self.callback
            .on_device_event(&event, self.pointer_lock.is_grabbed());
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_arch = "wasm32")]
        self.poll_pending_bridge(event_loop);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = event_loop;

        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

/// Returns `true` when `event` represents a browser user-activation gesture that can unlock
/// Web Audio (`KeyboardInput` press, `MouseInput` press, or `TouchPhase::Started`) (`CAP-4`).
fn is_audio_unlock_gesture(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::KeyboardInput { event: key_ev, .. } if key_ev.state.is_pressed()
    ) || matches!(
        event,
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            ..
        }
    ) || matches!(
        event,
        WindowEvent::Touch(touch) if touch.phase == TouchPhase::Started
    )
}

/// Create and run a native interactive winit event loop using [`WindowRunner`].
#[cfg(not(target_arch = "wasm32"))]
pub fn run_window<C: FrameCallback + 'static>(
    config: WindowConfig,
    callback: C,
) -> Result<(), String> {
    let event_loop =
        EventLoop::new().map_err(|err| format!("failed to create winit EventLoop: {err}"))?;
    let mut runner = WindowRunner::new(config, callback);
    event_loop
        .run_app(&mut runner)
        .map_err(|err| format!("winit event loop failed: {err}"))?;
    if let Some(err) = runner.take_error() {
        return Err(err);
    }
    Ok(())
}

/// Spawn a browser interactive winit event loop using [`WindowRunner`] (`ARCH-10`).
#[cfg(target_arch = "wasm32")]
pub fn run_window<C: FrameCallback + 'static>(
    config: WindowConfig,
    callback: C,
) -> Result<(), String> {
    use winit::platform::web::EventLoopExtWebSys;
    let event_loop =
        EventLoop::new().map_err(|err| format!("failed to create winit EventLoop: {err}"))?;
    let runner = WindowRunner::new(config, callback);
    event_loop.spawn_app(runner);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    struct MockTarget {
        allow_locked: Cell<bool>,
        allow_confined: Cell<bool>,
        visible: Cell<bool>,
        mode: Cell<CursorGrabMode>,
        grab_calls: RefCell<Vec<CursorGrabMode>>,
    }

    impl MockTarget {
        fn new(allow_locked: bool, allow_confined: bool) -> Self {
            Self {
                allow_locked: Cell::new(allow_locked),
                allow_confined: Cell::new(allow_confined),
                visible: Cell::new(true),
                mode: Cell::new(CursorGrabMode::None),
                grab_calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl CursorGrabTarget for MockTarget {
        fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), String> {
            self.grab_calls.borrow_mut().push(mode);
            match mode {
                CursorGrabMode::Locked if !self.allow_locked.get() => {
                    Err("Locked not supported".to_string())
                }
                CursorGrabMode::Confined if !self.allow_confined.get() => {
                    Err("Confined not supported".to_string())
                }
                _ => {
                    self.mode.set(mode);
                    Ok(())
                }
            }
        }

        fn set_cursor_visible(&self, visible: bool) {
            self.visible.set(visible);
        }
    }

    #[test]
    fn locked_succeeds_confined_fallback_and_both_fail_defers_to_click() {
        // 1. Locked succeeds -> cursor hidden
        let target_locked = MockTarget::new(true, true);
        let mut ctrl = PointerLockController::new();
        ctrl.sync(&target_locked, true, false);
        assert!(ctrl.is_grabbed());
        assert_eq!(ctrl.grabbed_mode(), CursorGrabMode::Locked);
        assert!(!target_locked.visible.get());

        // 2. Locked fails -> falls back to Confined -> cursor hidden
        let target_x11 = MockTarget::new(false, true);
        let mut ctrl_x11 = PointerLockController::new();
        ctrl_x11.sync(&target_x11, true, false);
        assert!(ctrl_x11.is_grabbed());
        assert_eq!(ctrl_x11.grabbed_mode(), CursorGrabMode::Confined);
        assert!(!target_x11.visible.get());
        assert_eq!(
            *target_x11.grab_calls.borrow(),
            vec![CursorGrabMode::Locked, CursorGrabMode::Confined]
        );

        // 3. Both fail (Web pre-gesture) -> awaiting_click_reacquire = true & cursor visible
        let target_web = MockTarget::new(false, false);
        let mut ctrl_web = PointerLockController::new();
        ctrl_web.sync(&target_web, true, false);
        assert!(!ctrl_web.is_grabbed());
        assert!(ctrl_web.is_awaiting_click_reacquire());
        assert!(target_web.visible.get());

        // If grab still fails on click, do NOT swallow the click so gameplay actions remain reachable.
        assert!(!ctrl_web.on_left_click_pressed(&target_web));
        assert!(!ctrl_web.is_grabbed());
        assert!(ctrl_web.is_awaiting_click_reacquire());

        // Once user gesture arrives, left click acquires lock and consumes the click
        target_web.allow_locked.set(true);
        assert!(ctrl_web.on_left_click_pressed(&target_web));
        assert!(ctrl_web.is_grabbed());
        assert_eq!(ctrl_web.grabbed_mode(), CursorGrabMode::Locked);
        assert!(!target_web.visible.get());
    }

    #[test]
    fn release_on_focus_escape_director_tab_and_gameplay_toggle_plus_spike_suppression() {
        let target = MockTarget::new(true, true);
        let mut ctrl = PointerLockController::new();
        ctrl.sync(&target, true, false);
        assert!(ctrl.is_grabbed());

        // First huge post-lock warp spike (>250) is dropped; subsequent normal motion passes.
        assert_eq!(ctrl.filter_mouse_motion(420.0, -10.0), None);
        assert_eq!(ctrl.filter_mouse_motion(12.0, -4.0), Some((12.0, -4.0)));

        // Focus loss releases grab and requires click re-acquire on focus return.
        ctrl.on_focus_changed(&target, false);
        assert!(!ctrl.is_grabbed());
        assert!(target.visible.get());
        assert!(ctrl.is_awaiting_click_reacquire());

        ctrl.on_focus_changed(&target, true);
        assert!(!ctrl.is_grabbed());
        assert!(target.visible.get());

        // Left click re-acquires and is consumed; next click while grabbed is NOT consumed.
        assert!(ctrl.on_left_click_pressed(&target));
        assert!(ctrl.is_grabbed());
        assert!(!target.visible.get());
        assert!(!ctrl.on_left_click_pressed(&target));

        // Escape unlocks cleanly and restores cursor visibility.
        ctrl.on_escape_pressed(&target);
        assert!(!ctrl.is_grabbed());
        assert!(target.visible.get());
        assert!(ctrl.is_awaiting_click_reacquire());
        assert!(ctrl.on_left_click_pressed(&target));
        assert!(ctrl.is_grabbed());

        // Director Mode Tab ON releases grab; Tab OFF immediately re-locks without click.
        ctrl.sync(&target, true, true);
        assert!(!ctrl.is_grabbed());
        assert!(target.visible.get());
        assert!(!ctrl.on_left_click_pressed(&target));

        ctrl.sync(&target, true, false);
        assert!(ctrl.is_grabbed());
        assert!(!target.visible.get());

        // Gameplay turning capture off (pause/menu) releases and clears awaiting_click_reacquire.
        ctrl.on_escape_pressed(&target);
        assert!(ctrl.is_awaiting_click_reacquire());
        ctrl.sync(&target, false, false);
        assert!(!ctrl.is_grabbed());
        assert!(!ctrl.is_awaiting_click_reacquire());
        assert!(target.visible.get());

        // Gameplay re-enabling capture while focused immediately re-locks.
        ctrl.sync(&target, true, false);
        assert!(ctrl.is_grabbed());
        assert!(!target.visible.get());
    }
}
