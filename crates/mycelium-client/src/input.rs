//! Named actions: raw keyboard, mouse and controller input mapped through a
//! bindings table, merged with programmatically injected presses, and
//! sampled once per fixed step.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sgl_2d::canvas::fit_fractional;
use sgl_core::math::Vec2;
use sgl_input::{Axis, Button};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

/// A stick half-axis below this magnitude reads as zero.
const AXIS_DEADZONE: f32 = 0.2;
/// An analog trigger below this pull reads as zero.
const TRIGGER_DEADZONE: f32 = 0.05;
/// A stick half-axis or analog trigger at or past this magnitude holds its action.
const AXIS_HOLD: f32 = 0.5;

/// Which half of a stick axis a binding reads. Stick Y is positive up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AxisDir {
    Positive,
    Negative,
}

/// One physical input bound to an action. Controller bindings match every
/// connected controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Binding {
    /// A keyboard key by physical position (`KeyCode::KeyW` is W on QWERTY).
    Key(KeyCode),
    Mouse(MouseButton),
    PadButton(Button),
    /// Half of a stick axis: its value is the action's analog value, and it
    /// holds the action from half deflection.
    PadAxis(Axis, AxisDir),
}

/// Action name to the inputs that drive it. Plain data: build it however
/// the app likes and replace it with [`Input::set_bindings`] at any time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bindings {
    pub actions: BTreeMap<String, Vec<Binding>>,
}

impl Bindings {
    /// Add `binding` to `action`.
    #[must_use]
    pub fn bind(mut self, action: impl Into<String>, binding: Binding) -> Self {
        self.actions.entry(action.into()).or_default().push(binding);
        self
    }

    /// Build bindings from action names to binding names (see
    /// [`Binding::from_name`]). Every action is kept, even one whose names
    /// are all unknown. The second value describes each unknown name.
    pub fn from_names(actions: &BTreeMap<String, Vec<String>>) -> (Self, Vec<String>) {
        let mut bindings = Self::default();
        let mut unknown = Vec::new();
        for (action, names) in actions {
            let list = bindings.actions.entry(action.clone()).or_default();
            for name in names {
                match Binding::from_name(name) {
                    Some(binding) => list.push(binding),
                    None => unknown.push(format!("action `{action}`: unknown binding `{name}`")),
                }
            }
        }
        (bindings, unknown)
    }
}

