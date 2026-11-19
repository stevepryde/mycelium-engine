//! Named actions: raw keyboard, mouse and controller input mapped through a
//! bindings table, merged with programmatically injected presses, and
//! sampled once per fixed step.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sgl_input::{Axis, Button};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

/// A stick half-axis below this magnitude reads as zero.
const AXIS_DEADZONE: f32 = 0.2;
/// A stick half-axis at or past this magnitude holds its action.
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
}

/// Every action's state for one fixed step. Unknown actions read as idle.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionState {
    actions: BTreeMap<String, Action>,
}

impl ActionState {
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
    held: HashSet<Digital>,
    /// Digital inputs pressed since the last step, so taps between steps
    /// still register.
    pressed_since: HashSet<Digital>,
    axes: HashMap<(u32, Axis), f32>,
    injected_held: BTreeSet<String>,
    injected_since: BTreeSet<String>,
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

    /// Stop holding an injected press. A press and release before the next
    /// step still reports `pressed` and `released` in it.
    pub fn inject_release(&mut self, action: &str) {
        self.injected_held.remove(action);
    }

    /// The state the most recent step saw.
    pub fn actions(&self) -> &ActionState {
        &self.state
    }

    pub(crate) fn key(&mut self, key: KeyCode, down: bool) {
        self.digital(Digital::Key(key), down);
    }

    pub(crate) fn mouse(&mut self, button: MouseButton, down: bool) {
        self.digital(Digital::Mouse(button), down);
    }

    pub(crate) fn pad_button(&mut self, pad: u32, button: Button, down: bool) {
        self.digital(Digital::Pad(pad, button), down);
    }

    pub(crate) fn pad_axis(&mut self, pad: u32, axis: Axis, value: f32) {
        self.axes.insert((pad, axis), value);
    }

    /// Forget a disconnected controller's held buttons and axes.
    pub(crate) fn pad_disconnected(&mut self, pad: u32) {
        self.held
            .retain(|d| !matches!(d, Digital::Pad(p, _) if *p == pad));
        self.axes.retain(|(p, _), _| *p != pad);
    }

    /// Release every real input (the window lost focus and will not report
    /// the releases). Injected presses are kept.
    pub(crate) fn release_all(&mut self) {
        self.held.clear();
        self.axes.clear();
    }

    fn digital(&mut self, input: Digital, down: bool) {
        if down {
            if self.held.insert(input) {
                self.pressed_since.insert(input);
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
            .cloned()
            .collect();
        let mut actions = BTreeMap::new();
        for name in names {
            let bindings = self
                .bindings
                .actions
                .get(&name)
                .map_or(&[][..], Vec::as_slice);
            let mut value: f32 = 0.0;
            let mut tapped = self.injected_since.contains(&name);
            if self.injected_held.contains(&name) {
                value = 1.0;
            }
            let mut held = value > 0.0;
            for binding in bindings {
                let (v, h, t) = self.read(*binding);
                value = value.max(v);
                held |= h;
                tapped |= t;
            }
            let was_held = self.state.held(&name);
            actions.insert(
                name,
                Action {
                    pressed: !was_held && (held || tapped),
                    released: (was_held || tapped) && !held,
                    held,
                    value,
                },
            );
        }
        self.pressed_since.clear();
        self.injected_since.clear();
        self.state = ActionState { actions };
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
                let value = if value < AXIS_DEADZONE { 0.0 } else { value };
                (value, value >= AXIS_HOLD, false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn losing_focus_releases_real_input_but_keeps_injections() {
        let mut input = jump_on_space();
        input.key(KeyCode::Space, true);
        input.inject_press("pause");
        input.step();
        input.release_all();
        let state = input.step();
        assert!(state.released("jump"));
        assert!(state.held("pause"));
    }
}
