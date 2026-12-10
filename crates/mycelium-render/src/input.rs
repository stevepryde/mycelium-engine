//! Runtime keyboard, mouse, and `sgl-input` gamepad mapper (`REN-13`, `ARCH-4`).

use std::collections::BTreeMap;

use glam::Vec2;
use mycelium_api::PlayerAim;
use mycelium_schema::{
    AxisDir, GamepadAxisToken, GamepadButtonToken, InputBinding, InputConfig, KeyToken,
    MouseButtonToken,
};
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

struct CompiledAction {
    name: String,
    bindings: Vec<InputBinding>,
    latched_press: bool,
    latched_value: f32,
    last_sent_held: bool,
    last_sent_value: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct GamepadSnapshot {
    pressed_mask: u32,
    axes: [f32; 6],
}

impl GamepadSnapshot {
    fn from_sgl(pad: &sgl_input::Gamepad) -> Self {
        let mut pressed_mask = 0u32;
        for (idx, btn) in ALL_SGL_BUTTONS.iter().copied().enumerate() {
            if pad.is_pressed(btn) {
                pressed_mask |= 1u32 << idx;
            }
        }
        Self {
            pressed_mask,
            axes: [
                pad.value(sgl_input::Axis::LeftStickX),
                pad.value(sgl_input::Axis::LeftStickY),
                pad.value(sgl_input::Axis::RightStickX),
                pad.value(sgl_input::Axis::RightStickY),
                pad.value(sgl_input::Axis::LeftTrigger),
                pad.value(sgl_input::Axis::RightTrigger),
            ],
        }
    }

    #[inline]
    fn is_pressed(&self, btn: GamepadButtonToken) -> bool {
        (self.pressed_mask & (1u32 << (btn as u8))) != 0
    }

    #[inline]
    fn axis_value(&self, axis: GamepadAxisToken) -> f32 {
        self.axes[axis as usize]
    }
}

const ALL_SGL_BUTTONS: [sgl_input::Button; 17] = [
    sgl_input::Button::South,
    sgl_input::Button::East,
    sgl_input::Button::West,
    sgl_input::Button::North,
    sgl_input::Button::DPadUp,
    sgl_input::Button::DPadDown,
    sgl_input::Button::DPadLeft,
    sgl_input::Button::DPadRight,
    sgl_input::Button::LeftTrigger,
    sgl_input::Button::RightTrigger,
    sgl_input::Button::LeftTrigger2,
    sgl_input::Button::RightTrigger2,
    sgl_input::Button::LeftThumb,
    sgl_input::Button::RightThumb,
    sgl_input::Button::Select,
    sgl_input::Button::Start,
    sgl_input::Button::Mode,
];

/// Zero-steady-state-allocation interactive input mapper bridging `winit` keyboard/mouse events
/// and `sgl-input` gamepads into deterministic action edges and canonical `(yaw, pitch)` look (`REN-13`).
pub struct InputMapper {
    config: InputConfig,
    actions: Vec<CompiledAction>,
    held_keys: u128,
    held_mouse: u8,
    pending_mouse_delta: Vec2,
    yaw: f32,
    pitch: f32,
    last_emitted_aim: (f32, f32),
    aim_dirty: bool,
    force_resync_actions: bool,
    gamepads: Option<sgl_input::Gamepads>,
    active_gamepad: Option<sgl_input::GamepadId>,
}

impl InputMapper {
    /// Construct a new [`InputMapper`] compiled from `engine.ron` `actions` and [`InputConfig`].
    #[must_use]
    pub fn new(actions: &BTreeMap<String, Vec<String>>, config: InputConfig) -> Self {
        let gamepads = sgl_input::Gamepads::new().ok();
        let active_gamepad = gamepads
            .as_ref()
            .and_then(|g| g.gamepads().next().map(|(id, _)| id));
        Self {
            config: config.sanitized(),
            actions: compile_actions(actions),
            held_keys: 0,
            held_mouse: 0,
            pending_mouse_delta: Vec2::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            last_emitted_aim: (0.0, 0.0),
            aim_dirty: false,
            force_resync_actions: false,
            gamepads,
            active_gamepad,
        }
    }