impl Binding {
    /// The binding a name stands for, or `None` for an unknown name.
    ///
    /// - Keys use the W3C `KeyboardEvent.code` names: `KeyA`..`KeyZ`,
    ///   `Digit0`..`Digit9`, `F1`..`F12`, `ArrowUp`, `ArrowDown`,
    ///   `ArrowLeft`, `ArrowRight`, `Space`, `Enter`, `Escape`, `Tab`,
    ///   `Backspace`, `ShiftLeft`, `ShiftRight`, `ControlLeft`,
    ///   `ControlRight`, `AltLeft`, `AltRight`, `Minus`, `Equal`, `Comma`,
    ///   `Period`, `Slash`.
    /// - Mouse: `MouseLeft`, `MouseRight`, `MouseMiddle`, `MouseBack`,
    ///   `MouseForward`.
    /// - Controller buttons: `PadSouth`, `PadEast`, `PadWest`, `PadNorth`,
    ///   `PadDPadUp`, `PadDPadDown`, `PadDPadLeft`, `PadDPadRight`,
    ///   `PadLeftTrigger`, `PadRightTrigger` (bumpers), `PadLeftTrigger2`,
    ///   `PadRightTrigger2`, `PadLeftThumb`, `PadRightThumb`, `PadSelect`,
    ///   `PadStart`, `PadMode`.
    /// - Stick directions: `LeftStickUp`, `LeftStickDown`, `LeftStickLeft`,
    ///   `LeftStickRight`, and the same for `RightStick`.
    /// - Analog triggers (`0..=1`): `LeftTrigger`, `RightTrigger`.
    pub fn from_name(name: &str) -> Option<Self> {
        if let Some(key) = key_from_name(name) {
            return Some(Self::Key(key));
        }
        let binding = match name {
            "MouseLeft" => Self::Mouse(MouseButton::Left),
            "MouseRight" => Self::Mouse(MouseButton::Right),
            "MouseMiddle" => Self::Mouse(MouseButton::Middle),
            "MouseBack" => Self::Mouse(MouseButton::Back),
            "MouseForward" => Self::Mouse(MouseButton::Forward),
            "PadSouth" => Self::PadButton(Button::South),
            "PadEast" => Self::PadButton(Button::East),
            "PadWest" => Self::PadButton(Button::West),
            "PadNorth" => Self::PadButton(Button::North),
            "PadDPadUp" => Self::PadButton(Button::DPadUp),
            "PadDPadDown" => Self::PadButton(Button::DPadDown),
            "PadDPadLeft" => Self::PadButton(Button::DPadLeft),
            "PadDPadRight" => Self::PadButton(Button::DPadRight),
            "PadLeftTrigger" => Self::PadButton(Button::LeftTrigger),
            "PadRightTrigger" => Self::PadButton(Button::RightTrigger),
            "PadLeftTrigger2" => Self::PadButton(Button::LeftTrigger2),
            "PadRightTrigger2" => Self::PadButton(Button::RightTrigger2),
            "PadLeftThumb" => Self::PadButton(Button::LeftThumb),
            "PadRightThumb" => Self::PadButton(Button::RightThumb),
            "PadSelect" => Self::PadButton(Button::Select),
            "PadStart" => Self::PadButton(Button::Start),
            "PadMode" => Self::PadButton(Button::Mode),
            "LeftStickUp" => Self::PadAxis(Axis::LeftStickY, AxisDir::Positive),
            "LeftStickDown" => Self::PadAxis(Axis::LeftStickY, AxisDir::Negative),
            "LeftStickLeft" => Self::PadAxis(Axis::LeftStickX, AxisDir::Negative),
            "LeftStickRight" => Self::PadAxis(Axis::LeftStickX, AxisDir::Positive),
            "RightStickUp" => Self::PadAxis(Axis::RightStickY, AxisDir::Positive),
            "RightStickDown" => Self::PadAxis(Axis::RightStickY, AxisDir::Negative),
            "RightStickLeft" => Self::PadAxis(Axis::RightStickX, AxisDir::Negative),
            "RightStickRight" => Self::PadAxis(Axis::RightStickX, AxisDir::Positive),
            "LeftTrigger" => Self::PadAxis(Axis::LeftTrigger, AxisDir::Positive),
            "RightTrigger" => Self::PadAxis(Axis::RightTrigger, AxisDir::Positive),
            _ => return None,
        };
        Some(binding)
    }
}

fn key_from_name(name: &str) -> Option<KeyCode> {
    use KeyCode::*;
    const LETTERS: [KeyCode; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    const FUNCTION: [KeyCode; 12] = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
    if let Some(letter) = name.strip_prefix("Key")
        && let [c @ b'A'..=b'Z'] = letter.as_bytes()
    {
        return Some(LETTERS[usize::from(c - b'A')]);
    }
    if let Some(digit) = name.strip_prefix("Digit")
        && let [c @ b'0'..=b'9'] = digit.as_bytes()
    {
        return Some(DIGITS[usize::from(c - b'0')]);
    }
    if let Some(number) = name.strip_prefix('F')
        && !number.starts_with('0')
        && let Ok(n @ 1..=12) = number.parse::<usize>()
    {
        return Some(FUNCTION[n - 1]);
    }
    Some(match name {
        "ArrowUp" => ArrowUp,
        "ArrowDown" => ArrowDown,
        "ArrowLeft" => ArrowLeft,
        "ArrowRight" => ArrowRight,
        "Space" => Space,
        "Enter" => Enter,
        "Escape" => Escape,
        "Tab" => Tab,
        "Backspace" => Backspace,
        "ShiftLeft" => ShiftLeft,
        "ShiftRight" => ShiftRight,
        "ControlLeft" => ControlLeft,
        "ControlRight" => ControlRight,
        "AltLeft" => AltLeft,
        "AltRight" => AltRight,
        "Minus" => Minus,
        "Equal" => Equal,
        "Comma" => Comma,
        "Period" => Period,
        "Slash" => Slash,
        _ => return None,
    })
}

/// One action's state for one fixed step.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Action {
    /// Became held this step (or was tapped within it).
    pub pressed: bool,
    /// Stopped being held this step (or was tapped within it).
    pub released: bool,
    /// Held at the end of this step's input.
    pub held: bool,
    /// Analog strength in `0..=1`: 1 for a held button or injected press,
    /// the deflection for a stick half-axis.
    pub value: f32,
    /// Held or tapped this step by injected input alone, real input taking
    /// no part; on a release, last held by injected input alone.
    pub injected: bool,
}

