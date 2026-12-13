//! Interactive `winit::application::ApplicationHandler` window runner, raw device-event routing,
//! and pointer-lock state machine for desktop and browser (`REN-1`, `REN-13`, `ARCH-10`).

#[cfg(target_arch = "wasm32")]
use std::cell::{Cell, RefCell};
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

    /// Logical position to return to after an accepted right-button Director look gesture.
    fn director_look_origin(&self) -> Option<glam::Vec2> {
        None
    }

    /// Advance simulation and issue rendering; return `false` to exit cleanly.
    fn on_frame(&mut self, bridge: &mut RenderBridge, dt_seconds: f32) -> bool;
}

/// Abstraction over `winit::window::Window` cursor grab/visibility calls for deterministic testing (`REN-13`).
pub trait CursorGrabTarget {
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), String>;
    fn set_cursor_visible(&self, visible: bool);
    fn restore_cursor(&self, _logical: glam::Vec2) {}
}

impl CursorGrabTarget for Window {
    fn set_cursor_grab(&self, mode: CursorGrabMode) -> Result<(), String> {
        Window::set_cursor_grab(self, mode).map_err(|err| err.to_string())
    }

    fn set_cursor_visible(&self, visible: bool) {
        Window::set_cursor_visible(self, visible);
    }

    // Browsers restore the original pointer position automatically on unlock.
    #[cfg(not(target_arch = "wasm32"))]
    fn restore_cursor(&self, logical: glam::Vec2) {
        let _ = self.set_cursor_position(winit::dpi::LogicalPosition::new(logical.x, logical.y));
    }
}