    /// Construct an [`InputMapper`] without initializing OS gamepad handles (for deterministic unit tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new_without_os_gamepads(
        actions: &BTreeMap<String, Vec<String>>,
        config: InputConfig,
    ) -> Self {
        Self {
            config: config.sanitized(),
            actions: compile_actions(actions),
            held_keys: 0,
            held_mouse: 0,
            pending_mouse_delta: Vec2::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            last_emitted_aim: (0.0, 0.0),
            aim_dirty: false,
            force_resync_actions: false,
            gamepads: None,
            active_gamepad: None,
        }
    }

    /// Hot-reload action bindings and look config while preserving live `(yaw, pitch)` and gamepad handles.
    pub fn reconfigure(&mut self, actions: &BTreeMap<String, Vec<String>>, config: InputConfig) {
        self.config = config.sanitized();
        let mut compiled = compile_actions(actions);
        for new_act in &mut compiled {
            if let Some(old) = self.actions.iter().find(|a| a.name == new_act.name) {
                new_act.last_sent_held = old.last_sent_held;
                new_act.last_sent_value = old.last_sent_value;
            }
        }
        self.actions = compiled;
    }

    /// Current sanitized [`InputConfig`].
    #[must_use]
    pub const fn config(&self) -> InputConfig {
        self.config
    }

    /// Current unquantized canonical `(yaw, pitch)` accumulator in radians.
    #[must_use]
    pub const fn aim(&self) -> (f32, f32) {
        (self.yaw, self.pitch)
    }

    /// Overwrite the mapper's internal `(yaw, pitch)` accumulator (e.g. after teleport/spawn sync).
    pub fn set_aim(&mut self, yaw: f32, pitch: f32) {
        self.yaw = PlayerAim::canonical_yaw(yaw);
        self.pitch = PlayerAim::clamp_pitch(pitch);
        self.aim_dirty = true;
    }

    /// Active controller ID selected by "last active pad wins", if any.
    #[must_use]
    pub const fn active_gamepad(&self) -> Option<sgl_input::GamepadId> {
        self.active_gamepad
    }

    /// Ingest a `winit` keyboard press or release with zero allocations.
    pub fn handle_key(&mut self, code: KeyCode, pressed: bool) {
        let Some(tok) = winit_key_to_token(code) else {
            return;
        };
        let bit = tok.bit();
        let was_held = (self.held_keys & bit) != 0;
        if pressed {
            self.held_keys |= bit;
            if !was_held {
                self.latch_binding(InputBinding::Key(tok));
            }
        } else {
            self.held_keys &= !bit;
        }
    }

    /// Ingest a `winit` mouse button press or release with zero allocations.
    pub fn handle_mouse_button(&mut self, button: MouseButton, pressed: bool) {
        let Some(tok) = winit_mouse_to_token(button) else {
            return;
        };
        let bit = tok.bit();
        let was_held = (self.held_mouse & bit) != 0;
        if pressed {
            self.held_mouse |= bit;
            if !was_held {
                self.latch_binding(InputBinding::MouseButton(tok));
            }
        } else {
            self.held_mouse &= !bit;
        }
    }

    /// Accumulate finite raw mouse motion counts (`DeviceEvent::MouseMotion`) with zero allocations.
    pub fn accumulate_mouse_motion(&mut self, dx: f32, dy: f32) {
        if dx.is_finite() && dy.is_finite() {
            self.pending_mouse_delta.x += dx;
            self.pending_mouse_delta.y += dy;
        }
    }

    /// Clear all transient held keys, mouse buttons, mouse deltas, and latches (on focus loss or Director Mode).
    pub fn clear_transient_inputs(&mut self) {
        self.held_keys = 0;
        self.held_mouse = 0;
        self.pending_mouse_delta = Vec2::ZERO;
        for act in &mut self.actions {
            act.latched_press = false;
            act.latched_value = 0.0;
        }
    }