/// Every action's state for one fixed step. Unknown actions read as idle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionState {
    actions: BTreeMap<String, Action>,
    pointer: Option<Vec2>,
    pointer_press: Option<Vec2>,
    pointer_motion: Vec2,
    pointer_captured: bool,
    unfocused: bool,
}

impl ActionState {
    /// Effective focus for this step. An editor driving injected input while
    /// real input is blocked owns focus independently of the physical window.
    pub fn focused(&self) -> bool {
        !self.unfocused
    }

    /// Cursor in logical canvas pixels (origin at the top left) for this step.
    /// Absent outside the canvas or while real input is unavailable.
    pub fn pointer(&self) -> Option<Vec2> {
        self.pointer
    }

    /// Logical canvas position of the first real left-button press this step.
    /// Absent for an outside press or a step with no physical press.
    pub fn pointer_press(&self) -> Option<Vec2> {
        self.pointer_press
    }

    /// Relative device motion accumulated since the last fixed step.
    pub fn pointer_motion(&self) -> Vec2 {
        self.pointer_motion
    }

    pub fn pointer_captured(&self) -> bool {
        self.pointer_captured
    }

    pub fn get(&self, action: &str) -> Action {
        self.actions.get(action).copied().unwrap_or_default()
    }

    pub fn pressed(&self, action: &str) -> bool {
        self.get(action).pressed
    }

    pub fn released(&self, action: &str) -> bool {
        self.get(action).released
    }

    pub fn held(&self, action: &str) -> bool {
        self.get(action).held
    }

    pub fn value(&self, action: &str) -> f32 {
        self.get(action).value
    }

    /// Every bound or injected action, by name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, Action)> {
        self.actions
            .iter()
            .map(|(name, action)| (name.as_str(), *action))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Digital {
    Key(KeyCode),
    Mouse(MouseButton),
    Pad(u32, Button),
}

/// Raw input collected between steps, the bindings, and injected presses.
#[derive(Debug, Default)]
pub struct Input {
    bindings: Bindings,
    /// Desktop logical pixels preserve a stationary cursor across DPI changes.
    window_cursor: Option<Vec2>,
    pointer: Option<Vec2>,
    pointer_press: Option<Vec2>,
    capture_pointer: bool,
    pointer_captured: bool,
    pointer_motion: Vec2,
    held: HashSet<Digital>,
    /// Digital inputs pressed since the last step, so taps between steps
    /// still register.
    pressed_since: HashSet<Digital>,
    axes: HashMap<(u32, Axis), f32>,
    injected_held: BTreeSet<String>,
    injected_since: BTreeSet<String>,
    /// Actions held for the next step only.
    injected_taps: BTreeSet<String>,
    /// Real input is ignored; injected input still works.
    real_blocked: bool,
    window_unfocused: bool,
    /// A release caused by blur must travel with the blur, even when the
    /// next step runs only after the window regains focus.
    lost_focus_since_step: bool,
    state: ActionState,
}

impl Input {
    /// Replace the bindings table. Takes effect at the next step.
    pub fn set_bindings(&mut self, bindings: Bindings) {
        self.bindings = bindings;
    }

    pub fn bindings(&self) -> &Bindings {
        &self.bindings
    }

    /// Hold `action` until [`inject_release`](Self::inject_release), merged
    /// with real input: the action is held while either holds it. The
    /// action need not be in the bindings table.
    pub fn inject_press(&mut self, action: &str) {
        if self.injected_held.insert(action.to_owned()) {
            self.injected_since.insert(action.to_owned());
        }
    }

    /// Stop holding an injected press, or cancel a tap no step has seen.
    /// A press and release before the next step still reports `pressed` and
    /// `released` in it.
    pub fn inject_release(&mut self, action: &str) {
        self.injected_held.remove(action);
        self.injected_taps.remove(action);
    }

    /// Hold `action` for exactly the next step, then release it.
    pub fn inject_tap(&mut self, action: &str) {
        self.injected_taps.insert(action.to_owned());
    }

