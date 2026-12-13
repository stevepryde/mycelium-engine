//! Window-free gameplay input binding schema, token parser, and look/pointer configuration (`REN-13`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Per-frame inputs visible to game systems, including menu and level selection.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PresentationInput {
    pub viewport_size: glam::Vec2,
    pub cursor_position: glam::Vec2,
    pub frame_time_ms: f32,
}

impl Default for PresentationInput {
    fn default() -> Self {
        Self {
            viewport_size: glam::Vec2::new(1280.0, 720.0),
            cursor_position: glam::Vec2::new(-1.0, -1.0),
            frame_time_ms: 16.666_666,
        }
    }
}

/// Look sensitivity, deadzone, trigger threshold, and initial pointer-capture settings in `engine.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    /// Radians of yaw/pitch rotation per raw mouse count (`DeviceEvent::MouseMotion`). Default: `0.0022`.
    pub mouse_sensitivity: f32,
    /// Radians/second of yaw/pitch rotation at full gamepad right-stick deflection. Default: `2.6`.
    pub gamepad_look_speed: f32,
    /// Stick deadzone in `0.0..0.95`, linearly rescaled outside deadzone. Default: `0.15`.
    pub stick_deadzone: f32,
    /// Analog trigger threshold in `0.0..=1.0` above which `held` becomes `true`. Default: `0.35`.
    pub trigger_threshold: f32,
    /// Invert vertical pitch look for mouse and gamepad right stick. Default: `false`.
    pub invert_y: bool,
    /// Initial `World::pointer_capture_requested()` value at runtime boot. Default: `false`.
    pub capture_cursor_on_start: bool,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            mouse_sensitivity: 0.0022,
            gamepad_look_speed: 2.6,
            stick_deadzone: 0.15,
            trigger_threshold: 0.35,
            invert_y: false,
            capture_cursor_on_start: false,
        }
    }
}

impl InputConfig {
    /// Return a sanitized copy with finite, in-range sensitivities, deadzones, and thresholds.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let defaults = Self::default();
        let sanitize_non_neg = |v: f32, fallback: f32| {
            if !v.is_finite() || v < 0.0 {
                fallback
            } else if v == 0.0 {
                0.0
            } else {
                v
            }
        };
        let stick_deadzone = if self.stick_deadzone.is_finite() {
            let clamped = self.stick_deadzone.clamp(0.0, 0.94);
            if clamped == 0.0 { 0.0 } else { clamped }
        } else {
            defaults.stick_deadzone
        };
        let trigger_threshold = if self.trigger_threshold.is_finite() {
            let clamped = self.trigger_threshold.clamp(0.0, 1.0);
            if clamped == 0.0 { 0.0 } else { clamped }
        } else {
            defaults.trigger_threshold
        };
        Self {
            mouse_sensitivity: sanitize_non_neg(self.mouse_sensitivity, defaults.mouse_sensitivity),
            gamepad_look_speed: sanitize_non_neg(
                self.gamepad_look_speed,
                defaults.gamepad_look_speed,
            ),
            stick_deadzone,
            trigger_threshold,
            invert_y: self.invert_y,
            capture_cursor_on_start: self.capture_cursor_on_start,
        }
    }
}

/// Window-free keyboard physical key token with dense bitmask index in `0..128`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum KeyToken {
    KeyA = 0,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Space,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    SuperLeft,
    SuperRight,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,
}

impl KeyToken {
    /// Bitmask bit for this key inside a `u128` held-keys set.
    #[must_use]
    pub const fn bit(self) -> u128 {
        1u128 << (self as u8)
    }

