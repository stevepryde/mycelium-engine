//! Compact toolbar and contextual help. Secondary tools share one drawer.

use glam::Vec2;
use mycelium_protocol::{AgentConnection, AgentStatus};
use sgl_2d::canvas::draw::Rect;
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::{UiFrame, UiInput};
use std::fmt::Write;

use crate::timeline::scrubber_y_for;
use crate::{AnnotationEditor, DirectorFlycam, RewindScrubber, StatusBarFlags};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Menu {
    None,
    Tools,
    Help,
    Diagnostics,
}

pub(crate) struct Toolbar {
    pub menu: Menu,
    pub show_markers: bool,
    pub speed_seconds: f32,
    guide: bool,
    label: String,
}

impl Default for Toolbar {
    fn default() -> Self {
        Self {
            menu: Menu::None,
            show_markers: true,
            speed_seconds: 0.0,
            guide: true,
            label: String::new(),
        }
    }
}

pub(crate) struct ToolbarState<'a> {
    pub status: StatusBarFlags,
    pub agent: &'a AgentStatus,
    pub flycam: &'a DirectorFlycam,
    pub rewind: &'a RewindScrubber,
    pub paused: bool,
    pub review_tick: Option<u64>,
    pub area: &'a mut bool,
    pub cylinder: &'a mut bool,
    pub editor: &'a mut AnnotationEditor,
    pub tuning: &'a mut bool,
    pub pip: &'a mut bool,
    pub game_hud: &'a mut bool,
    pub hide: &'a mut bool,
}

const TEXT: [f32; 4] = [0.91, 0.93, 0.96, 1.0];
const BLUE: [f32; 4] = [0.45, 0.76, 1.0, 1.0];
const GOLD: [f32; 4] = [0.99, 0.79, 0.38, 1.0];

fn label(frame: &mut UiFrame<'_>, rect: Rect, text: &str, color: [f32; 4]) {
    frame.label(
        rect,
        text,
        &TextStyle::new(12.0, color),
        HAlign::Left,
        VAlign::Center,
    );
}

pub(crate) fn agent_label(connection: AgentConnection) -> (&'static str, [f32; 4]) {
    match connection {
        AgentConnection::Offline => ("Agent offline", [0.69, 0.74, 0.81, 1.]),
        AgentConnection::Connected => ("Agent online", [0.40, 0.90, 0.66, 1.]),
        AgentConnection::Busy => ("Agent busy", BLUE),
        AgentConnection::NeedsInput => ("Needs input", GOLD),
    }
}

impl Toolbar {
    pub fn toggle(&mut self, menu: Menu) {
        self.guide = false;
        self.menu = if self.menu == menu { Menu::None } else { menu };
    }