    /// Ignore real keyboard, mouse and controller input (releasing what it
    /// holds now) while `blocked`; injected input works either way.
    pub fn block_real(&mut self, blocked: bool) {
        if blocked {
            self.release_all();
            self.pressed_since.clear();
        }
        self.real_blocked = blocked;
    }

    /// Whether real input is ignored.
    pub fn real_blocked(&self) -> bool {
        self.real_blocked
    }

    /// Request a hidden, grabbed cursor while the window can take real input.
    pub fn capture_pointer(&mut self, capture: bool) {
        if !capture {
            self.pointer_motion = Vec2::ZERO;
        }
        self.capture_pointer = capture;
    }

    pub(crate) fn wants_pointer_capture(&self) -> bool {
        self.capture_pointer && self.accepts_real()
    }

    /// The app's request alone, whether or not the window can take input.
    pub(crate) fn capture_requested(&self) -> bool {
        self.capture_pointer
    }

    pub(crate) fn set_pointer_captured(&mut self, captured: bool) {
        self.pointer_captured = captured;
        self.pointer_motion = Vec2::ZERO;
        self.pointer_press = None;
        self.cursor_left();
    }

    pub(crate) fn relative_pointer(&mut self, delta: Vec2) {
        if self.pointer_captured && self.wants_pointer_capture() {
            self.pointer_motion += delta;
        }
    }

    /// Apply a platform focus change, releasing held physical inputs on blur.
    pub fn set_window_focused(&mut self, focused: bool) {
        self.window_unfocused = !focused;
        if !focused {
            self.lost_focus_since_step = true;
            self.release_all();
        }
    }

    pub(crate) fn accepts_real(&self) -> bool {
        !self.real_blocked && !self.window_unfocused
    }

    /// The state the most recent step saw.
    pub fn actions(&self) -> &ActionState {
        &self.state
    }

    /// A key going down or up, as the platform reports it.
    pub fn key(&mut self, key: KeyCode, down: bool) {
        self.digital(Digital::Key(key), down);
    }

    /// Move the cursor in physical window pixels. Both sizes are in pixels,
    /// using the window surface and the game's logical canvas respectively.
    pub fn cursor_moved(
        &mut self,
        position: Vec2,
        window: (u32, u32),
        canvas: (u32, u32),
        scale_factor: f32,
    ) {
        if self.accepts_real() && !self.pointer_captured {
            self.window_cursor = Some(position / scale_factor);
            self.resize_pointer(window, canvas, scale_factor);
        }
    }

    pub(crate) fn resize_pointer(
        &mut self,
        window: (u32, u32),
        canvas: (u32, u32),
        scale_factor: f32,
    ) {
        self.pointer = self.window_cursor.and_then(|cursor| {
            if window.0 == 0 || window.1 == 0 || canvas.0 == 0 || canvas.1 == 0 {
                return None;
            }
            let rect = fit_fractional(window.0, window.1, canvas.0, canvas.1);
            let position = cursor * scale_factor;
            let x = position.x - rect.x;
            let y = position.y - rect.y;
            ((0.0..rect.width).contains(&x) && (0.0..rect.height).contains(&y)).then(|| {
                Vec2::new(
                    x / (rect.width / canvas.0 as f32),
                    y / (rect.height / canvas.1 as f32),
                )
            })
        });
    }

    /// The cursor left the window. A new motion event supplies its next position.
    pub fn cursor_left(&mut self) {
        self.window_cursor = None;
        self.pointer = None;
    }

    /// A mouse button going down or up, as the platform reports it.
    pub fn mouse(&mut self, button: MouseButton, down: bool) {
        self.digital(Digital::Mouse(button), down);
    }

    pub(crate) fn pad_button(&mut self, pad: u32, button: Button, down: bool) {
        self.digital(Digital::Pad(pad, button), down);
    }

    pub(crate) fn pad_axis(&mut self, pad: u32, axis: Axis, value: f32) {
        if self.accepts_real() {
            self.axes.insert((pad, axis), value);
        }
    }

    /// Forget a disconnected controller's held buttons and axes.
    pub(crate) fn pad_disconnected(&mut self, pad: u32) {
        self.held
            .retain(|d| !matches!(d, Digital::Pad(p, _) if *p == pad));
        self.axes.retain(|(p, _), _| *p != pad);
    }