    /// Force the next [`Self::sample_tick`] call to emit the current physical state for every
    /// action and aim even if it matches `last_sent_*` (for example after rewind reconstruction,
    /// pause/resume, or exiting Director Mode so historical `held = true` actions in `World`
    /// cannot remain stuck).
    pub fn force_resync(&mut self) {
        self.force_resync_actions = true;
        self.aim_dirty = true;
    }

    /// Immediately emit `(false, 0.0)` for every compiled action so `World` releases all held
    /// gameplay actions synchronously (e.g. when entering Director Mode or pausing).
    pub fn clear_all_actions(&mut self, mut on_action: impl FnMut(&str, bool, f32)) {
        for act in &mut self.actions {
            act.latched_press = false;
            act.latched_value = 0.0;
            act.last_sent_held = false;
            act.last_sent_value = 0.0;
            on_action(&act.name, false, 0.0);
        }
        self.force_resync_actions = false;
    }

    /// Poll `sgl-input` once per frame (even while unfocused or in Director Mode) to drain disconnects
    /// and button releases without allocation, updating `active_gamepad` and latching presses when
    /// `accept_game_inputs` is `true`.
    pub fn poll_gamepads(&mut self, accept_game_inputs: bool) {
        let Some(gamepads) = self.gamepads.as_mut() else {
            return;
        };
        let dz = self.config.stick_deadzone;
        let trig_thresh = self.config.trigger_threshold.max(0.05);
        let events = gamepads.poll();
        for ev in events {
            match ev.event {
                sgl_input::EventType::Connected => {
                    if self.active_gamepad.is_none() {
                        self.active_gamepad = Some(ev.id);
                    }
                }
                sgl_input::EventType::Disconnected => {
                    if self.active_gamepad == Some(ev.id) {
                        self.active_gamepad = None;
                    }
                }
                sgl_input::EventType::ButtonPressed(btn) => {
                    self.active_gamepad = Some(ev.id);
                    if accept_game_inputs {
                        let tok = sgl_button_to_token(btn);
                        latch_binding_slice(&mut self.actions, InputBinding::GamepadButton(tok));
                    }
                }
                sgl_input::EventType::AxisChanged(axis, val) => {
                    let threshold = match axis {
                        sgl_input::Axis::LeftTrigger | sgl_input::Axis::RightTrigger => trig_thresh,
                        _ => dz,
                    };
                    if val.is_finite() && val.abs() > threshold {
                        self.active_gamepad = Some(ev.id);
                    }
                }
                sgl_input::EventType::ButtonReleased(_) => {}
            }
        }
        let active_still_connected = self
            .active_gamepad
            .is_some_and(|id| gamepads.gamepad(id).is_some());
        if !active_still_connected {
            self.active_gamepad = gamepads.gamepads().next().map(|(id, _)| id);
        }
    }

    /// Sample one fixed simulation tick of actions and aim with zero heap allocations.
    pub fn sample_tick(
        &mut self,
        fixed_dt: f32,
        input_enabled: bool,
        on_action: impl FnMut(&str, bool, f32),
        on_aim: impl FnMut(f32, f32),
    ) {
        let pad_snap = self
            .gamepads
            .as_ref()
            .zip(self.active_gamepad)
            .and_then(|(g, id)| g.gamepad(id))
            .map(GamepadSnapshot::from_sgl);
        self.sample_tick_internal(
            fixed_dt,
            input_enabled,
            pad_snap.as_ref(),
            on_action,
            on_aim,
        );
    }