    pub fn draw(
        &mut self,
        frame: &mut UiFrame<'_>,
        viewport: Vec2,
        input: &UiInput,
        controls: &mut Vec<Rect>,
        mut state: ToolbarState<'_>,
    ) {
        let bounds = Rect::new(0.0, 0.0, viewport.x, viewport.y);
        let bar = Rect::new(8.0, 8.0, (viewport.x - 16.0).max(0.0), 34.0);
        frame.panel(bar);
        controls.push(bar);
        let compact = viewport.x < 590.0;
        let mut x = 16.0;
        if !compact {
            label(frame, Rect::new(x, 12.0, 76.0, 26.0), "DIRECTOR", BLUE);
            x += 80.0;
        }
        let history = state.editor.read_only;
        if viewport.x >= 420.0 {
            let (text, color) = if history {
                (
                    if state.rewind.playing {
                        "Replay"
                    } else {
                        "History"
                    },
                    GOLD,
                )
            } else if state.paused {
                ("Paused", GOLD)
            } else {
                ("Playing", [0.40, 0.90, 0.66, 1.0])
            };
            let status = Rect::new(x, 12.0, 74.0, 26.0);
            frame.rounded_rect(Rect::new(x, 21.0, 8.0, 8.0), 4.0, color, 0.0, color);
            label(frame, Rect::new(x + 14.0, 12.0, 60.0, 26.0), text, color);
            frame.tooltip(
                status,
                bounds,
                if state.review_tick.is_some() {
                    "Read-only clip review. Esc returns to the game."
                } else if history {
                    "Read-only history. Space plays the recording."
                } else {
                    "Space plays or pauses the game."
                },
                12.0,
            );
            x += if compact { 74.0 } else { 84.0 };
        }
        let select = Rect::new(x, 12.0, 60.0, 26.0);
        let area = Rect::new(x + 65.0, 12.0, 52.0, 26.0);
        if frame.toggle_button("dir_select", select, "Select", 12.0, !*state.area) {
            *state.area = false;
            self.menu = Menu::None;
        }
        frame.tooltip(
            select,
            bounds,
            "Click to annotate. Shift-click adds a target.",
            12.0,
        );
        if frame.toggle_button("dir_area", area, "Area", 12.0, *state.area) {
            *state.area = !*state.area;
            self.menu = Menu::None;
            *state.tuning = false;
            self.guide = false;
        }
        frame.tooltip(
            area,
            bounds,
            "Drag across the scene to annotate a region.",
            12.0,
        );

        let help = Rect::new(bar.max.x - 36.0, 12.0, 30.0, 26.0);
        let tools = Rect::new(help.min.x - 63.0, 12.0, 58.0, 26.0);
        let short_notes = viewport.x < 640.;
        let width = if viewport.x < 360. {
            50.
        } else if short_notes {
            76.
        } else {
            132.
        };
        let notes = Rect::new(tools.min.x - width - 5.0, 12.0, width, 26.0);
        let agent_clicked = self.agent_button(frame, area, notes, bounds, state.agent);
        self.label.clear();
        let noun = if short_notes { "Notes" } else { "Annotations" };
        self.label.push_str(noun);
        if width >= 76. {
            let _ = write!(self.label, "  {}", state.editor.annotations.len());
        }
        if frame.toggle_button(
            "dir_notes",
            notes,
            &self.label,
            12.0,
            state.editor.inbox_open,
        ) || agent_clicked
        {
            self.menu = Menu::None;
            self.guide = false;
            *state.tuning = false;
            state.editor.toggle_inbox();
        }
        frame.tooltip(notes, bounds, "Open saved notes, rules and requests.", 12.0);
        let errors = state.status.compile_errors > 0;
        if frame.toggle_button(
            "dir_tools",
            tools,
            if errors { "Tools !" } else { "Tools" },
            12.0,
            matches!(self.menu, Menu::Tools | Menu::Diagnostics),
        ) {
            self.toggle(Menu::Tools);
        }
        frame.tooltip(
            tools,
            bounds,
            "Live tuning, agent camera, display and diagnostics",
            12.0,
        );
        if frame.toggle_button("dir_help", help, "?", 14.0, self.menu == Menu::Help) {
            self.toggle(Menu::Help);
        }
        frame.tooltip(help, bounds, "Controls and shortcuts (F1)", 12.0);

        self.speed_seconds = (self.speed_seconds - input.dt).max(0.0);
        if state.editor.visible() || *state.tuning {
            self.guide = false;
        }
        if self.menu != Menu::None {
            let panel = self.drawer(frame, viewport, &mut state);
            controls.push(panel);
            if input.mouse_pressed && !frame.hovered(&panel) && !frame.hovered(&bar) {
                self.menu = Menu::None;
            }
        } else if !state.editor.visible() && !*state.tuning {
            if self.speed_seconds > 0.0 && !*state.area {
                self.label.clear();
                let _ = write!(self.label, "{:.1} m/s", state.flycam.base_speed);
                let speed = Rect::new(8.0, 48.0, 96.0, 28.0);
                frame.panel(speed);
                label(frame, Rect::new(18.0, 48.0, 78.0, 28.0), &self.label, BLUE);
            } else if *state.area {
                let shape = Rect::new(area.min.x, 48.0, 100.0, 26.0);
                controls.push(shape);
                let name = if *state.cylinder { "Cylinder" } else { "Box" };
                if frame.button("zone_shape", shape, name, 12.0) {
                    *state.cylinder = !*state.cylinder;
                }
                frame.tooltip(shape, bounds, "Switch between box and cylinder", 12.0);
            } else if self.guide {
                let short = viewport.x < 550.0;
                let hint = if short {
                    "Click to annotate. Hold right to look."
                } else {
                    "Click to annotate. Hold right mouse to look. Move with WASD."
                };
                let width = (frame.measure_text(hint, 12.0).x + 82.0).min(bar.size().x);
                let guide = Rect::new(8.0, 48.0, width, 30.0);
                controls.push(guide);
                frame.panel(guide);
                label(frame, Rect::new(16.0, 48.0, width - 76.0, 30.0), hint, TEXT);
                let close = Rect::new(guide.max.x - 60.0, 51.0, 56.0, 24.0);
                if frame.button("dir_guide_close", close, "Got it", 12.0) {
                    self.guide = false;
                }
                frame.tooltip(
                    close,
                    bounds,
                    "Dismiss this guide. F1 shows all shortcuts.",
                    12.0,
                );
            }
        }
    }