    /// Parse a keyboard token name (without any `"Key:"` prefix).
    #[must_use]
    pub fn parse_name(name: &str) -> Option<Self> {
        Some(match name {
            "KeyA" => Self::KeyA,
            "KeyB" => Self::KeyB,
            "KeyC" => Self::KeyC,
            "KeyD" => Self::KeyD,
            "KeyE" => Self::KeyE,
            "KeyF" => Self::KeyF,
            "KeyG" => Self::KeyG,
            "KeyH" => Self::KeyH,
            "KeyI" => Self::KeyI,
            "KeyJ" => Self::KeyJ,
            "KeyK" => Self::KeyK,
            "KeyL" => Self::KeyL,
            "KeyM" => Self::KeyM,
            "KeyN" => Self::KeyN,
            "KeyO" => Self::KeyO,
            "KeyP" => Self::KeyP,
            "KeyQ" => Self::KeyQ,
            "KeyR" => Self::KeyR,
            "KeyS" => Self::KeyS,
            "KeyT" => Self::KeyT,
            "KeyU" => Self::KeyU,
            "KeyV" => Self::KeyV,
            "KeyW" => Self::KeyW,
            "KeyX" => Self::KeyX,
            "KeyY" => Self::KeyY,
            "KeyZ" => Self::KeyZ,
            "Digit0" => Self::Digit0,
            "Digit1" => Self::Digit1,
            "Digit2" => Self::Digit2,
            "Digit3" => Self::Digit3,
            "Digit4" => Self::Digit4,
            "Digit5" => Self::Digit5,
            "Digit6" => Self::Digit6,
            "Digit7" => Self::Digit7,
            "Digit8" => Self::Digit8,
            "Digit9" => Self::Digit9,
            "ArrowUp" => Self::ArrowUp,
            "ArrowDown" => Self::ArrowDown,
            "ArrowLeft" => Self::ArrowLeft,
            "ArrowRight" => Self::ArrowRight,
            "Space" => Self::Space,
            "Enter" => Self::Enter,
            "Escape" => Self::Escape,
            "Tab" => Self::Tab,
            "Backspace" => Self::Backspace,
            "Delete" => Self::Delete,
            "Home" => Self::Home,
            "End" => Self::End,
            "PageUp" => Self::PageUp,
            "PageDown" => Self::PageDown,
            "ShiftLeft" => Self::ShiftLeft,
            "ShiftRight" => Self::ShiftRight,
            "ControlLeft" => Self::ControlLeft,
            "ControlRight" => Self::ControlRight,
            "AltLeft" => Self::AltLeft,
            "AltRight" => Self::AltRight,
            "SuperLeft" => Self::SuperLeft,
            "SuperRight" => Self::SuperRight,
            "F1" => Self::F1,
            "F2" => Self::F2,
            "F3" => Self::F3,
            "F4" => Self::F4,
            "F5" => Self::F5,
            "F6" => Self::F6,
            "F7" => Self::F7,
            "F8" => Self::F8,
            "F9" => Self::F9,
            "F10" => Self::F10,
            "F11" => Self::F11,
            "F12" => Self::F12,
            "Minus" => Self::Minus,
            "Equal" => Self::Equal,
            "BracketLeft" => Self::BracketLeft,
            "BracketRight" => Self::BracketRight,
            "Backslash" => Self::Backslash,
            "Semicolon" => Self::Semicolon,
            "Quote" => Self::Quote,
            "Backquote" => Self::Backquote,
            "Comma" => Self::Comma,
            "Period" => Self::Period,
            "Slash" => Self::Slash,
            _ => return None,
        })
    }
}

/// Window-free mouse button token with dense index in `0..5`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum MouseButtonToken {
    Left = 0,
    Right = 1,
    Middle = 2,
    Back = 3,
    Forward = 4,
}

impl MouseButtonToken {
    /// Bitmask bit for this mouse button inside a `u8` held-buttons set.
    #[must_use]
    pub const fn bit(self) -> u8 {
        1u8 << (self as u8)
    }
}

/// Window-free gamepad button token mapping 1:1 to all 17 `sgl_input::Button` variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum GamepadButtonToken {
    South = 0,
    East,
    West,
    North,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
    LeftTrigger,
    RightTrigger,
    LeftTrigger2,
    RightTrigger2,
    LeftThumb,
    RightThumb,
    Select,
    Start,
    Mode,
}

impl GamepadButtonToken {
    #[must_use]
    pub fn parse_name(name: &str) -> Option<Self> {
        Some(match name {
            "South" => Self::South,
            "East" => Self::East,
            "West" => Self::West,
            "North" => Self::North,
            "DPadUp" => Self::DPadUp,
            "DPadDown" => Self::DPadDown,
            "DPadLeft" => Self::DPadLeft,
            "DPadRight" => Self::DPadRight,
            "LeftTrigger" => Self::LeftTrigger,
            "RightTrigger" => Self::RightTrigger,
            "LeftTrigger2" => Self::LeftTrigger2,
            "RightTrigger2" => Self::RightTrigger2,
            "LeftThumb" => Self::LeftThumb,
            "RightThumb" => Self::RightThumb,
            "Select" => Self::Select,
            "Start" => Self::Start,
            "Mode" => Self::Mode,
            _ => return None,
        })
    }
}