/// Pure OS/Web pointer-lock state machine handling `Locked -> Confined` fallback, focus loss,
/// `Escape` unlock, Director `Tab` override, click re-acquire consumption, and warp-spike suppression (`REN-13`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerLockController {
    focused: bool,
    gameplay_wants_capture: bool,
    director_active: bool,
    look_origin: Option<glam::Vec2>,
    awaiting_click_reacquire: bool,
    pending_web_lock: bool,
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
            look_origin: None,
            awaiting_click_reacquire: false,
            pending_web_lock: false,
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

    /// Whether an asynchronous browser `requestPointerLock()` is currently awaiting
    /// `pointerlockchange` or `pointerlockerror` (`REN-13`).
    #[must_use]
    pub const fn is_pending_web_lock(&self) -> bool {
        self.pending_web_lock
    }

    /// Synchronize capture state against gameplay's `wants_pointer_capture()` and Director Mode.
    pub fn sync(
        &mut self,
        target: &impl CursorGrabTarget,
        gameplay_wants_capture: bool,
        director_active: bool,
    ) {
        self.sync_look(target, gameplay_wants_capture, director_active, None);
    }

    fn sync_callback(&mut self, target: &impl CursorGrabTarget, callback: &impl FrameCallback) {
        self.sync_look(
            target,
            callback.wants_pointer_capture(),
            callback.is_director_active(),
            callback.director_look_origin(),
        );
    }

    // The callback owns hit testing. A right-button press over a panel must never
    // turn into a camera gesture just because the pointer later leaves the panel.
    fn sync_look(
        &mut self,
        target: &impl CursorGrabTarget,
        gameplay_wants_capture: bool,
        director_active: bool,
        origin: Option<glam::Vec2>,
    ) {
        let origin = origin.filter(|_| director_active && self.focused);
        let start = self.look_origin.is_none() && origin.is_some();
        if self.look_origin.is_some() != origin.is_some()
            || self.gameplay_wants_capture != gameplay_wants_capture
        {
            self.awaiting_click_reacquire = false;
        }
        self.gameplay_wants_capture = gameplay_wants_capture;
        self.director_active = director_active;
        let previous = self.look_origin;
        self.look_origin = origin;
        self.apply_desired_state_inner(target, start);
        if let Some(position) = previous
            && origin.is_none()
            && !self.is_grabbed()
        {
            target.restore_cursor(position);
        }
    }

    fn wants_lock(&self) -> bool {
        if self.director_active {
            self.look_origin.is_some()
        } else {
            self.gameplay_wants_capture
        }
    }

    /// Handle `WindowEvent::Focused(focused)`.
    pub fn on_focus_changed(&mut self, target: &impl CursorGrabTarget, focused: bool) {
        self.focused = focused;
        if !focused {
            self.pending_web_lock = false;
            if self.gameplay_wants_capture {
                self.awaiting_click_reacquire = true;
            }
        }
        self.apply_desired_state(target);
        if !focused && let Some(position) = self.look_origin.take() {
            target.restore_cursor(position);
        }
    }

    /// Handle a non-repeat `KeyCode::Escape` press: releases active capture and waits for click re-acquire.
    pub fn on_escape_pressed(&mut self, target: &impl CursorGrabTarget) {
        if self.is_grabbed() || self.pending_web_lock {
            self.pending_web_lock = false;
            self.awaiting_click_reacquire = true;
            self.apply_desired_state(target);
        }
    }

    /// Handle browser `document` `"pointerlockchange"` event (`REN-13`).
    pub fn on_web_pointer_lock_change(
        &mut self,
        target: &impl CursorGrabTarget,
        locked_to_canvas: bool,
    ) {
        self.pending_web_lock = false;
        if locked_to_canvas {
            if !self.focused || !self.wants_lock() || self.awaiting_click_reacquire {
                let _ = target.set_cursor_grab(CursorGrabMode::None);
                target.set_cursor_visible(true);
                self.grabbed_mode = CursorGrabMode::None;
                self.suppress_next_motion_spike = false;
            } else {
                self.grabbed_mode = CursorGrabMode::Locked;
                self.awaiting_click_reacquire = false;
                self.suppress_next_motion_spike = true;
                target.set_cursor_visible(false);
            }
        } else {
            self.grabbed_mode = CursorGrabMode::None;
            self.suppress_next_motion_spike = false;
            target.set_cursor_visible(true);
            if self.wants_lock() {
                self.awaiting_click_reacquire = true;
            }
        }
    }

    /// Handle browser `document` `"pointerlockerror"` event (e.g. Chromium's post-`Escape`
    /// security cooldown rejection) (`REN-13`).
    pub fn on_web_pointer_lock_error(&mut self, target: &impl CursorGrabTarget) {
        self.pending_web_lock = false;
        self.grabbed_mode = CursorGrabMode::None;
        self.suppress_next_motion_spike = false;
        target.set_cursor_visible(true);
        if self.wants_lock() {
            self.awaiting_click_reacquire = true;
        }
    }

    /// Asynchronous browser left-click pointer-lock request: enters `pending_web_lock` until
    /// `on_web_pointer_lock_change` or `on_web_pointer_lock_error` settles (`REN-13`).
    pub fn on_web_left_click_pressed(&mut self, target: &impl CursorGrabTarget) -> bool {
        if self.focused && self.gameplay_wants_capture && !self.director_active {
            return self.request_web_lock(target);
        }
        false
    }

    fn request_web_lock(&mut self, target: &impl CursorGrabTarget) -> bool {
        if !self.is_grabbed() && !self.pending_web_lock {
            if target.set_cursor_grab(CursorGrabMode::Locked).is_ok() {
                self.pending_web_lock = true;
                self.awaiting_click_reacquire = false;
                self.grabbed_mode = CursorGrabMode::None;
                return true;
            }
            self.pending_web_lock = false;
            self.awaiting_click_reacquire = true;
            return false;
        }
        false
    }

    /// Handle `MouseButton::Left` press. Returns `true` if the click was consumed to re-acquire capture
    /// (preventing a misfired weapon action when clicking back into the window).
    pub fn on_left_click_pressed(&mut self, target: &impl CursorGrabTarget) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.on_web_left_click_pressed(target)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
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
        let should_grab = self.focused && self.wants_lock() && !self.awaiting_click_reacquire;

        if !self.is_grabbed() && should_grab {
            // On wasm32, winit's `set_cursor_grab(Locked)` calls `requestPointerLock()` and
            // returns `Ok(())` unconditionally even outside a user gesture; defer non-gesture
            // acquisition to a click so the browser never rejects silently.
            #[cfg(target_arch = "wasm32")]
            if from_user_gesture {
                self.request_web_lock(target);
            } else if !self.pending_web_lock {
                self.grabbed_mode = CursorGrabMode::None;
                target.set_cursor_visible(true);
                self.awaiting_click_reacquire = true;
                self.suppress_next_motion_spike = false;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let _ = from_user_gesture;

            #[cfg(not(target_arch = "wasm32"))]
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
            self.pending_web_lock = false;
            self.suppress_next_motion_spike = false;
        }
    }
}

