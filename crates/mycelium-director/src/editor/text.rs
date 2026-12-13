//! The SGL line editor is single-line. Keep a UTF-8 caret across wrapped rows
//! so Return can send while Shift+Return inserts a literal newline.

use super::panels::{ACCENT, MUTED, TEXT, label};
use sgl_2d::canvas::draw::Rect;
use sgl_2d::ui::{UiFrame, UiInput};
use std::ops::Range;
use winit::keyboard::KeyCode;

pub(super) const LINE: f32 = 18.0;
const SIZE: f32 = 13.0;

#[derive(Default)]
pub(super) struct Cursor {
    caret: usize,
    mark: usize,
    lines: Vec<Range<usize>>,
    offset: f32,
    reveal: bool,
    dragging: bool,
    undo: Vec<(String, usize)>,
}

impl Cursor {
    pub fn selection(&self) -> Range<usize> {
        self.mark.min(self.caret)..self.mark.max(self.caret)
    }

    fn move_to(&mut self, to: usize, shift: bool) {
        self.caret = to;
        if !shift {
            self.mark = to;
        }
        self.reveal = true;
    }

    pub fn end(&mut self, s: &str) {
        self.move_to(s.len(), false);
    }

    pub fn insert(&mut self, s: &mut String, text: &str) {
        let range = self.selection();
        if range.is_empty() && text.is_empty() {
            return;
        }
        if self.undo.len() >= 32 {
            self.undo.remove(0);
        }
        self.undo.push((s.clone(), self.caret));
        let at = range.start;
        let clean = text.replace("\r\n", "\n").replace('\r', "\n");
        s.replace_range(range, &clean);
        self.move_to(at + clean.len(), false);
        self.lines.clear();
    }

    pub fn key(
        &mut self,
        s: &mut String,
        code: KeyCode,
        text: Option<&str>,
        shift: bool,
        ctrl: bool,
    ) {
        let range = self.selection();
        let prev = s[..self.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.caret + s[self.caret..].chars().next().map_or(0, char::len_utf8);
        let row = self.row();
        match code {
            KeyCode::KeyA if ctrl => {
                self.mark = 0;
                self.move_to(s.len(), true);
            }
            KeyCode::KeyZ if ctrl => {
                if let Some((before, caret)) = self.undo.pop() {
                    *s = before;
                    self.move_to(caret, false);
                    self.lines.clear();
                }
            }
            KeyCode::Home => self.move_to(self.lines.get(row).map_or(0, |r| r.start), shift),
            KeyCode::End => self.move_to(self.lines.get(row).map_or(s.len(), |r| r.end), shift),
            KeyCode::ArrowLeft => self.move_to(
                if !shift && !range.is_empty() {
                    range.start
                } else {
                    prev
                },
                shift,
            ),
            KeyCode::ArrowRight => self.move_to(
                if !shift && !range.is_empty() {
                    range.end
                } else {
                    next
                },
                shift,
            ),
            KeyCode::ArrowUp | KeyCode::ArrowDown => {
                let dest = if code == KeyCode::ArrowUp {
                    row.saturating_sub(1)
                } else {
                    row + 1
                };
                if let (Some(from), Some(to)) = (self.lines.get(row), self.lines.get(dest)) {
                    let col = s[from.start..self.caret].chars().count();
                    let at = s[to.clone()]
                        .char_indices()
                        .nth(col)
                        .map_or(to.end, |(i, _)| to.start + i);
                    self.move_to(at, shift);
                }
            }
            KeyCode::Backspace | KeyCode::Delete => {
                if range.is_empty() {
                    self.mark = if code == KeyCode::Backspace {
                        prev
                    } else {
                        next
                    };
                }
                self.insert(s, "");
            }
            _ => {
                if !ctrl
                    && let Some(t) = text
                    && !t.chars().any(char::is_control)
                {
                    self.insert(s, t);
                }
            }
        }
    }

    fn row(&self) -> usize {
        self.lines
            .partition_point(|r| r.start <= self.caret)
            .saturating_sub(1)
    }

    pub fn draw(
        &mut self,
        frame: &mut UiFrame<'_>,
        input: &UiInput,
        area: Rect,
        s: &str,
        hint: &str,
    ) {
        frame.rounded_rect(area, 4.0, [0.07, 0.09, 0.12, 1.0], 1.0, ACCENT);
        let body = Rect::new(
            area.min.x + 7.,
            area.min.y + 4.,
            area.size().x - 12.,
            area.size().y - 8.,
        );
        wrap(frame, s, body.size().x - 18., &mut self.lines);
        if self.reveal {
            let y = self.row() as f32 * LINE;
            self.offset = self.offset.min(y).max(y + LINE - body.size().y);
            self.reveal = false;
        }
        frame.scroll_area_begin(
            "annotation_text",
            body,
            self.lines.len() as f32 * LINE,
            &mut self.offset,
        );
        if input.mouse_pressed {
            self.dragging = frame.hovered(&body);
        }
        if self.dragging && (input.mouse_down || input.mouse_pressed) {
            let row = ((input.mouse_pos.y - body.min.y + self.offset) / LINE) as usize;
            let line = &self.lines[row.min(self.lines.len() - 1)];
            let mut x = 0.;
            let mut at = line.end;
            for (i, ch) in s[line.clone()].char_indices() {
                let next = frame
                    .measure_text(&s[line.start..line.start + i + ch.len_utf8()], SIZE)
                    .x;
                if input.mouse_pos.x - body.min.x < (x + next) * 0.5 {
                    at = line.start + i;
                    break;
                }
                x = next;
            }
            self.move_to(at, !input.mouse_pressed || input.shift);
        }
        if !input.mouse_down {
            self.dragging = false;
        }
        let range = self.selection();
        let caret_row = self.row();
        for (i, line) in self.lines.iter().enumerate() {
            let y = body.min.y + i as f32 * LINE - self.offset;
            if y + LINE < body.min.y || y >= body.max.y {
                continue;
            }
            let area = Rect::new(body.min.x, y, body.size().x, LINE);
            let start = line.start.max(range.start);
            let end = line.end.min(range.end);
            if start < end {
                let x = frame.measure_text(&s[line.start..start], SIZE).x;
                let width = frame.measure_text(&s[start..end], SIZE).x;
                frame.rect(
                    Rect::new(area.min.x + x, y, width, LINE),
                    [0.2, 0.42, 0.66, 1.],
                );
            }
            if s.is_empty() {
                label(frame, area, hint, SIZE, MUTED);
            } else {
                label(frame, area, &s[line.clone()], SIZE, TEXT);
            }
            if i == caret_row {
                let dx = frame.measure_text(&s[line.start..self.caret], SIZE).x;
                frame.rect(Rect::new(area.min.x + dx, y + 1., 1.5, LINE - 2.), ACCENT);
            }
        }
        frame.scroll_area_end(&mut self.offset);
    }
}

pub(super) fn wrap(frame: &UiFrame<'_>, text: &str, width: f32, lines: &mut Vec<Range<usize>>) {
    lines.clear();
    let mut start = 0;
    let mut word = 0;
    for (at, ch) in text.char_indices() {
        let end = at + ch.len_utf8();
        if ch == '\n' {
            lines.push(start..at);
            start = end;
            continue;
        }
        if at > start && frame.measure_text(&text[start..end], SIZE).x > width {
            let next = if word > start { word } else { at };
            lines.push(start..next);
            start = next;
        }
        if ch.is_whitespace() {
            word = end;
        }
    }
    lines.push(start..text.len());
}