/// Window-free gamepad axis token mapping 1:1 to `sgl_input::Axis` variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum GamepadAxisToken {
    LeftStickX = 0,
    LeftStickY,
    RightStickX,
    RightStickY,
    LeftTrigger,
    RightTrigger,
}

/// Direction interpretation for a [`GamepadAxisToken`] action binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AxisDir {
    Positive,
    Negative,
    Signed,
}

/// Compiled binding token parsed from an `engine.ron` `actions` list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputBinding {
    Key(KeyToken),
    MouseButton(MouseButtonToken),
    GamepadButton(GamepadButtonToken),
    GamepadAxis {
        axis: GamepadAxisToken,
        dir: AxisDir,
    },
}

impl InputBinding {
    /// Parse a single `engine.ron` action binding token (backwards-compatible with unprefixed `KeyCode` names).
    pub fn parse(token: &str) -> Result<Self, String> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err("empty input binding token".to_string());
        }

        if let Some(rest) = trimmed.strip_prefix("Key:") {
            return KeyToken::parse_name(rest)
                .map(Self::Key)
                .ok_or_else(|| format!("unknown keyboard token `{trimmed}`"));
        }

        if let Some(rest) = trimmed.strip_prefix("Mouse:") {
            let btn = match rest {
                "Left" => MouseButtonToken::Left,
                "Right" => MouseButtonToken::Right,
                "Middle" => MouseButtonToken::Middle,
                "Back" => MouseButtonToken::Back,
                "Forward" => MouseButtonToken::Forward,
                _ => return Err(format!("unknown mouse button token `{trimmed}`")),
            };
            return Ok(Self::MouseButton(btn));
        }

        match trimmed {
            "MouseLeft" => return Ok(Self::MouseButton(MouseButtonToken::Left)),
            "MouseRight" => return Ok(Self::MouseButton(MouseButtonToken::Right)),
            "MouseMiddle" => return Ok(Self::MouseButton(MouseButtonToken::Middle)),
            "MouseBack" => return Ok(Self::MouseButton(MouseButtonToken::Back)),
            "MouseForward" => return Ok(Self::MouseButton(MouseButtonToken::Forward)),
            _ => {}
        }

        if let Some(rest) = trimmed
            .strip_prefix("Gamepad:")
            .or_else(|| trimmed.strip_prefix("Pad:"))
        {
            if let Some(btn) = GamepadButtonToken::parse_name(rest) {
                return Ok(Self::GamepadButton(btn));
            }
            let axis = match rest {
                "LeftStickX+" => (GamepadAxisToken::LeftStickX, AxisDir::Positive),
                "LeftStickX-" => (GamepadAxisToken::LeftStickX, AxisDir::Negative),
                "LeftStickX" => (GamepadAxisToken::LeftStickX, AxisDir::Signed),
                "LeftStickY+" => (GamepadAxisToken::LeftStickY, AxisDir::Positive),
                "LeftStickY-" => (GamepadAxisToken::LeftStickY, AxisDir::Negative),
                "LeftStickY" => (GamepadAxisToken::LeftStickY, AxisDir::Signed),
                "RightStickX+" => (GamepadAxisToken::RightStickX, AxisDir::Positive),
                "RightStickX-" => (GamepadAxisToken::RightStickX, AxisDir::Negative),
                "RightStickX" => (GamepadAxisToken::RightStickX, AxisDir::Signed),
                "RightStickY+" => (GamepadAxisToken::RightStickY, AxisDir::Positive),
                "RightStickY-" => (GamepadAxisToken::RightStickY, AxisDir::Negative),
                "RightStickY" => (GamepadAxisToken::RightStickY, AxisDir::Signed),
                "LeftTriggerAxis" => (GamepadAxisToken::LeftTrigger, AxisDir::Positive),
                "RightTriggerAxis" => (GamepadAxisToken::RightTrigger, AxisDir::Positive),
                _ => return Err(format!("unknown gamepad token `{trimmed}`")),
            };
            return Ok(Self::GamepadAxis {
                axis: axis.0,
                dir: axis.1,
            });
        }

        KeyToken::parse_name(trimmed)
            .map(Self::Key)
            .ok_or_else(|| format!("unknown input binding token `{trimmed}`"))
    }
}