/// RAII DOM listeners on `document` (`pointerlockchange`, `pointerlockerror`, `visibilitychange`)
/// and `window` (`blur`, `focus`), unregistered cleanly in `Drop` with zero `.forget()` leaks (`ARCH-1`, `REN-13`).
#[cfg(target_arch = "wasm32")]
struct BrowserDomListeners {
    document: web_sys::Document,
    win: web_sys::Window,
    lock_change: Rc<Cell<Option<bool>>>,
    lock_error: Rc<Cell<bool>>,
    focus_lost: Rc<Cell<bool>>,
    focus_restored: Rc<Cell<bool>>,
    on_lock_change: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::Event)>,
    on_lock_error: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::Event)>,
    on_visibility_change: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::Event)>,
    on_blur: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::Event)>,
    on_focus: wasm_bindgen::prelude::Closure<dyn FnMut(web_sys::Event)>,
}

#[cfg(target_arch = "wasm32")]
impl BrowserDomListeners {
    fn attach(window: Arc<Window>) -> Option<Self> {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::prelude::Closure;
        use winit::platform::web::WindowExtWebSys;

        let win = web_sys::window()?;
        let document = win.document()?;
        let canvas_el: web_sys::Element = window.canvas()?.into();

        let lock_change = Rc::new(Cell::new(None));
        let lock_error = Rc::new(Cell::new(false));
        let focus_lost = Rc::new(Cell::new(false));
        let focus_restored = Rc::new(Cell::new(false));

        let on_lock_change = {
            let doc = document.clone();
            let canvas_el = canvas_el.clone();
            let flag = Rc::clone(&lock_change);
            let win_ref = Arc::clone(&window);
            Closure::wrap(Box::new(move |_ev: web_sys::Event| {
                let locked = doc.pointer_lock_element().as_ref() == Some(&canvas_el);
                flag.set(Some(locked));
                win_ref.request_redraw();
            }) as Box<dyn FnMut(web_sys::Event)>)
        };
        let _ = document.add_event_listener_with_callback(
            "pointerlockchange",
            on_lock_change.as_ref().unchecked_ref(),
        );

        let on_lock_error = {
            let flag = Rc::clone(&lock_error);
            let win_ref = Arc::clone(&window);
            Closure::wrap(Box::new(move |_ev: web_sys::Event| {
                flag.set(true);
                win_ref.request_redraw();
            }) as Box<dyn FnMut(web_sys::Event)>)
        };
        let _ = document.add_event_listener_with_callback(
            "pointerlockerror",
            on_lock_error.as_ref().unchecked_ref(),
        );

        let on_visibility_change = {
            let doc = document.clone();
            let canvas_el = canvas_el.clone();
            let lost = Rc::clone(&focus_lost);
            let restored = Rc::clone(&focus_restored);
            let win_ref = Arc::clone(&window);
            Closure::wrap(Box::new(move |_ev: web_sys::Event| {
                if doc.hidden() {
                    restored.set(false);
                    lost.set(true);
                } else if doc.has_focus().unwrap_or(false)
                    && doc.active_element().as_ref() == Some(&canvas_el)
                {
                    lost.set(false);
                    restored.set(true);
                    win_ref.request_redraw();
                }
            }) as Box<dyn FnMut(web_sys::Event)>)
        };
        let _ = document.add_event_listener_with_callback(
            "visibilitychange",
            on_visibility_change.as_ref().unchecked_ref(),
        );

        let on_blur = {
            let lost = Rc::clone(&focus_lost);
            let restored = Rc::clone(&focus_restored);
            Closure::wrap(Box::new(move |_ev: web_sys::Event| {
                restored.set(false);
                lost.set(true);
            }) as Box<dyn FnMut(web_sys::Event)>)
        };
        let _ = win.add_event_listener_with_callback("blur", on_blur.as_ref().unchecked_ref());

        let on_focus = {
            let doc = document.clone();
            let canvas_el = canvas_el.clone();
            let lost = Rc::clone(&focus_lost);
            let restored = Rc::clone(&focus_restored);
            let win_ref = Arc::clone(&window);
            Closure::wrap(Box::new(move |_ev: web_sys::Event| {
                if !doc.hidden() && doc.active_element().as_ref() == Some(&canvas_el) {
                    lost.set(false);
                    restored.set(true);
                    win_ref.request_redraw();
                }
            }) as Box<dyn FnMut(web_sys::Event)>)
        };
        let _ = win.add_event_listener_with_callback("focus", on_focus.as_ref().unchecked_ref());

        Some(Self {
            document,
            win,
            lock_change,
            lock_error,
            focus_lost,
            focus_restored,
            on_lock_change,
            on_lock_error,
            on_visibility_change,
            on_blur,
            on_focus,
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for BrowserDomListeners {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.document.remove_event_listener_with_callback(
            "pointerlockchange",
            self.on_lock_change.as_ref().unchecked_ref(),
        );
        let _ = self.document.remove_event_listener_with_callback(
            "pointerlockerror",
            self.on_lock_error.as_ref().unchecked_ref(),
        );
        let _ = self.document.remove_event_listener_with_callback(
            "visibilitychange",
            self.on_visibility_change.as_ref().unchecked_ref(),
        );
        let _ = self
            .win
            .remove_event_listener_with_callback("blur", self.on_blur.as_ref().unchecked_ref());
        let _ = self
            .win
            .remove_event_listener_with_callback("focus", self.on_focus.as_ref().unchecked_ref());
    }
}

/// Surface a fatal browser boot/surface error to `console.error`,
/// `globalThis.__MYCELIUM_BOOT_ERROR`, and `#mycelium-boot-overlay` (`role="alert"`).
#[cfg(target_arch = "wasm32")]
pub fn report_browser_fatal_error(msg: &str) {
    use wasm_bindgen::JsCast;
    web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(msg));
    let global = js_sys::global();
    let _ = js_sys::Reflect::set(
        &global,
        &"__MYCELIUM_BOOT_ERROR".into(),
        &wasm_bindgen::JsValue::from_str(msg),
    );
    if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
        if let Some(overlay) = doc.get_element_by_id("mycelium-boot-overlay") {
            let _ = overlay.remove_attribute("hidden");
            let _ = overlay.set_attribute("role", "alert");
            if let Ok(html_el) = overlay.clone().dyn_into::<web_sys::HtmlElement>() {
                let _ = html_el.style().set_property("display", "flex");
            }
            let existing = overlay.class_name();
            if !existing.split_whitespace().any(|c| c == "error") {
                let next = if existing.is_empty() {
                    "error".to_string()
                } else {
                    format!("{existing} error")
                };
                overlay.set_class_name(&next);
            }
        }
        if let Some(status) = doc.get_element_by_id("mycelium-boot-status") {
            status.set_text_content(Some(msg));
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn report_web_surface_fatal_error(msg: &str) {
    report_browser_fatal_error(msg);
}

#[cfg(target_arch = "wasm32")]
type PendingBridgeSlot = Rc<RefCell<Option<Result<RenderBridge, String>>>>;

/// `winit::application::ApplicationHandler` driving [`RenderBridge`], [`PointerLockController`], and [`FrameCallback`].
pub struct WindowRunner<C: FrameCallback> {
    config: WindowConfig,
    callback: C,
    window: Option<Arc<Window>>,
    bridge: Option<RenderBridge>,
    pointer_lock: PointerLockController,
    last_frame: Instant,
    init_error: Option<String>,
    pending_resize: Option<(u32, u32, f32)>,
    redraw_queued: bool,
    #[cfg(target_arch = "wasm32")]
    pending_bridge: Option<PendingBridgeSlot>,
    #[cfg(target_arch = "wasm32")]
    dom_listeners: Option<BrowserDomListeners>,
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
            pending_resize: None,
            redraw_queued: false,
            #[cfg(target_arch = "wasm32")]
            pending_bridge: None,
            #[cfg(target_arch = "wasm32")]
            dom_listeners: None,
        }
    }

    #[must_use]
    pub fn take_error(&mut self) -> Option<String> {
        self.init_error.take()
    }

    #[cfg(target_arch = "wasm32")]
    fn drain_dom_listeners(&mut self) {
        let Some(listeners) = &self.dom_listeners else {
            return;
        };
        let lock_change = listeners.lock_change.take();
        let lock_error = listeners.lock_error.replace(false);
        let focus_lost = listeners.focus_lost.replace(false);
        let focus_restored = listeners.focus_restored.replace(false);

        if let Some(window) = &self.window {
            if let Some(locked) = lock_change {
                self.pointer_lock
                    .on_web_pointer_lock_change(window.as_ref(), locked);
            }
            if lock_error {
                self.pointer_lock.on_web_pointer_lock_error(window.as_ref());
            }
            if focus_lost {
                self.pointer_lock.on_focus_changed(window.as_ref(), false);
            } else if focus_restored {
                self.pointer_lock.on_focus_changed(window.as_ref(), true);
            }
        }
        if focus_lost {
            self.callback
                .on_window_event(self.bridge.as_mut(), &WindowEvent::Focused(false));
        } else if focus_restored {
            self.callback
                .on_window_event(self.bridge.as_mut(), &WindowEvent::Focused(true));
        }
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
                if let Some((w, h, s)) = self.pending_resize.take() {
                    bridge.resize(w, h, s);
                } else if let Some(window) = &self.window {
                    let (w, h, s) = crate::device::resolve_window_physical_size(
                        window,
                        (self.config.width, self.config.height),
                    );
                    if bridge.surface_physical_size() != Some((w, h)) {
                        bridge.resize(w, h, s);
                    }
                }
                self.callback.on_init(&mut bridge);
                if let Some(window) = &self.window {
                    self.pointer_lock
                        .sync_callback(window.as_ref(), &self.callback);
                }
                self.bridge = Some(bridge);
                self.last_frame = Instant::now();
                if let Some(window) = &self.window
                    && !self.redraw_queued
                {
                    self.redraw_queued = true;
                    window.request_redraw();
                }
            }
            Err(err) => {
                report_web_surface_fatal_error(&err);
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
        let mut attrs = Window::default_attributes()
            .with_title(self.config.title.clone())
            .with_resizable(self.config.resizable);

        #[cfg(not(target_arch = "wasm32"))]
        {
            attrs = attrs.with_inner_size(LogicalSize::new(self.config.width, self.config.height));
        }

        #[cfg(target_arch = "wasm32")]
        let mut appended_canvas = false;
        #[cfg(target_arch = "wasm32")]
        {
            use wasm_bindgen::JsCast;
            use winit::platform::web::WindowAttributesExtWebSys;
            if !self.config.resizable {
                attrs =
                    attrs.with_inner_size(LogicalSize::new(self.config.width, self.config.height));
            }
            attrs = attrs.with_prevent_default(true).with_focusable(true);
            let canvas = web_sys::window()
                .and_then(|w| w.document())
                .and_then(|d| d.get_element_by_id("mycelium-canvas"))
                .and_then(|el| el.dyn_into::<web_sys::HtmlCanvasElement>().ok());
            if let Some(canvas) = canvas {
                attrs = attrs.with_canvas(Some(canvas));
            } else {
                appended_canvas = true;
                attrs = attrs.with_append(true);
            }
        }

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                let msg = format!("failed to create window: {err}");
                #[cfg(target_arch = "wasm32")]
                report_web_surface_fatal_error(&msg);
                self.init_error = Some(msg);
                event_loop.exit();
                return;
            }
        };

        #[cfg(target_arch = "wasm32")]
        if appended_canvas {
            use winit::platform::web::WindowExtWebSys;
            if let Some(canvas) = window.canvas() {
                canvas.set_id("mycelium-canvas");
                let _ = canvas.style().set_property("display", "block");
                let _ = canvas.style().set_property("width", "100%");
                let _ = canvas.style().set_property("height", "100%");
            }
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            match RenderBridge::new_windowed(
                Arc::clone(&window),
                self.config.vsync,
                self.config.chunk_size,
            ) {
                Ok(mut bridge) => {
                    self.callback.on_init(&mut bridge);
                    self.pointer_lock
                        .sync_callback(window.as_ref(), &self.callback);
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
            self.dom_listeners = BrowserDomListeners::attach(Arc::clone(&window));
            let slot: PendingBridgeSlot = Rc::new(RefCell::new(None));
            let slot_clone = Rc::clone(&slot);
            let win_clone = Arc::clone(&window);
            let win_notify = Arc::clone(&window);
            let vsync = self.config.vsync;
            let chunk_size = self.config.chunk_size;
            wasm_bindgen_futures::spawn_local(async move {
                let res = RenderBridge::new_windowed_async(win_clone, vsync, chunk_size).await;
                *slot_clone.borrow_mut() = Some(res);
                win_notify.request_redraw();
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
        #[cfg(target_arch = "wasm32")]
        self.drain_dom_listeners();

        if is_audio_unlock_gesture(&event)
            && let Some(bridge) = &mut self.bridge
        {
            bridge.unlock_web_audio();
        }
        if let Some(window) = &self.window {
            match &event {
                WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. }
                    if self.pointer_lock.look_origin.is_some()
                        && self.pointer_lock.is_grabbed() =>
                {
                    return;
                }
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
                    button: button @ (MouseButton::Left | MouseButton::Right),
                    ..
                } => {
                    focus_web_canvas(window.as_ref());
                    #[cfg(target_arch = "wasm32")]
                    self.pointer_lock.on_focus_changed(window.as_ref(), true);
                    if *button == MouseButton::Left
                        && self.pointer_lock.on_left_click_pressed(window.as_ref())
                    {
                        return;
                    }
                }
                _ => {}
            }
        }

        self.callback.on_window_event(self.bridge.as_mut(), &event);

        if let Some(window) = &self.window {
            self.pointer_lock
                .sync_callback(window.as_ref(), &self.callback);
        }

        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if size.width > 0
                    && size.height > 0
                    && let Some(window) = &self.window
                {
                    let scale = (window.scale_factor() as f32).clamp(0.25, 8.0);
                    if let Some(bridge) = &mut self.bridge {
                        bridge.resize(size.width, size.height, scale);
                    } else {
                        self.pending_resize = Some((size.width, size.height, scale));
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let Some(window) = &self.window {
                    let scale = (scale_factor as f32).clamp(0.25, 8.0);
                    let (w, h, _) = crate::device::resolve_window_physical_size(
                        window,
                        (self.config.width, self.config.height),
                    );
                    if let Some(bridge) = &mut self.bridge {
                        bridge.resize(w, h, scale);
                    } else {
                        self.pending_resize = Some((w, h, scale));
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw_queued = false;
                #[cfg(target_arch = "wasm32")]
                self.poll_pending_bridge(event_loop);

                let now = Instant::now();
                let dt = (now - self.last_frame).as_secs_f32().clamp(0.0, 0.25);
                self.last_frame = now;
                if let Some(bridge) = &mut self.bridge {
                    if !bridge.presentation_paused {
                        bridge.elapsed_seconds += f64::from(dt);
                    }
                    bridge.frame_time_ms = (dt * 1000.0).max(0.01);
                    if !self.callback.on_frame(bridge, dt) {
                        event_loop.exit();
                        return;
                    }
                    if let Some(window) = &self.window {
                        self.pointer_lock
                            .sync_callback(window.as_ref(), &self.callback);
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
        #[cfg(target_arch = "wasm32")]
        self.drain_dom_listeners();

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

        // Stay in `ControlFlow::Wait` and coalesce `request_redraw()` so high-frequency DOM
        // pointermove events never cancel/re-schedule `requestAnimationFrame` (`REN-13`, `D-25`).
        if self.bridge.is_some()
            && !self.redraw_queued
            && let Some(window) = &self.window
        {
            self.redraw_queued = true;
            window.request_redraw();
        }
    }
}

fn focus_web_canvas(window: &Window) {
    #[cfg(target_arch = "wasm32")]
    {
        use winit::platform::web::WindowExtWebSys;
        if let Some(canvas) = window.canvas() {
            let _ = canvas.focus();
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = window;
}

fn is_key_audio_unlock_gesture(
    physical_key: PhysicalKey,
    state: ElementState,
    repeat: bool,
) -> bool {
    state.is_pressed() && !repeat && !matches!(physical_key, PhysicalKey::Code(KeyCode::Escape))
}

/// Returns `true` when `event` represents a browser user-activation gesture that can unlock
/// Web Audio (non-repeat non-`Escape` `KeyboardInput` press, `MouseInput` press, or
/// `TouchPhase::Started`) (`CAP-4`).
fn is_audio_unlock_gesture(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::KeyboardInput { event: key_ev, .. }
            if is_key_audio_unlock_gesture(key_ev.physical_key, key_ev.state, key_ev.repeat)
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
        restored: Cell<Option<glam::Vec2>>,
        mode: Cell<CursorGrabMode>,
        grab_calls: RefCell<Vec<CursorGrabMode>>,
    }

    impl MockTarget {
        fn new(allow_locked: bool, allow_confined: bool) -> Self {
            Self {
                allow_locked: Cell::new(allow_locked),
                allow_confined: Cell::new(allow_confined),
                visible: Cell::new(true),
                restored: Cell::new(None),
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

        fn restore_cursor(&self, logical: glam::Vec2) {
            assert_eq!(self.mode.get(), CursorGrabMode::None);
            self.restored.set(Some(logical));
        }
    }

    #[test]
    fn paused_director_only_grabs_during_look_and_restores_pointer_on_release_and_blur() {
        let target = MockTarget::new(true, true);
        let mut ctrl = PointerLockController::new();
        ctrl.sync(&target, true, false);
        ctrl.sync(&target, false, true);
        assert!(!ctrl.on_left_click_pressed(&target));
        let cursor = glam::Vec2::new(137.5, 286.0);
        ctrl.sync_look(&target, false, true, Some(cursor));
        assert!(!target.visible.get());
        assert!(ctrl.is_grabbed());
        ctrl.sync_look(&target, false, true, None);
        assert!(target.visible.get());
        assert_eq!(target.restored.take(), Some(cursor));
        ctrl.sync_look(&target, false, true, Some(cursor));
        ctrl.on_focus_changed(&target, false);
        assert_eq!(target.restored.take(), Some(cursor));
        ctrl.on_focus_changed(&target, true);
        assert!(target.visible.get());
        assert!(!ctrl.is_grabbed());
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

    #[test]
    fn web_pointer_lock_waits_for_pointerlockchange_and_recovers_from_pointerlockerror() {
        let target = MockTarget::new(true, true);
        let mut ctrl = PointerLockController::new();
        // Start with gameplay wanting capture, awaiting browser user gesture.
        ctrl.gameplay_wants_capture = true;
        ctrl.awaiting_click_reacquire = true;

        // 1. User left-clicks canvas -> enters `pending_web_lock` (not yet `Locked`), consumes click.
        assert!(ctrl.on_web_left_click_pressed(&target));
        assert!(ctrl.is_pending_web_lock());
        assert!(!ctrl.is_grabbed());

        // Intermediate duplicate click while lock request is in-flight is NOT consumed again.
        assert!(!ctrl.on_web_left_click_pressed(&target));
        assert!(ctrl.is_pending_web_lock());

        // 2. Browser fires `pointerlockchange` with `locked_to_canvas = true` -> transitions to Locked.
        ctrl.on_web_pointer_lock_change(&target, true);
        assert!(!ctrl.is_pending_web_lock());
        assert!(ctrl.is_grabbed());
        assert_eq!(ctrl.grabbed_mode(), CursorGrabMode::Locked);
        assert!(!target.visible.get());
        assert_eq!(ctrl.filter_mouse_motion(400.0, 0.0), None);

        // 3. Browser-intercepted Escape fires `pointerlockchange(false)` -> releases cleanly.
        ctrl.on_web_pointer_lock_change(&target, false);
        assert!(!ctrl.is_grabbed());
        assert!(ctrl.is_awaiting_click_reacquire());
        assert!(target.visible.get());

        // 4. Chromium post-Escape cooldown fires `pointerlockerror` after click -> recovers cleanly.
        assert!(ctrl.on_web_left_click_pressed(&target));
        assert!(ctrl.is_pending_web_lock());
        ctrl.on_web_pointer_lock_error(&target);
        assert!(!ctrl.is_pending_web_lock());
        assert!(!ctrl.is_grabbed());
        assert!(ctrl.is_awaiting_click_reacquire());
        assert!(target.visible.get());

        // 5. Race: user presses Tab for Director Mode while lock request is in-flight,
        // then `pointerlockchange(true)` arrives -> must immediately release grab & show cursor.
        assert!(ctrl.on_web_left_click_pressed(&target));
        assert!(ctrl.is_pending_web_lock());
        ctrl.director_active = true;
        ctrl.on_web_pointer_lock_change(&target, true);
        assert!(!ctrl.is_pending_web_lock());
        assert!(!ctrl.is_grabbed());
        assert_eq!(target.mode.get(), CursorGrabMode::None);
        assert!(target.visible.get());
    }

    #[test]
    fn audio_unlock_gesture_ignores_escape_and_repeats() {
        assert!(!is_key_audio_unlock_gesture(
            PhysicalKey::Code(KeyCode::Escape),
            ElementState::Pressed,
            false
        ));
        assert!(!is_key_audio_unlock_gesture(
            PhysicalKey::Code(KeyCode::Space),
            ElementState::Pressed,
            true
        ));
        assert!(!is_key_audio_unlock_gesture(
            PhysicalKey::Code(KeyCode::Space),
            ElementState::Released,
            false
        ));
        assert!(is_key_audio_unlock_gesture(
            PhysicalKey::Code(KeyCode::Space),
            ElementState::Pressed,
            false
        ));
        assert!(is_audio_unlock_gesture(&WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Left,
        }));
    }
}