    /// Release every real input (the window lost focus and will not report
    /// the releases). Injected presses are kept.
    fn release_all(&mut self) {
        self.cursor_left();
        self.pointer_press = None;
        self.pointer_motion = Vec2::ZERO;
        self.pressed_since
            .remove(&Digital::Mouse(MouseButton::Left));
        self.held.clear();
        self.axes.clear();
    }

    fn digital(&mut self, input: Digital, down: bool) {
        if !self.accepts_real() {
            return;
        }
        if down {
            if self.held.insert(input) {
                let first_press = self.pressed_since.insert(input);
                if input == Digital::Mouse(MouseButton::Left) && first_press {
                    self.pointer_press = self.pointer;
                }
            }
        } else {
            self.held.remove(&input);
        }
    }

    /// Sample every action for the next fixed step and clear the per-step
    /// edges.
    pub(crate) fn step(&mut self) -> &ActionState {
        let names: BTreeSet<String> = self
            .bindings
            .actions
            .keys()
            .chain(&self.injected_held)
            .chain(&self.injected_since)
            .chain(&self.injected_taps)
            .cloned()
            .collect();
        let mut actions = BTreeMap::new();
        for name in names {
            let bindings = self
                .bindings
                .actions
                .get(&name)
                .map_or(&[][..], Vec::as_slice);
            let injected_held =
                self.injected_held.contains(&name) || self.injected_taps.contains(&name);
            let injected_tapped = self.injected_since.contains(&name);
            let mut value: f32 = if injected_held { 1.0 } else { 0.0 };
            let (mut real_held, mut real_tapped) = (false, false);
            for binding in bindings {
                let (v, h, t) = self.read(*binding);
                value = value.max(v);
                real_held |= h;
                real_tapped |= t;
            }
            let held = injected_held || real_held;
            let tapped = injected_tapped || real_tapped;
            let previous = self.state.get(&name);
            let injected = if held || tapped {
                !(real_held || real_tapped)
            } else {
                previous.injected
            };
            actions.insert(
                name,
                Action {
                    pressed: !previous.held && (held || tapped),
                    released: (previous.held || tapped) && !held,
                    held,
                    value,
                    injected,
                },
            );
        }
        self.pressed_since.clear();
        self.injected_since.clear();
        self.injected_taps.clear();
        self.state = ActionState {
            actions,
            pointer: self.pointer,
            pointer_press: self.pointer_press.take(),
            pointer_motion: std::mem::take(&mut self.pointer_motion),
            pointer_captured: self.pointer_captured,
            unfocused: !self.real_blocked && (self.window_unfocused || self.lost_focus_since_step),
        };
        self.lost_focus_since_step = false;
        &self.state
    }

