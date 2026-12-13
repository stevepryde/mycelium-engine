//! Screen-space popover for a draft, or the saved conversation at an annotation.

use super::text::{LINE, wrap};
use super::{AnnotationEditor, EditorCommand, Mode};
use glam::Vec2;
use mycelium_protocol::AgentStatus;
use mycelium_protocol::wire::{AnnotationKind, AnnotationStatus, DirectorAnnotation};
use sgl_2d::canvas::draw::{Rect, SpriteInstance};
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::{IconButton, UiFrame, UiInput};
use std::fmt::Write;

pub(super) const TEXT: [f32; 4] = [0.91, 0.93, 0.96, 1.0];
pub(super) const MUTED: [f32; 4] = [0.69, 0.74, 0.81, 1.0];
pub(super) const ACCENT: [f32; 4] = [0.45, 0.76, 1.0, 1.0];
const WEB: bool = cfg!(target_arch = "wasm32");
const WARNING: [f32; 4] = [1., 0.75, 0.32, 1.];

pub(super) fn label(frame: &mut UiFrame<'_>, area: Rect, msg: &str, size: f32, color: [f32; 4]) {
    let clip = frame.clip();
    let Some(visible) = area.intersection(&clip.unwrap_or(area)) else {
        return;
    };
    frame.set_clip(Some(visible));
    frame.label(
        area,
        msg,
        &TextStyle::new(size, color),
        HAlign::Left,
        VAlign::Center,
    );
    frame.set_clip(clip);
}

fn status(note: &DirectorAnnotation) -> (&'static str, [f32; 4]) {
    match (note.kind, note.status) {
        (_, AnnotationStatus::Resolved) => ("Resolved", MUTED),
        (AnnotationKind::Rule, _) => ("Rule", WARNING),
        (AnnotationKind::Note, _) => ("Note", TEXT),
        (_, AnnotationStatus::Queued) => ("Queued", ACCENT),
        (_, AnnotationStatus::Working) => ("Working", ACCENT),
        (_, AnnotationStatus::NeedsInput) => ("Needs input", WARNING),
        (_, AnnotationStatus::Ready) => ("Ready to review", [0.52, 0.91, 0.70, 1.]),
        (_, AnnotationStatus::Saved) => ("Saved", TEXT),
    }
}

struct Panel {
    bounds: Rect,
    body: Rect,
}

impl Panel {
    fn row(&self, y: f32, h: f32) -> Rect {
        Rect::new(self.body.min.x, y, self.body.size().x, h)
    }

    fn button(&self, frame: &mut UiFrame<'_>, rect: Rect, name: &str, hint: &str) -> bool {
        let hit = frame.button(name, rect, name, 12.);
        frame.tooltip(rect, self.bounds, hint, 12.);
        hit
    }
}

fn slot(row: Rect, index: usize, count: usize) -> Rect {
    let w = (row.size().x + 5.) / count as f32;
    Rect::new(
        row.min.x + index as f32 * w,
        row.min.y,
        w - 5.,
        row.size().y,
    )
}