    fn sample_tick_internal(
        &mut self,
        fixed_dt: f32,
        input_enabled: bool,
        pad: Option<&GamepadSnapshot>,
        mut on_action: impl FnMut(&str, bool, f32),
        mut on_aim: impl FnMut(f32, f32),
    ) {
        let dt = if fixed_dt.is_finite() && fixed_dt > 0.0 {
            fixed_dt
        } else {
            0.0
        };

        if input_enabled {
            let mouse = std::mem::take(&mut self.pending_mouse_delta);
            let stick = pad.map_or(Vec2::ZERO, |p| {
                rescale_radial_deadzone(
                    p.axis_value(GamepadAxisToken::RightStickX),
                    p.axis_value(GamepadAxisToken::RightStickY),
                    self.config.stick_deadzone,
                )
            });
            let y_sign = if self.config.invert_y { -1.0 } else { 1.0 };
            let dyaw = -mouse.x * self.config.mouse_sensitivity
                - stick.x * self.config.gamepad_look_speed * dt;
            let dpitch = (-mouse.y * self.config.mouse_sensitivity
                + stick.y * self.config.gamepad_look_speed * dt)
                * y_sign;
            self.yaw = PlayerAim::canonical_yaw(self.yaw + dyaw);
            self.pitch = PlayerAim::clamp_pitch(self.pitch + dpitch);
            if (self.yaw, self.pitch) != self.last_emitted_aim || self.aim_dirty {
                self.last_emitted_aim = (self.yaw, self.pitch);
                self.aim_dirty = false;
                on_aim(self.yaw, self.pitch);
            }
        } else {
            self.pending_mouse_delta = Vec2::ZERO;
        }

        let dz = self.config.stick_deadzone;
        let trig_thresh = self.config.trigger_threshold;

        let force_resync = self.force_resync_actions;
        self.force_resync_actions = false;

        for act in &mut self.actions {
            let (held, value) = if !input_enabled {
                act.latched_press = false;
                act.latched_value = 0.0;
                (false, 0.0)
            } else {
                let mut any_held = false;
                let mut best_val = 0.0_f32;
                for &binding in &act.bindings {
                    let (b_held, b_val) = match binding {
                        InputBinding::Key(k) => {
                            if (self.held_keys & k.bit()) != 0 {
                                (true, 1.0)
                            } else {
                                (false, 0.0)
                            }
                        }
                        InputBinding::MouseButton(m) => {
                            if (self.held_mouse & m.bit()) != 0 {
                                (true, 1.0)
                            } else {
                                (false, 0.0)
                            }
                        }
                        InputBinding::GamepadButton(b) => {
                            if pad.is_some_and(|p| p.is_pressed(b)) {
                                (true, 1.0)
                            } else {
                                (false, 0.0)
                            }
                        }
                        InputBinding::GamepadAxis { axis, dir } => {
                            if let Some(p) = pad {
                                eval_gamepad_axis(p.axis_value(axis), axis, dir, dz, trig_thresh)
                            } else {
                                (false, 0.0)
                            }
                        }
                    };
                    if b_held {
                        any_held = true;
                    }
                    if b_val.abs() > best_val.abs() {
                        best_val = b_val;
                    }
                }
                if act.latched_press {
                    any_held = true;
                    let lv = act.latched_value.max(1.0);
                    if lv > best_val.abs() {
                        best_val = lv;
                    }
                    act.latched_press = false;
                    act.latched_value = 0.0;
                }
                let clean_val = if !best_val.is_finite() || best_val == 0.0 {
                    0.0
                } else {
                    best_val
                };
                (any_held, clean_val)
            };

            if force_resync
                || held != act.last_sent_held
                || (value - act.last_sent_value).abs() > 1e-4
            {
                act.last_sent_held = held;
                act.last_sent_value = value;
                on_action(&act.name, held, value);
            }
        }
    }

    fn latch_binding(&mut self, binding: InputBinding) {
        latch_binding_slice(&mut self.actions, binding);
    }
}

fn latch_binding_slice(actions: &mut [CompiledAction], binding: InputBinding) {
    for act in actions {
        if act.bindings.contains(&binding) {
            act.latched_press = true;
            act.latched_value = 1.0;
        }
    }
}

fn compile_actions(actions: &BTreeMap<String, Vec<String>>) -> Vec<CompiledAction> {
    let mut compiled = Vec::with_capacity(actions.len());
    for (name, tokens) in actions {
        let mut bindings = Vec::with_capacity(tokens.len());
        for tok in tokens {
            if let Ok(b) = InputBinding::parse(tok) {
                bindings.push(b);
            }
        }
        compiled.push(CompiledAction {
            name: name.clone(),
            bindings,
            latched_press: false,
            latched_value: 0.0,
            last_sent_held: false,
            last_sent_value: 0.0,
        });
    }
    compiled
}