    /// A binding's `(value, held, pressed since the last step)`.
    fn read(&self, binding: Binding) -> (f32, bool, bool) {
        let digital = |matches: &dyn Fn(&Digital) -> bool| {
            let held = self.held.iter().any(matches);
            let tapped = self.pressed_since.iter().any(matches);
            (if held { 1.0 } else { 0.0 }, held, tapped)
        };
        match binding {
            Binding::Key(key) => digital(&|d| *d == Digital::Key(key)),
            Binding::Mouse(button) => digital(&|d| *d == Digital::Mouse(button)),
            Binding::PadButton(button) => {
                digital(&|d| matches!(d, Digital::Pad(_, b) if *b == button))
            }
            Binding::PadAxis(axis, dir) => {
                let value = self
                    .axes
                    .iter()
                    .filter(|((_, a), _)| *a == axis)
                    .map(|(_, v)| match dir {
                        AxisDir::Positive => *v,
                        AxisDir::Negative => -*v,
                    })
                    .fold(0.0_f32, f32::max)
                    .min(1.0);
                let deadzone = match axis {
                    Axis::LeftTrigger | Axis::RightTrigger => TRIGGER_DEADZONE,
                    _ => AXIS_DEADZONE,
                };
                let value = if value < deadzone { 0.0 } else { value };
                (value, value >= AXIS_HOLD, false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn relative_mouse_motion_is_consumed_once_and_blur_drops_pending_motion() {
        let mut input = Input::default();
        input.relative_pointer(Vec2::new(80., 0.));
        input.capture_pointer(true);
        input.set_pointer_captured(true);
        input.relative_pointer(Vec2::new(4., -1.));
        input.relative_pointer(Vec2::new(3., 2.));
        assert_eq!(input.step().pointer_motion(), Vec2::new(7., 1.));
        assert_eq!(input.step().pointer_motion(), Vec2::ZERO);
        input.relative_pointer(Vec2::new(20., 3.));
        input.set_window_focused(false);
        assert!(!input.wants_pointer_capture());
        assert_eq!(input.step().pointer_motion(), Vec2::ZERO);
        assert!(!input.actions().focused());
    }

    #[test]
    fn releasing_capture_restores_absolute_pointer_input() {
        let mut input = Input::default();
        input.capture_pointer(true);
        input.set_pointer_captured(true);
        input.cursor_moved(Vec2::new(12., 24.), (100, 100), (100, 100), 1.);
        assert_eq!(input.step().pointer(), None);
        input.relative_pointer(Vec2::new(70., 50.));
        input.capture_pointer(false);
        assert!(!input.wants_pointer_capture());
        input.set_pointer_captured(false);
        input.cursor_moved(Vec2::new(67., 23.), (100, 100), (100, 100), 1.);
        assert_eq!(input.step().pointer(), Some(Vec2::new(67., 23.)));
        assert_eq!(input.actions().pointer_motion(), Vec2::ZERO);
    }

    use super::*;

    #[test]
    fn pointer_follows_the_canvas_when_the_window_resizes_and_clears_on_input_loss() {
        let mut input = Input::default();
        let canvas = (320, 240);
        let cursor = Vec2::new(160., 75.);
        // A 2x image centred between 80-pixel bars on the left and right.
        input.cursor_moved(cursor, (800, 480), canvas, 1.);
        assert_eq!(input.step().pointer(), Some(Vec2::new(40., 37.5)));
        // Same physical position, now in the 80-pixel top bar.
        input.resize_pointer((640, 640), canvas, 1.);
        assert_eq!(input.step().pointer(), None);
        input.resize_pointer((640, 480), canvas, 1.);
        assert_eq!(input.step().pointer(), Some(Vec2::new(80., 37.5)));
        input.release_all();
        assert_eq!(input.step().pointer(), None);

        input.block_real(true);
        input.cursor_moved(cursor, (640, 480), canvas, 1.);
        input.block_real(false);
        assert_eq!(input.step().pointer(), None);
        input.cursor_moved(Vec2::new(0., 80.), (640, 640), canvas, 1.);
        assert_eq!(input.step().pointer(), Some(Vec2::ZERO));
        input.cursor_left();
        assert_eq!(input.step().pointer(), None);
        input.cursor_moved(Vec2::new(640., 80.), (640, 640), canvas, 1.);
        assert_eq!(input.step().pointer(), None, "right edge is outside");
    }

    #[test]
    fn pointer_preserves_desktop_position_across_a_display_scale_change() {
        let mut input = Input::default();
        let canvas = (400, 300);
        input.cursor_moved(Vec2::new(200., 75.), (400, 300), canvas, 1.);
        // The OS keeps the window the same size in desktop points and
        // doubles its backing pixels. No CursorMoved event is delivered.
        input.resize_pointer((800, 600), canvas, 2.);
        assert_eq!(input.step().pointer(), Some(Vec2::new(200., 75.)));
    }

    #[test]
    fn pointer_press_ignores_later_motion_and_expires_after_one_step() {
        let mut input = Input::default();
        let canvas = (100, 100);
        input.cursor_moved(Vec2::new(20., 30.), canvas, canvas, 1.);
        input.mouse(MouseButton::Left, true);
        input.mouse(MouseButton::Left, false);
        input.cursor_moved(Vec2::new(40., 50.), canvas, canvas, 1.);
        let state = input.step();
        assert_eq!(state.pointer(), Some(Vec2::new(40., 50.)));
        assert_eq!(state.pointer_press(), Some(Vec2::new(20., 30.)));
        assert_eq!(input.step().pointer_press(), None);

        input.mouse(MouseButton::Left, true);
        input.block_real(true);
        input.inject_tap("choose");
        let state = input.step();
        assert!(state.pressed("choose"));
        assert_eq!(state.pointer_press(), None);
    }

    fn jump_on_space() -> Input {
        let mut input = Input::default();
        input.set_bindings(Bindings::default().bind("jump", Binding::Key(KeyCode::Space)));
        input
    }

    #[test]
    fn a_bound_key_presses_holds_then_releases_its_action() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        let a = input.step().get("jump");
        assert!(a.pressed && a.held && !a.released);
        assert_eq!(a.value, 1.0);

        let a = input.step().get("jump");
        assert!(!a.pressed && a.held, "the press edge lasts one step");

        input.key(KeyCode::Space, false);
        let a = input.step().get("jump");
        assert!(a.released && !a.held && !a.pressed);
        assert_eq!(a.value, 0.0);

        input.key(KeyCode::Enter, true);
        assert_eq!(input.step().get("jump"), Action::default(), "unbound key");
    }

    #[test]
    fn a_tap_between_steps_reports_both_edges_once() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        input.key(KeyCode::Space, false);
        let a = input.step().get("jump");
        assert!(a.pressed && a.released && !a.held);
        assert_eq!(input.step().get("jump"), Action::default());
    }

    #[test]
    fn injected_presses_merge_with_real_input() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        input.inject_press("jump");
        assert!(input.step().pressed("jump"));

        // Releasing the key keeps the action held while the injection holds.
        input.key(KeyCode::Space, false);
        let a = input.step().get("jump");
        assert!(a.held && !a.released);

        input.inject_release("jump");
        assert!(input.step().released("jump"));

        // An injected tap on an unbound action registers once.
        input.inject_press("pause");
        input.inject_release("pause");
        let a = input.step().get("pause");
        assert!(a.pressed && a.released && !a.held);
        assert!(!input.step().pressed("pause"));
    }

    #[test]
    fn replacing_bindings_moves_the_action_to_the_new_inputs() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        assert!(input.step().held("jump"));

        input.set_bindings(Bindings::default().bind("jump", Binding::Mouse(MouseButton::Left)));
        assert!(input.step().released("jump"), "space no longer drives jump");
        input.mouse(MouseButton::Left, true);
        assert!(input.step().pressed("jump"));
    }