impl AnnotationEditor {
    pub(crate) fn draw(
        &mut self,
        frame: &mut UiFrame<'_>,
        input: &UiInput,
        viewport: Vec2,
        bottom_y: f32,
        agent: &AgentStatus,
    ) {
        if !self.visible() {
            return;
        }
        // An entire press/release can arrive before one redraw. The press that
        // opened this popover belongs to the world or marker, never its buttons.
        if self.panel.is_none() && input.mouse_pressed {
            return;
        }
        let bounds = Rect::new(0., 0., viewport.x, viewport.y);
        let available = (bottom_y - 60.).max(0.);
        let (width, height) = if self.comparison.is_some() {
            (
                viewport.x - 16.,
                if self.show_current { 44. } else { available },
            )
        } else if self.inbox_open || self.mode == Mode::Detail {
            (418., available)
        } else if self.mode == Mode::Closed {
            (420., 70.)
        } else {
            let extra = 32. * (u8::from(self.inspect) + u8::from(self.zone.is_some())) as f32;
            (
                382.,
                176. + extra + if self.error.is_some() { 24. } else { 0. },
            )
        };
        let mut w = width.min((viewport.x - 16.).max(0.));
        let h = height.min(available);
        let mut x = viewport.x - w - 8.;
        let mut y = 50.;
        if !self.inbox_open
            && let Some(p) = self.anchor
        {
            // Keep the selected surface visible even in a narrow editor window.
            w = w.min((p.x.max(viewport.x - p.x) - 26.).max(290.));
            x = if p.x + 18. + w <= viewport.x - 8. {
                p.x + 18.
            } else {
                (p.x - w - 18.).max(8.)
            };
            y = (p.y - h * 0.35).clamp(50., (bottom_y - h - 8.).max(50.));
        }
        let outer = Rect::new(x, y, w, h);
        self.panel = Some(outer);
        let mut panel = Panel {
            bounds,
            body: Rect::new(x + 10., y + 9., w - 20., h - 18.),
        };
        frame.overlay_panel_begin(outer);
        frame.set_clip(Some(outer));
        let close = Rect::new(outer.max.x - 36., y + 8., 26., 24.);
        let dismissed = panel.button(frame, close, "X", "Close (Esc)");
        if let Some(message) = &self.error {
            let line = panel.row(panel.body.max.y - 21., 20.);
            label(frame, line, message, 12., WARNING);
            frame.tooltip(line, bounds, message, 12.);
            panel.body.max.y -= 25.;
        }
        let title = Rect::new(x + 10., y + 8., w - 52., 24.);
        if self.comparison.is_some() {
            self.draw_comparison(frame, &panel);
        } else if self.inbox_open {
            label(frame, title, "Annotations", 14., TEXT);
            let (name, color) = crate::hud_toolbar::agent_label(agent.connection);
            self.label.clear();
            let _ = write!(self.label, "{name}   {} waiting", agent.queued);
            let mut connection = title;
            connection.min.x += 104.;
            label(frame, connection, &self.label, 12., color);
            self.draw_list(frame, &panel, agent.active.as_deref());
        } else if self.mode == Mode::Detail {
            self.draw_detail(frame, &panel, title);
        } else if self.mode == Mode::Closed {
            label(frame, title, "Annotations", 14., TEXT);
        } else {
            self.draw_draft(frame, input, &panel, title);
        }
        frame.set_clip(None);
        frame.overlay_panel_end();
        if dismissed {
            self.dismiss();
        }
    }

    fn draw_comparison(&mut self, frame: &mut UiFrame<'_>, panel: &Panel) {
        let b = panel.body;
        label(
            frame,
            panel.row(b.min.y, 24.),
            if self.show_current {
                "Current"
            } else {
                "Before"
            },
            14.,
            TEXT,
        );
        let image = panel.row(b.min.y + 31., b.size().y - 31.);
        if let Some(tex) = self.comparison
            && !self.show_current
            && self.comparison_size.min_element() > 0.
            && image.size().min_element() > 0.
        {
            frame.sprite(SpriteInstance {
                scale: Vec2::splat((image.size() / self.comparison_size).min_element()),
                ..SpriteInstance::new(tex, image.min + image.size() * 0.5)
            });
        }
        if panel.button(
            frame,
            Rect::new(b.min.x + 70., b.min.y, 116., 24.),
            if self.show_current {
                "Show before"
            } else {
                "Show current"
            },
            "Compare the screenshot with the current view",
        ) {
            self.show_current = !self.show_current;
        }
    }