/// Default gameplay action bindings shipped in `EngineConfig::default()` and `RuntimeManifest::default()`.
#[must_use]
pub fn default_action_bindings() -> BTreeMap<String, Vec<String>> {
    let mut actions = BTreeMap::new();
    actions.insert(
        "move_forward".into(),
        vec![
            "KeyW".into(),
            "ArrowUp".into(),
            "Gamepad:LeftStickY+".into(),
            "Gamepad:DPadUp".into(),
        ],
    );
    actions.insert(
        "move_back".into(),
        vec![
            "KeyS".into(),
            "ArrowDown".into(),
            "Gamepad:LeftStickY-".into(),
            "Gamepad:DPadDown".into(),
        ],
    );
    actions.insert(
        "move_left".into(),
        vec![
            "KeyA".into(),
            "ArrowLeft".into(),
            "Gamepad:LeftStickX-".into(),
            "Gamepad:DPadLeft".into(),
        ],
    );
    actions.insert(
        "move_right".into(),
        vec![
            "KeyD".into(),
            "ArrowRight".into(),
            "Gamepad:LeftStickX+".into(),
            "Gamepad:DPadRight".into(),
        ],
    );
    actions.insert("jump".into(), vec!["Space".into(), "Gamepad:South".into()]);
    actions.insert(
        "interact".into(),
        vec!["KeyE".into(), "Gamepad:West".into()],
    );
    actions.insert(
        "sprint".into(),
        vec!["ShiftLeft".into(), "Gamepad:LeftThumb".into()],
    );
    actions.insert(
        "primary".into(),
        vec![
            "MouseLeft".into(),
            "Gamepad:RightTrigger2".into(),
            "Gamepad:RightTriggerAxis".into(),
        ],
    );
    actions.insert(
        "secondary".into(),
        vec![
            "MouseRight".into(),
            "Gamepad:LeftTrigger2".into(),
            "Gamepad:LeftTriggerAxis".into(),
        ],
    );
    actions
}