    #[test]
    fn controllers_merge_and_stick_half_axes_give_analog_values() {
        let mut input = Input::default();
        input.set_bindings(
            Bindings::default()
                .bind("fire", Binding::PadButton(Button::South))
                .bind(
                    "left",
                    Binding::PadAxis(Axis::LeftStickX, AxisDir::Negative),
                )
                .bind("left", Binding::Key(KeyCode::ArrowLeft)),
        );
        input.pad_button(0, Button::South, true);
        input.pad_button(1, Button::South, true);
        input.pad_button(0, Button::South, false);
        assert!(input.step().held("fire"), "pad 1 still holds fire");
        input.pad_disconnected(1);
        assert!(input.step().released("fire"));

        input.pad_axis(0, Axis::LeftStickX, -0.3);
        let a = input.step().get("left");
        assert!((a.value - 0.3).abs() < 1e-6 && !a.held);
        input.pad_axis(0, Axis::LeftStickX, 0.9);
        assert_eq!(input.step().value("left"), 0.0, "wrong direction");
        input.pad_axis(0, Axis::LeftStickX, -0.1);
        assert_eq!(input.step().value("left"), 0.0, "inside the deadzone");
        input.pad_axis(0, Axis::LeftStickX, -0.7);
        assert!(input.step().pressed("left"));
        input.key(KeyCode::ArrowLeft, true);
        assert_eq!(
            input.step().value("left"),
            1.0,
            "the strongest binding wins"
        );
    }