    fn draw_list(&mut self, frame: &mut UiFrame<'_>, panel: &Panel, active: Option<&str>) {
        let b = panel.body;
        let area = panel.row(b.min.y + 32., b.size().y - 32.);
        if self.annotations.is_empty() && active.is_none() {
            label(
                frame,
                panel.row(area.min.y, 24.),
                "Click an object to add a note or rule.",
                13.,
                MUTED,
            );
            return;
        }
        let mut selected = None;
        let row_h = 52.;
        let summary = if let Some(text) = active {
            wrap(frame, text, area.size().x - 16., &mut self.detail_lines);
            (self.detail_lines.len() + 1) as f32 * LINE + 8.
        } else {
            0.
        };
        frame.scroll_area_begin(
            "annotation_list",
            area,
            self.annotations.len() as f32 * row_h + summary,
            &mut self.list_offset,
        );
        let top = area.min.y - self.list_offset;
        if let Some(text) = active {
            label(
                frame,
                panel.row(top, LINE),
                "Current instruction",
                12.,
                ACCENT,
            );
            for (i, line) in self.detail_lines.iter().enumerate() {
                let y = top + (i + 1) as f32 * LINE;
                label(frame, panel.row(y, LINE), &text[line.clone()], 13., TEXT);
            }
        }
        for (i, note) in self.annotations.iter().rev().enumerate() {
            let y = top + summary + i as f32 * row_h;
            if y + row_h < area.min.y {
                continue;
            }
            if y >= area.max.y {
                break;
            }
            let row = panel.row(y, row_h - 4.);
            if frame.button(&note.id, row, "", 12.) {
                selected = Some(note.id.clone());
            }
            let (state, color) = status(note);
            label(
                frame,
                Rect::new(row.min.x + 8., y + 4., 110., 18.),
                state,
                12.,
                color,
            );
            label(
                frame,
                Rect::new(row.min.x + 126., y + 4., row.size().x - 146., 18.),
                &note.author,
                12.,
                MUTED,
            );
            label(
                frame,
                Rect::new(row.min.x + 8., y + 22., row.size().x - 28., 20.),
                note.text.lines().next().unwrap_or_default(),
                13.,
                TEXT,
            );
            frame.tooltip(row, panel.bounds, "Open annotation", 12.);
        }
        frame.scroll_area_end(&mut self.list_offset);
        if let Some(id) = selected {
            self.open_annotation(&id);
        }
    }

    fn draw_detail(&mut self, frame: &mut UiFrame<'_>, panel: &Panel, title: Rect) {
        let Some(note) = self
            .annotations
            .iter()
            .find(|n| Some(&n.id) == self.opened.as_ref())
        else {
            label(frame, title, "Annotation removed", 14., MUTED);
            return;
        };
        let (name, color) = status(note);
        let back = Rect::new(title.min.x, title.min.y, 68., 24.);
        if panel.button(frame, back, "All notes", "Open the annotations list") {
            self.inbox_open = true;
        }
        label(
            frame,
            Rect::new(back.max.x + 9., title.min.y, title.size().x - 77., 24.),
            name,
            14.,
            color,
        );
        let b = panel.body;
        let conversation = panel.row(b.min.y + 31., b.size().y - 95.);
        let messages = std::iter::once((note.author.as_str(), note.text.as_str())).chain(
            note.replies
                .iter()
                .map(|reply| (reply.author.as_str(), reply.text.as_str())),
        );
        let width = conversation.size().x - 16.;
        let height = messages
            .clone()
            .map(|(_, msg)| {
                wrap(frame, msg, width, &mut self.detail_lines);
                (self.detail_lines.len() + 2) as f32 * LINE
            })
            .sum();
        frame.scroll_area_begin(
            "annotation_detail",
            conversation,
            height,
            &mut self.detail_offset,
        );
        let mut y = conversation.min.y - self.detail_offset;
        for (author, msg) in messages {
            label(frame, panel.row(y, LINE), author, 12., ACCENT);
            y += LINE;
            wrap(frame, msg, width, &mut self.detail_lines);
            for line in &self.detail_lines {
                label(frame, panel.row(y, LINE), &msg[line.clone()], 13., TEXT);
                y += LINE;
            }
            y += LINE;
        }
        frame.scroll_area_end(&mut self.detail_offset);

        let row = panel.row(b.max.y - 57., 26.);
        let compare = !WEB && note.screenshot_path.is_some();
        let replay = note.clip.is_some() && (!WEB || note.tape_path.is_none());
        let count = 2 + usize::from(compare) + usize::from(replay);
        if panel.button(
            frame,
            slot(row, 0, count),
            "View",
            "Return to the saved camera",
        ) {
            self.command = Some(EditorCommand::ReturnToView(note.id.clone()));
        }
        if panel.button(
            frame,
            slot(row, 1, count),
            "Copy",
            "Copy text and reference for an agent",
        ) {
            let mut message = note.text.clone();
            for reply in &note.replies {
                let _ = write!(message, "\n{}: {}", reply.author, reply.text);
            }
            let _ = write!(
                message,
                "\n\nMycelium annotation {} (tick {})",
                note.id, note.tick
            );
            self.command = Some(EditorCommand::Copy(message));
        }
        if compare
            && panel.button(
                frame,
                slot(row, 2, count),
                "Compare",
                "Show the original screenshot at this viewpoint",
            )
        {
            self.command = Some(EditorCommand::Compare(note.id.clone()));
        }
        if replay
            && panel.button(
                frame,
                slot(row, count - 1, count),
                "Replay",
                "View the recorded clip",
            )
        {
            self.command = Some(EditorCommand::Replay(note.id.clone()));
        }
        let row = panel.row(b.max.y - 26., 26.);
        let instruction = note.kind == AnnotationKind::Instruction;
        let count = if instruction && note.status != AnnotationStatus::Resolved {
            3
        } else {
            2
        };
        if panel.button(
            frame,
            slot(row, 0, count),
            "Delete",
            "Remove annotation (Delete). Undo with Ctrl/Cmd+Z",
        ) {
            self.command = Some(EditorCommand::Delete(note.id.clone()));
        }
        if count == 3 {
            if note.status == AnnotationStatus::Queued {
                if panel.button(
                    frame,
                    slot(row, 1, count),
                    "Retry",
                    "Try delivering the queued request again",
                ) {
                    self.command = Some(EditorCommand::Retry(note.id.clone()));
                }
            } else if panel.button(
                frame,
                slot(row, 1, count),
                "Resolve",
                "Accept the result and close the request",
            ) {
                self.command = Some(EditorCommand::Resolve(note.id.clone()));
            }
        }
        let (action, hint) = if instruction {
            ("Reply", "Write a follow-up to the agent")
        } else {
            ("Edit", "Edit this saved note or rule")
        };
        if panel.button(frame, slot(row, count - 1, count), action, hint) {
            self.error = None;
            self.cursor = super::text::Cursor::default();
            self.mode = if instruction {
                self.draft.clear();
                Mode::Reply
            } else {
                self.edit_revision = Some(note.revision);
                self.draft.clone_from(&note.text);
                self.cursor.end(&self.draft);
                Mode::Edit(note.kind)
            };
        }
    }