    fn agent_button(
        &mut self,
        frame: &mut UiFrame<'_>,
        area: Rect,
        notes: Rect,
        bounds: Rect,
        agent: &AgentStatus,
    ) -> bool {
        let available = notes.min.x - area.max.x - 10.;
        if available < 14. {
            return false;
        }
        let (name, color) = agent_label(agent.connection);
        self.label.clear();
        self.label.push_str(name);
        if agent.queued > 0 {
            let _ = write!(self.label, "   {} waiting", agent.queued);
        }
        let room = available - 24.;
        if frame.measure_text(&self.label, 12.).x > room {
            self.label.clear();
            self.label.push_str(match agent.connection {
                AgentConnection::Offline => "Offline",
                AgentConnection::Connected => "Online",
                AgentConnection::Busy => "Busy",
                AgentConnection::NeedsInput => "Reply",
            });
            if agent.queued > 0 {
                let _ = write!(self.label, " +{}", agent.queued);
            }
        }
        let text_width = frame.measure_text(&self.label, 12.).x;
        let width = (text_width + 24.).min(available);
        let rect = Rect::new(notes.min.x - width - 5., 12., width, 26.);
        let clicked = frame.button("dir_agent", rect, "", 12.);
        let x = rect.min.x + (width - 8.).min(14.) * 0.5;
        frame.rounded_rect(Rect::new(x, 21., 8., 8.), 4., color, 0., color);
        if text_width <= room {
            label(
                frame,
                Rect::new(x + 13., 12., text_width, 26.),
                &self.label,
                TEXT,
            );
        }
        let hint = match agent.connection {
            AgentConnection::Offline if agent.queued == 0 => {
                "Agent offline. Requests are saved for retry."
            }
            AgentConnection::Offline => "Agent offline. Waiting to reconnect.",
            AgentConnection::NeedsInput => "Open Annotations to answer the agent.",
            _ => "View the current instruction and queue.",
        };
        frame.tooltip(rect, bounds, hint, 12.);
        clicked
    }