/// Linear 1D deadzone rescaling: returns `0.0` inside `[-dz, dz]`, rescaled into `[-1.0, 1.0]` outside.
#[must_use]
pub fn rescale_deadzone(raw: f32, dz: f32) -> f32 {
    if !raw.is_finite() || raw.abs() <= dz {
        return 0.0;
    }
    let denom = (1.0 - dz).max(1e-4);
    let mag = ((raw.abs() - dz) / denom).clamp(0.0, 1.0);
    let out = raw.signum() * mag;
    if out == 0.0 { 0.0 } else { out }
}

/// Radial 2D deadzone rescaling for smooth diagonal analog stick look.
#[must_use]
pub fn rescale_radial_deadzone(rx: f32, ry: f32, dz: f32) -> Vec2 {
    if !rx.is_finite() || !ry.is_finite() {
        return Vec2::ZERO;
    }
    let v = Vec2::new(rx.clamp(-1.0, 1.0), ry.clamp(-1.0, 1.0));
    let len = v.length();
    if len <= dz || len <= 1e-6 {
        return Vec2::ZERO;
    }
    let denom = (1.0 - dz).max(1e-4);
    let mag = ((len - dz) / denom).clamp(0.0, 1.0);
    (v / len) * mag
}

fn eval_gamepad_axis(
    raw: f32,
    axis: GamepadAxisToken,
    dir: AxisDir,
    dz: f32,
    trigger_threshold: f32,
) -> (bool, f32) {
    match axis {
        GamepadAxisToken::LeftTrigger | GamepadAxisToken::RightTrigger => {
            let clamped = if raw.is_finite() {
                raw.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let val = if clamped == 0.0 { 0.0 } else { clamped };
            (val >= trigger_threshold, val)
        }
        _ => {
            let v = rescale_deadzone(raw, dz);
            match dir {
                AxisDir::Positive => {
                    let pos = v.max(0.0);
                    (pos > 0.0, pos)
                }
                AxisDir::Negative => {
                    let neg = (-v).max(0.0);
                    (neg > 0.0, neg)
                }
                AxisDir::Signed => (v.abs() > 0.0, v),
            }
        }
    }
}

const fn sgl_button_to_token(btn: sgl_input::Button) -> GamepadButtonToken {
    match btn {
        sgl_input::Button::South => GamepadButtonToken::South,
        sgl_input::Button::East => GamepadButtonToken::East,
        sgl_input::Button::West => GamepadButtonToken::West,
        sgl_input::Button::North => GamepadButtonToken::North,
        sgl_input::Button::DPadUp => GamepadButtonToken::DPadUp,
        sgl_input::Button::DPadDown => GamepadButtonToken::DPadDown,
        sgl_input::Button::DPadLeft => GamepadButtonToken::DPadLeft,
        sgl_input::Button::DPadRight => GamepadButtonToken::DPadRight,
        sgl_input::Button::LeftTrigger => GamepadButtonToken::LeftTrigger,
        sgl_input::Button::RightTrigger => GamepadButtonToken::RightTrigger,
        sgl_input::Button::LeftTrigger2 => GamepadButtonToken::LeftTrigger2,
        sgl_input::Button::RightTrigger2 => GamepadButtonToken::RightTrigger2,
        sgl_input::Button::LeftThumb => GamepadButtonToken::LeftThumb,
        sgl_input::Button::RightThumb => GamepadButtonToken::RightThumb,
        sgl_input::Button::Select => GamepadButtonToken::Select,
        sgl_input::Button::Start => GamepadButtonToken::Start,
        sgl_input::Button::Mode => GamepadButtonToken::Mode,
    }
}

const fn winit_mouse_to_token(button: MouseButton) -> Option<MouseButtonToken> {
    Some(match button {
        MouseButton::Left => MouseButtonToken::Left,
        MouseButton::Right => MouseButtonToken::Right,
        MouseButton::Middle => MouseButtonToken::Middle,
        MouseButton::Back => MouseButtonToken::Back,
        MouseButton::Forward => MouseButtonToken::Forward,
        MouseButton::Other(_) => return None,
    })
}

const fn winit_key_to_token(code: KeyCode) -> Option<KeyToken> {
    Some(match code {
        KeyCode::KeyA => KeyToken::KeyA,
        KeyCode::KeyB => KeyToken::KeyB,
        KeyCode::KeyC => KeyToken::KeyC,
        KeyCode::KeyD => KeyToken::KeyD,
        KeyCode::KeyE => KeyToken::KeyE,
        KeyCode::KeyF => KeyToken::KeyF,
        KeyCode::KeyG => KeyToken::KeyG,
        KeyCode::KeyH => KeyToken::KeyH,
        KeyCode::KeyI => KeyToken::KeyI,
        KeyCode::KeyJ => KeyToken::KeyJ,
        KeyCode::KeyK => KeyToken::KeyK,
        KeyCode::KeyL => KeyToken::KeyL,
        KeyCode::KeyM => KeyToken::KeyM,
        KeyCode::KeyN => KeyToken::KeyN,
        KeyCode::KeyO => KeyToken::KeyO,
        KeyCode::KeyP => KeyToken::KeyP,
        KeyCode::KeyQ => KeyToken::KeyQ,
        KeyCode::KeyR => KeyToken::KeyR,
        KeyCode::KeyS => KeyToken::KeyS,
        KeyCode::KeyT => KeyToken::KeyT,
        KeyCode::KeyU => KeyToken::KeyU,
        KeyCode::KeyV => KeyToken::KeyV,
        KeyCode::KeyW => KeyToken::KeyW,
        KeyCode::KeyX => KeyToken::KeyX,
        KeyCode::KeyY => KeyToken::KeyY,
        KeyCode::KeyZ => KeyToken::KeyZ,
        KeyCode::Digit0 => KeyToken::Digit0,
        KeyCode::Digit1 => KeyToken::Digit1,
        KeyCode::Digit2 => KeyToken::Digit2,
        KeyCode::Digit3 => KeyToken::Digit3,
        KeyCode::Digit4 => KeyToken::Digit4,
        KeyCode::Digit5 => KeyToken::Digit5,
        KeyCode::Digit6 => KeyToken::Digit6,
        KeyCode::Digit7 => KeyToken::Digit7,
        KeyCode::Digit8 => KeyToken::Digit8,
        KeyCode::Digit9 => KeyToken::Digit9,
        KeyCode::ArrowUp => KeyToken::ArrowUp,
        KeyCode::ArrowDown => KeyToken::ArrowDown,
        KeyCode::ArrowLeft => KeyToken::ArrowLeft,
        KeyCode::ArrowRight => KeyToken::ArrowRight,
        KeyCode::Space => KeyToken::Space,
        KeyCode::Enter => KeyToken::Enter,
        KeyCode::Escape => KeyToken::Escape,
        KeyCode::Tab => KeyToken::Tab,
        KeyCode::Backspace => KeyToken::Backspace,
        KeyCode::Delete => KeyToken::Delete,
        KeyCode::Home => KeyToken::Home,
        KeyCode::End => KeyToken::End,
        KeyCode::PageUp => KeyToken::PageUp,
        KeyCode::PageDown => KeyToken::PageDown,
        KeyCode::ShiftLeft => KeyToken::ShiftLeft,
        KeyCode::ShiftRight => KeyToken::ShiftRight,
        KeyCode::ControlLeft => KeyToken::ControlLeft,
        KeyCode::ControlRight => KeyToken::ControlRight,
        KeyCode::AltLeft => KeyToken::AltLeft,
        KeyCode::AltRight => KeyToken::AltRight,
        KeyCode::SuperLeft => KeyToken::SuperLeft,
        KeyCode::SuperRight => KeyToken::SuperRight,
        KeyCode::F1 => KeyToken::F1,
        KeyCode::F2 => KeyToken::F2,
        KeyCode::F3 => KeyToken::F3,
        KeyCode::F4 => KeyToken::F4,
        KeyCode::F5 => KeyToken::F5,
        KeyCode::F6 => KeyToken::F6,
        KeyCode::F7 => KeyToken::F7,
        KeyCode::F8 => KeyToken::F8,
        KeyCode::F9 => KeyToken::F9,
        KeyCode::F10 => KeyToken::F10,
        KeyCode::F11 => KeyToken::F11,
        KeyCode::F12 => KeyToken::F12,
        KeyCode::Minus => KeyToken::Minus,
        KeyCode::Equal => KeyToken::Equal,
        KeyCode::BracketLeft => KeyToken::BracketLeft,
        KeyCode::BracketRight => KeyToken::BracketRight,
        KeyCode::Backslash => KeyToken::Backslash,
        KeyCode::Semicolon => KeyToken::Semicolon,
        KeyCode::Quote => KeyToken::Quote,
        KeyCode::Backquote => KeyToken::Backquote,
        KeyCode::Comma => KeyToken::Comma,
        KeyCode::Period => KeyToken::Period,
        KeyCode::Slash => KeyToken::Slash,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use mycelium_api::MAX_AIM_PITCH_RAD;
    use mycelium_schema::default_action_bindings;

    use super::*;

    #[test]
    fn multi_binding_or_aggregation_and_gamepad_analog_half_axis() {
        let bindings = default_action_bindings();
        let mut mapper = InputMapper::new_without_os_gamepads(&bindings, InputConfig::default());

        let mut pad = GamepadSnapshot::default();
        // Deflect LeftStickY+ halfway past 0.15 deadzone: (0.575 - 0.15) / 0.85 = 0.5
        pad.axes[GamepadAxisToken::LeftStickY as usize] = 0.575;

        let mut emitted = Vec::new();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            Some(&pad),
            |name, held, val| emitted.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].0, "move_forward");
        assert!(emitted[0].1);
        assert!((emitted[0].2 - 0.5).abs() < 1e-4);

        // Holding KeyW overrides with larger magnitude (1.0) via OR aggregation.
        mapper.handle_key(KeyCode::KeyW, true);
        emitted.clear();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            Some(&pad),
            |name, held, val| emitted.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert_eq!(emitted, vec![("move_forward".to_string(), true, 1.0)]);

        // Unchanged next tick emits zero action callbacks.
        emitted.clear();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            Some(&pad),
            |name, held, val| emitted.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert!(emitted.is_empty());
    }

    #[test]
    fn sub_tick_quick_tap_latches_for_exactly_one_tick() {
        let bindings = default_action_bindings();
        let mut mapper = InputMapper::new_without_os_gamepads(&bindings, InputConfig::default());

        // Press and release Space before the next fixed tick arrives.
        mapper.handle_key(KeyCode::Space, true);
        mapper.handle_key(KeyCode::Space, false);

        let mut tick1 = Vec::new();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |name, held, val| tick1.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert_eq!(tick1, vec![("jump".to_string(), true, 1.0)]);

        let mut tick2 = Vec::new();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |name, held, val| tick2.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert_eq!(tick2, vec![("jump".to_string(), false, 0.0)]);

        let mut tick3 = Vec::new();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |name, held, val| tick3.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert!(tick3.is_empty());
    }

    #[test]
    fn focus_loss_clears_held_inputs_and_emits_release_edges() {
        let bindings = default_action_bindings();
        let mut mapper = InputMapper::new_without_os_gamepads(&bindings, InputConfig::default());

        mapper.handle_key(KeyCode::KeyW, true);
        mapper.handle_mouse_button(MouseButton::Left, true);
        mapper.sample_tick_internal(1.0 / 60.0, true, None, |_, _, _| {}, |_, _| {});

        mapper.clear_transient_inputs();
        let mut released = Vec::new();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |name, held, val| released.push((name.to_string(), held, val)),
            |_, _| {},
        );
        assert_eq!(
            released,
            vec![
                ("move_forward".to_string(), false, 0.0),
                ("primary".to_string(), false, 0.0),
            ]
        );
    }

    #[test]
    fn mouse_and_right_stick_look_integration_invert_y_pitch_clamp_and_multistep_consumption() {
        let cfg = InputConfig {
            mouse_sensitivity: 0.01,
            gamepad_look_speed: 2.0,
            stick_deadzone: 0.15,
            trigger_threshold: 0.35,
            invert_y: true,
            capture_cursor_on_start: false,
        };
        let mut mapper = InputMapper::new_without_os_gamepads(&default_action_bindings(), cfg);

        mapper.accumulate_mouse_motion(10.0, 20.0);
        mapper.accumulate_mouse_motion(f32::NAN, f32::INFINITY); // ignored
        let mut pad = GamepadSnapshot::default();
        pad.axes[GamepadAxisToken::RightStickX as usize] = 1.0;
        pad.axes[GamepadAxisToken::RightStickY as usize] = 0.0;

        // Multi-step frame step 1: consumes mouse delta + right stick.
        let mut aims = Vec::new();
        mapper.sample_tick_internal(
            0.5,
            true,
            Some(&pad),
            |_, _, _| {},
            |y, p| aims.push((y, p)),
        );
        assert_eq!(aims.len(), 1);
        // dyaw = -10*0.01 - 1.0*2.0*0.5 = -1.1
        assert!((aims[0].0 - (-1.1)).abs() < 1e-5, "yaw={}", aims[0].0);
        // dpitch = (-20*0.01 + 0) * (-1.0 invert_y) = +0.2
        assert!((aims[0].1 - 0.2).abs() < 1e-5, "pitch={}", aims[0].1);

        // Multi-step frame step 2: mouse delta was already consumed (0), only right stick integrates.
        aims.clear();
        mapper.sample_tick_internal(
            0.5,
            true,
            Some(&pad),
            |_, _, _| {},
            |y, p| aims.push((y, p)),
        );
        assert_eq!(aims.len(), 1);
        assert!((aims[0].0 - (-2.1)).abs() < 1e-5, "yaw={}", aims[0].0);
        assert!((aims[0].1 - 0.2).abs() < 1e-5, "pitch={}", aims[0].1);

        // Extreme vertical mouse motion clamps pitch at +-MAX_AIM_PITCH_RAD (89 deg).
        mapper.accumulate_mouse_motion(0.0, 10_000.0);
        aims.clear();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |_, _, _| {},
            |y, p| aims.push((y, p)),
        );
        assert_eq!(aims[0].1, MAX_AIM_PITCH_RAD);

        mapper.accumulate_mouse_motion(0.0, -20_000.0);
        aims.clear();
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |_, _, _| {},
            |y, p| aims.push((y, p)),
        );
        assert_eq!(aims[0].1, -MAX_AIM_PITCH_RAD);
    }

    #[test]
    fn force_resync_clears_stuck_world_actions_after_rewind_or_director_exit() {
        let mut mapper = InputMapper::new_without_os_gamepads(
            &default_action_bindings(),
            InputConfig::default(),
        );
        let mut world_held: BTreeMap<String, bool> = BTreeMap::new();

        // Player holds W, then enters Director Mode (clearing transient keys + world actions).
        mapper.handle_key(KeyCode::KeyW, true);
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |a, h, _| {
                world_held.insert(a.to_owned(), h);
            },
            |_, _| {},
        );
        assert_eq!(world_held.get("move_forward"), Some(&true));

        mapper.clear_transient_inputs();
        mapper.clear_all_actions(|a, h, _| {
            world_held.insert(a.to_owned(), h);
        });
        assert_eq!(world_held.get("move_forward"), Some(&false));

        // Rewind scrubber restores a historical frame where W was held in `World` while
        // `InputMapper` still believes `last_sent_held == false`.
        world_held.insert("move_forward".to_owned(), true);
        mapper.force_resync();

        // Resuming live gameplay with no keys pressed MUST emit `move_forward = false`.
        mapper.sample_tick_internal(
            1.0 / 60.0,
            true,
            None,
            |a, h, _| {
                world_held.insert(a.to_owned(), h);
            },
            |_, _| {},
        );
        assert_eq!(
            world_held.get("move_forward"),
            Some(&false),
            "force_resync must release historical held actions left in World by rewind"
        );
    }
}