    fn draw_draft(&mut self, frame: &mut UiFrame<'_>, input: &UiInput, panel: &Panel, title: Rect) {
        let b = panel.body;
        let mut text_top = b.min.y + 31.;
        self.label.clear();
        self.label.push_str(match self.mode {
            Mode::Edit(AnnotationKind::Rule) => "Edit rule",
            Mode::Edit(_) => "Edit note",
            Mode::Reply => "Reply to agent",
            _ if self.zone.is_some() => "Area",
            _ if self.selected.len() > 1 => "Multiple objects",
            _ if !self.target_label.is_empty() => &self.target_label,
            _ if !self.selected.is_empty() => "Selection",
            _ => "Clip",
        });
        if let Some(clip) = &self.clip {
            self.label.push(' ');
            self.label.push_str(&clip.name);
        }
        if let Some(target) = self.selected.last() {
            let mut header = title;
            header.max.x -= 175.;
            let size = if header.size().x < 100. { 12. } else { 13. };
            if frame.measure_text(&self.label, size).x > header.size().x {
                frame.tooltip(header, panel.bounds, &self.label, 12.);
                let limit = header.size().x - frame.measure_text("…", size).x;
                let end = self.label.char_indices().find_map(|(i, c)| {
                    (frame.measure_text(&self.label[..i + c.len_utf8()], size).x > limit)
                        .then_some(i)
                });
                if let Some(end) = end {
                    self.label.truncate(end);
                    self.label.push('…');
                }
            }
            label(frame, header, &self.label, size, TEXT);
            let actions = Rect::new(title.max.x - 170., title.min.y, 170., 24.);
            if panel.button(
                frame,
                slot(actions, 0, 3),
                "Focus",
                "Move the camera closer",
            ) {
                self.command = Some(EditorCommand::Focus);
            }
            if panel.button(
                frame,
                slot(actions, 1, 3),
                "Inspect",
                "Show position, distance and material",
            ) {
                self.inspect = !self.inspect;
            }
            if !self.read_only
                && panel.button(
                    frame,
                    slot(actions, 2, 3),
                    "Teleport",
                    "Move the player to this point",
                )
            {
                self.command = Some(EditorCommand::Teleport);
            }
            if self.inspect {
                let p = target.position.local;
                self.label.clear();
                let _ = write!(
                    self.label,
                    "{:.1} m   ({:.1}, {:.1}, {:.1})   {}",
                    target.distance, p.x, p.y, p.z, target.material
                );
                let info = panel.row(text_top, 24.);
                label(frame, info, &self.label, 12., MUTED);
                frame.tooltip(info, panel.bounds, &self.label, 12.);
                text_top += 32.;
            }
        } else {
            label(frame, title, &self.label, 14., TEXT);
        }
        if self.mode == Mode::Reply
            && let Some(question) = self
                .annotations
                .iter()
                .find(|a| Some(&a.id) == self.opened.as_ref())
                .and_then(|a| a.replies.last())
        {
            let info = panel.row(text_top, LINE);
            label(
                frame,
                info,
                question.text.lines().next().unwrap_or_default(),
                13.,
                MUTED,
            );
            frame.tooltip(info, panel.bounds, &question.text, 12.);
            text_top += 24.;
        }
        if let Some(zone) = self.zone.as_mut() {
            let row = panel.row(text_top, 24.);
            let size = &mut zone.half_extents;
            let axes: &[(&str, &str, &str)] = if zone.cylinder {
                &[("Diameter", "-D", "+D"), ("Height", "-H", "+H")]
            } else {
                &[
                    ("Width", "-W", "+W"),
                    ("Height", "-H", "+H"),
                    ("Depth", "-D", "+D"),
                ]
            };
            for (axis, &(name, less, more)) in axes.iter().enumerate() {
                let field = slot(row, axis, axes.len());
                let btn = |x| Rect::new(x, field.min.y, 20., 24.);
                if panel.button(frame, btn(field.min.x), less, "Reduce by 0.5 m") {
                    size[axis] = (size[axis] - 0.25).max(0.25);
                }
                if panel.button(frame, btn(field.max.x - 20.), more, "Increase by 0.5 m") {
                    size[axis] += 0.25;
                }
                self.label.clear();
                let _ = write!(self.label, "{:.1} m", size[axis] * 2.);
                label(
                    frame,
                    Rect::new(field.min.x + 24., field.min.y, field.size().x - 46., 24.),
                    &self.label,
                    12.,
                    TEXT,
                );
                frame.tooltip(field, panel.bounds, name, 12.);
            }
            if zone.cylinder {
                size.z = size.x;
            }
            text_top += 32.;
        }

        let area = panel.row(text_top, (b.max.y - text_top - 34.).max(26.));
        let hint = if self.mode == Mode::Reply {
            "Reply to the agent..."
        } else {
            "Write a note, rule or instruction..."
        };
        self.cursor.draw(frame, input, area, &self.draft, hint);
        let buttons = panel.row(b.max.y - 26., 26.);
        let reply = self.mode == Mode::Reply;
        let count = if self.mode == Mode::Compose { 3 } else { 2 };
        let mut action = |kind, rect, name, hint| {
            let hit = frame.icon_button(
                name,
                rect,
                name,
                12.,
                IconButton {
                    selected: kind == AnnotationKind::Instruction || self.mode == Mode::Edit(kind),
                    disabled: self.draft.trim().is_empty(),
                },
            );
            frame.tooltip(rect, panel.bounds, hint, 12.);
            if hit {
                self.submit(kind);
            }
        };
        let hint = "Enter sends. Shift+Enter inserts a line break.";
        if reply {
            action(AnnotationKind::Instruction, buttons, "Send reply", hint);
        } else {
            action(
                AnnotationKind::Note,
                slot(buttons, 0, count),
                "Save note",
                "Keep for reference (Ctrl/Cmd+S)",
            );
            action(
                AnnotationKind::Rule,
                slot(buttons, 1, count),
                "Save rule",
                "Apply to future changes (Ctrl/Cmd+Shift+S)",
            );
            if count == 3 {
                action(
                    AnnotationKind::Instruction,
                    slot(buttons, 2, count),
                    "Send to agent",
                    hint,
                );
            }
        }
    }
}