    fn drawer(
        &mut self,
        frame: &mut UiFrame<'_>,
        viewport: Vec2,
        state: &mut ToolbarState<'_>,
    ) -> Rect {
        let bounds = Rect::new(0.0, 0.0, viewport.x, viewport.y);
        let (title, desired_width, desired_height) = match self.menu {
            Menu::Help => ("Controls", 386.0_f32, 288.0_f32),
            Menu::Diagnostics => ("Diagnostics", 286.0, 156.0),
            _ => ("Tools", 224.0, 212.0),
        };
        let width = desired_width.min(viewport.x - 16.0);
        let height = desired_height
            .min(scrubber_y_for(viewport) - 54.0)
            .max(60.0);
        let x = viewport.x - width - 8.0;
        let panel = Rect::new(x, 48.0, width, height);
        frame.panel(panel);
        frame.border(panel, 1.0, [0.25, 0.31, 0.40, 1.0]);
        label(
            frame,
            Rect::new(x + 10.0, 52.0, width - 88.0, 26.0),
            title,
            BLUE,
        );
        let close = Rect::new(panel.max.x - 62.0, 52.0, 56.0, 24.0);
        if frame.button("dir_close", close, "Close", 12.0) {
            self.menu = Menu::None;
            return panel;
        }
        frame.tooltip(close, bounds, "Close (Esc)", 12.0);
        let mut y = panel.min.y + 34.0;
        if self.menu == Menu::Tools {
            let can_tune = !state.editor.read_only;
            let mut row = |name: &str, text: &str, selected: bool, tooltip: &str| {
                let rect = Rect::new(
                    x + 8.0,
                    y,
                    width - 16.0,
                    ((height - 38.0) / 6.0 - 4.0).min(25.0),
                );
                let clicked = frame.toggle_button(name, rect, text, 12.0, selected);
                frame.tooltip(rect, bounds, tooltip, 12.0);
                y += rect.size().y + 4.0;
                clicked
            };
            if row(
                "dir_tune",
                if can_tune {
                    "Live tuning"
                } else {
                    "Live tuning unavailable"
                },
                *state.tuning,
                if can_tune {
                    "Edit live values (F2)"
                } else {
                    "Return to Latest to edit values."
                },
            ) && can_tune
            {
                *state.tuning = !*state.tuning;
                self.menu = Menu::None;
            }
            if row(
                "dir_pip",
                "Agent camera",
                *state.pip,
                "Show the agent's view in a corner.",
            ) {
                *state.pip = !*state.pip;
                self.menu = Menu::None;
            }
            if row(
                "dir_markers",
                "Annotation markers",
                self.show_markers,
                "Show saved notes in the scene.",
            ) {
                self.show_markers = !self.show_markers;
            }
            if row(
                "dir_hud",
                "Game HUD",
                *state.game_hud,
                "Show the game's own HUD.",
            ) {
                *state.game_hud = !*state.game_hud;
            }
            if row(
                "dir_diagnostics",
                "Diagnostics",
                false,
                "Current tick, input and build errors.",
            ) {
                self.menu = Menu::Diagnostics;
            }
            if row(
                "dir_hide",
                "Hide controls",
                false,
                "Press H to show controls again.",
            ) {
                self.menu = Menu::None;
                *state.hide = true;
            }
        } else if self.menu == Menu::Diagnostics {
            for (caption, value) in [
                ("Latest tick", state.rewind.latest_tick.to_string()),
                (
                    "Viewing tick",
                    state
                        .review_tick
                        .or(state.rewind.scrubbed_tick)
                        .unwrap_or(state.rewind.latest_tick)
                        .to_string(),
                ),
                ("Build errors", state.status.compile_errors.to_string()),
                (
                    "Player input",
                    if state.status.input_locked {
                        "Agent control"
                    } else {
                        "Available"
                    }
                    .into(),
                ),
            ] {
                label(frame, Rect::new(x + 10.0, y, 135.0, 25.0), caption, TEXT);
                label(frame, Rect::new(x + 145.0, y, 112.0, 25.0), &value, BLUE);
                y += 27.0;
            }
        } else {
            let rows = [
                ("Click / Shift-click", "Select / add a target"),
                ("Right mouse", "Hold to look around"),
                ("WASD / Q E", "Fly / move down and up"),
                ("Wheel / Shift", "Speed / boost"),
                ("F / F2", "Focus / live tuning"),
                ("Space", "Play or pause"),
                ("Left / Right", "Step a tick, Shift for a second"),
                ("Enter / Shift-Enter", "Send / new line"),
                ("Ctrl or Cmd + S", "Save note, Shift for rule"),
                ("Delete / Ctrl or Cmd Z", "Delete / undo"),
                ("Esc / H / Tab", "Cancel / hide controls / exit"),
            ];
            let step = (height - 36.0) / rows.len() as f32;
            for (keys, action) in rows {
                label(frame, Rect::new(x + 10.0, y, 148.0, step), keys, BLUE);
                label(
                    frame,
                    Rect::new(x + 160.0, y, width - 164.0, step),
                    action,
                    TEXT,
                );
                y += step;
            }
        }
        panel
    }
}