/// Validate that all action names are non-empty and every binding token parses cleanly.
pub fn validate_action_bindings(actions: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
    for (action, tokens) in actions {
        if action.trim().is_empty() {
            return Err("engine.ron actions contains an empty action name".to_string());
        }
        for token in tokens {
            InputBinding::parse(token).map_err(|err| format!("action `{action}`: {err}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bindings_all_parse_and_validate() {
        let defaults = default_action_bindings();
        validate_action_bindings(&defaults).expect("default bindings must be valid");
        assert!(defaults.contains_key("move_forward"));
        assert!(defaults.contains_key("primary"));
        assert!(defaults.contains_key("secondary"));
        assert!(defaults.contains_key("sprint"));
    }

    #[test]
    fn parses_keyboard_mouse_and_all_17_gamepad_buttons_and_axes() {
        assert_eq!(
            InputBinding::parse("KeyW").unwrap(),
            InputBinding::Key(KeyToken::KeyW)
        );
        assert_eq!(
            InputBinding::parse("Key:Space").unwrap(),
            InputBinding::Key(KeyToken::Space)
        );
        assert_eq!(
            InputBinding::parse("F12").unwrap(),
            InputBinding::Key(KeyToken::F12)
        );
        assert_eq!(
            InputBinding::parse("MouseLeft").unwrap(),
            InputBinding::MouseButton(MouseButtonToken::Left)
        );
        assert_eq!(
            InputBinding::parse("Mouse:Forward").unwrap(),
            InputBinding::MouseButton(MouseButtonToken::Forward)
        );

        let all_buttons = [
            ("South", GamepadButtonToken::South),
            ("East", GamepadButtonToken::East),
            ("West", GamepadButtonToken::West),
            ("North", GamepadButtonToken::North),
            ("DPadUp", GamepadButtonToken::DPadUp),
            ("DPadDown", GamepadButtonToken::DPadDown),
            ("DPadLeft", GamepadButtonToken::DPadLeft),
            ("DPadRight", GamepadButtonToken::DPadRight),
            ("LeftTrigger", GamepadButtonToken::LeftTrigger),
            ("RightTrigger", GamepadButtonToken::RightTrigger),
            ("LeftTrigger2", GamepadButtonToken::LeftTrigger2),
            ("RightTrigger2", GamepadButtonToken::RightTrigger2),
            ("LeftThumb", GamepadButtonToken::LeftThumb),
            ("RightThumb", GamepadButtonToken::RightThumb),
            ("Select", GamepadButtonToken::Select),
            ("Start", GamepadButtonToken::Start),
            ("Mode", GamepadButtonToken::Mode),
        ];
        for (name, expected) in all_buttons {
            assert_eq!(
                InputBinding::parse(&format!("Gamepad:{name}")).unwrap(),
                InputBinding::GamepadButton(expected)
            );
            assert_eq!(
                InputBinding::parse(&format!("Pad:{name}")).unwrap(),
                InputBinding::GamepadButton(expected)
            );
        }

        let axes = [
            (
                "Gamepad:LeftStickX+",
                GamepadAxisToken::LeftStickX,
                AxisDir::Positive,
            ),
            (
                "Gamepad:LeftStickX-",
                GamepadAxisToken::LeftStickX,
                AxisDir::Negative,
            ),
            (
                "Gamepad:LeftStickX",
                GamepadAxisToken::LeftStickX,
                AxisDir::Signed,
            ),
            (
                "Gamepad:LeftStickY+",
                GamepadAxisToken::LeftStickY,
                AxisDir::Positive,
            ),
            (
                "Gamepad:LeftStickY-",
                GamepadAxisToken::LeftStickY,
                AxisDir::Negative,
            ),
            (
                "Gamepad:LeftStickY",
                GamepadAxisToken::LeftStickY,
                AxisDir::Signed,
            ),
            (
                "Gamepad:RightStickX+",
                GamepadAxisToken::RightStickX,
                AxisDir::Positive,
            ),
            (
                "Gamepad:RightStickX-",
                GamepadAxisToken::RightStickX,
                AxisDir::Negative,
            ),
            (
                "Gamepad:RightStickX",
                GamepadAxisToken::RightStickX,
                AxisDir::Signed,
            ),
            (
                "Gamepad:RightStickY+",
                GamepadAxisToken::RightStickY,
                AxisDir::Positive,
            ),
            (
                "Gamepad:RightStickY-",
                GamepadAxisToken::RightStickY,
                AxisDir::Negative,
            ),
            (
                "Gamepad:RightStickY",
                GamepadAxisToken::RightStickY,
                AxisDir::Signed,
            ),
            (
                "Gamepad:LeftTriggerAxis",
                GamepadAxisToken::LeftTrigger,
                AxisDir::Positive,
            ),
            (
                "Gamepad:RightTriggerAxis",
                GamepadAxisToken::RightTrigger,
                AxisDir::Positive,
            ),
        ];
        for (tok, axis, dir) in axes {
            assert_eq!(
                InputBinding::parse(tok).unwrap(),
                InputBinding::GamepadAxis { axis, dir }
            );
        }
    }

    #[test]
    fn validate_rejects_unknown_token_with_action_and_token_name() {
        let mut map = BTreeMap::new();
        map.insert(
            "fire".into(),
            vec!["KeyF".into(), "Gamepad:LaserBeam".into()],
        );
        let err = validate_action_bindings(&map).unwrap_err();
        assert!(err.contains("fire"), "error should mention action: {err}");
        assert!(
            err.contains("Gamepad:LaserBeam"),
            "error should mention token: {err}"
        );
    }

    #[test]
    fn input_config_sanitizes_non_finite_values() {
        let cfg = InputConfig {
            mouse_sensitivity: f32::NAN,
            gamepad_look_speed: -5.0,
            stick_deadzone: 2.0,
            trigger_threshold: f32::INFINITY,
            invert_y: true,
            capture_cursor_on_start: true,
        }
        .sanitized();
        let def = InputConfig::default();
        assert_eq!(cfg.mouse_sensitivity, def.mouse_sensitivity);
        assert_eq!(cfg.gamepad_look_speed, def.gamepad_look_speed);
        assert_eq!(cfg.stick_deadzone, 0.94);
        assert_eq!(cfg.trigger_threshold, def.trigger_threshold);
        assert!(cfg.invert_y);
        assert!(cfg.capture_cursor_on_start);
    }
}