    #[test]
    fn bindings_built_from_names_drive_their_actions() {
        let names: BTreeMap<String, Vec<String>> = [
            ("jump", vec!["Space", "PadSouth", "Bogus"]),
            ("left", vec!["KeyA", "ArrowLeft", "LeftStickLeft"]),
            ("menu", vec!["F12", "F13", "Digit0", "MouseRight"]),
        ]
        .into_iter()
        .map(|(a, n)| (a.to_owned(), n.into_iter().map(str::to_owned).collect()))
        .collect();
        let (bindings, unknown) = Bindings::from_names(&names);
        assert_eq!(
            unknown,
            [
                "action `jump`: unknown binding `Bogus`",
                "action `menu`: unknown binding `F13`"
            ]
        );
        let mut input = Input::default();
        input.set_bindings(bindings);

        input.key(KeyCode::KeyA, true);
        input.pad_button(0, Button::South, true);
        input.key(KeyCode::Digit0, true);
        let state = input.step();
        assert!(state.held("left") && state.held("jump") && state.held("menu"));

        input.key(KeyCode::KeyA, false);
        input.pad_button(0, Button::South, false);
        input.key(KeyCode::Digit0, false);
        input.pad_axis(0, Axis::LeftStickX, -0.8);
        input.key(KeyCode::F12, true);
        let state = input.step();
        assert!(state.held("left"), "the stick pushed left holds `left`");
        assert!(state.released("jump"));
        assert!(state.held("menu"), "F12 is bound");

        input.pad_axis(0, Axis::LeftStickX, 0.0);
        input.key(KeyCode::F12, false);
        input.key(KeyCode::KeyD, true);
        input.mouse(MouseButton::Right, true);
        let state = input.step();
        assert!(!state.held("left"), "D is not bound");
        assert!(state.held("menu"));
    }

    #[test]
    fn a_tap_holds_its_action_for_exactly_one_step() {
        let mut input = jump_on_space();
        input.inject_tap("jump");
        let a = input.step().get("jump");
        assert!(a.pressed && a.held && a.injected);
        let a = input.step().get("jump");
        assert!(
            a.released && !a.held && a.injected,
            "released by the injection"
        );
        assert!(!input.step().held("jump"));
    }

    #[test]
    fn blocked_real_input_does_not_reach_actions_but_injected_input_does() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        assert!(input.step().held("jump"));
        input.block_real(true);
        assert!(
            input.step().released("jump"),
            "blocking lets go of real input"
        );
        input.key(KeyCode::Space, false);
        input.key(KeyCode::Space, true);
        let a = input.step().get("jump");
        assert!(!a.held && !a.pressed, "a real press while blocked");

        input.inject_press("jump");
        let a = input.step().get("jump");
        assert!(a.pressed && a.injected);
        input.inject_release("jump");
        assert!(input.step().released("jump"));

        input.block_real(false);
        input.key(KeyCode::Space, false);
        input.key(KeyCode::Space, true);
        let a = input.step().get("jump");
        assert!(a.pressed && !a.injected, "real input works again");
    }

    #[test]
    fn losing_focus_releases_real_input_but_keeps_injections() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        input.inject_press("pause");
        input.step();
        input.set_window_focused(false);
        input.set_window_focused(true);
        let state = input.step();
        assert!(state.released("jump"));
        assert!(state.held("pause"));
        assert!(
            !state.focused(),
            "the blur release and focus sample must travel together"
        );
        assert!(input.step().focused());
    }

    #[test]
    fn analog_triggers_report_smooth_values_and_hold_above_threshold() {
        let names: BTreeMap<String, Vec<String>> = [
            ("brake", vec!["LeftTrigger"]),
            ("throttle", vec!["RightTrigger"]),
        ]
        .into_iter()
        .map(|(a, n)| (a.to_owned(), n.into_iter().map(str::to_owned).collect()))
        .collect();
        let (bindings, unknown) = Bindings::from_names(&names);
        assert!(unknown.is_empty(), "{unknown:?}");
        let mut input = Input::default();
        input.set_bindings(bindings);

        // Below trigger deadzone reads zero.
        input.pad_axis(0, Axis::LeftTrigger, 0.02);
        assert_eq!(input.step().value("brake"), 0.0);

        // Light pull above trigger deadzone reports analog value without holding.
        input.pad_axis(0, Axis::LeftTrigger, 0.15);
        let a = input.step().get("brake");
        assert!((a.value - 0.15).abs() < 1e-6 && !a.held && !a.pressed);

        // Past hold threshold presses and holds while reporting exact pull.
        input.pad_axis(0, Axis::RightTrigger, 0.75);
        let a = input.step().get("throttle");
        assert!((a.value - 0.75).abs() < 1e-6 && a.pressed && a.held);

        // Disconnect clears trigger state cleanly.
        input.pad_disconnected(0);
        let state = input.step();
        assert_eq!(state.value("brake"), 0.0);
        assert!(state.released("throttle"));
    }
}
