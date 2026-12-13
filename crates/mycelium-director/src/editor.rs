//! A selection is a draft. Only an explicit save or send requests a durable change.
//! The window owns capture, storage and delivery, and acknowledges a successful save
//! by closing the draft. A failed save leaves both the text and its targets intact.

mod panels;
mod text;

use crate::HoverTarget;
use glam::Vec2;
use mycelium_protocol::wire::{
    AnnotationKind, DirectorAnnotation, RewindClipBookmark, SpatialZone,
};
use sgl_2d::assets::{Handle, Texture};
use sgl_2d::canvas::draw::Rect;
use winit::keyboard::KeyCode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorCommand {
    Save(AnnotationKind),
    Update(String, AnnotationKind),
    FollowUp(String),
    Retry(String),
    Resolve(String),
    Delete(String),
    Undo,
    Focus,
    Teleport,
    ReturnToView(String),
    Compare(String),
    Replay(String),
    Copy(String),
    Paste,
}

#[derive(Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Closed,
    Compose,
    Detail,
    Edit(AnnotationKind),
    Reply,
}

#[derive(Default)]
pub struct AnnotationEditor {
    pub annotations: Vec<DirectorAnnotation>,
    pub selected: Vec<HoverTarget>,
    /// Optional display name resolved by the game, e.g. a prefab name.
    pub target_label: String,
    pub zone: Option<SpatialZone>,
    pub clip: Option<RewindClipBookmark>,
    pub draft: String,
    /// Version of the note or rule at the moment editing began.
    pub edit_revision: Option<u64>,
    pub inbox_open: bool,
    pub suspended: bool,
    /// Disables live mutation actions while viewing history.
    pub read_only: bool,
    pub comparison: Option<Handle<Texture>>,
    pub comparison_size: Vec2,
    show_current: bool,
    pub command: Option<EditorCommand>,
    pub error: Option<String>,
    mode: Mode,
    opened: Option<String>,
    anchor: Option<Vec2>,
    panel: Option<Rect>,
    cursor: text::Cursor,
    list_offset: f32,
    detail_offset: f32,
    detail_lines: Vec<std::ops::Range<usize>>,
    inspect: bool,
    label: String,
}

impl AnnotationEditor {
    pub fn visible(&self) -> bool {
        self.mode != Mode::Closed || self.inbox_open || self.error.is_some()
    }

    pub fn captures_keyboard(&self) -> bool {
        !self.suspended && !self.inbox_open && self.has_draft()
    }

    pub fn has_draft(&self) -> bool {
        matches!(self.mode, Mode::Compose | Mode::Edit(_) | Mode::Reply)
    }

    pub fn pointer_over(&self, pos: Vec2) -> bool {
        !self.suspended
            && self.visible()
            && self
                .panel
                .is_some_and(|r| pos.cmpge(r.min).all() && pos.cmplt(r.max).all())
    }

    pub fn open_id(&self) -> Option<&str> {
        self.opened.as_deref()
    }

    pub fn cancel(&mut self) {
        self.command = None;
        self.selected.clear();
        self.target_label.clear();
        self.zone = None;
        self.clip = None;
        self.draft.clear();
        self.edit_revision = None;
        self.cursor = text::Cursor::default();
        self.error = None;
        self.mode = Mode::Closed;
        self.opened = None;
        self.comparison = None;
        self.show_current = false;
        self.panel = None;
        self.anchor = None;
        self.inbox_open = false;
        self.suspended = false;
        self.inspect = false;
    }

    pub fn select(&mut self, hit: HoverTarget, pos: Vec2, additive: bool) {
        if !additive || self.mode != Mode::Compose {
            self.cancel();
        }
        if let Some(i) = self.selected.iter().position(|t| {
            t.entity == hit.entity && (hit.entity.is_some() || t.position == hit.position)
        }) {
            self.selected.remove(i);
            if self.selected.is_empty() && self.zone.is_none() && self.clip.is_none() {
                self.cancel();
                return;
            }
        } else {
            self.selected.push(hit);
        }
        self.target_label.clear();
        self.compose(pos);
    }

    pub fn select_zone(&mut self, mut zone: SpatialZone, pos: Vec2) {
        self.cancel();
        if zone.cylinder {
            let radius = zone.half_extents.x.max(zone.half_extents.z);
            zone.half_extents.x = radius;
            zone.half_extents.z = radius;
        }
        self.zone = Some(zone);
        self.compose(pos);
    }

    pub fn select_clip(&mut self, clip: RewindClipBookmark, pos: Vec2) {
        if self.mode != Mode::Compose {
            self.cancel();
        }
        self.clip = Some(clip);
        self.compose(pos);
    }

    fn compose(&mut self, pos: Vec2) {
        self.inbox_open = false;
        self.suspended = false;
        self.mode = Mode::Compose;
        self.anchor = Some(pos);
        self.panel = None;
    }

    pub fn open_annotation(&mut self, id: &str) {
        self.cancel();
        self.opened = Some(id.to_owned());
        self.detail_offset = 0.0;
        self.mode = Mode::Detail;
    }

    pub fn toggle_inbox(&mut self) {
        self.inbox_open = !self.inbox_open;
        self.list_offset = 0.;
        self.comparison = None;
        self.show_current = false;
        self.suspended = false;
    }

    fn dismiss(&mut self) {
        if self.comparison.take().is_some() {
            self.show_current = false;
            return;
        }
        if self.inbox_open {
            self.inbox_open = false;
        } else if matches!(self.mode, Mode::Edit(_) | Mode::Reply) {
            self.mode = Mode::Detail;
            self.edit_revision = None;
            self.error = None;
            self.draft.clear();
            self.cursor = text::Cursor::default();
        } else {
            self.cancel();
        }
    }

    fn submit(&mut self, kind: AnnotationKind) {
        if self.draft.trim().is_empty() || self.command.is_some() {
            return;
        }
        if let Some(revision) = self.edit_revision
            && !self
                .annotations
                .iter()
                .any(|a| self.opened.as_ref() == Some(&a.id) && a.revision == revision)
        {
            self.error = Some("This annotation changed. Copy your edit and reopen it.".into());
            return;
        }
        self.command = match (&self.mode, &self.opened) {
            (Mode::Compose, _) => Some(EditorCommand::Save(kind)),
            (Mode::Edit(_), Some(id)) => Some(EditorCommand::Update(id.clone(), kind)),
            (Mode::Reply, Some(id)) => Some(EditorCommand::FollowUp(id.clone())),
            _ => None,
        };
    }

    pub fn insert_text(&mut self, text: &str) {
        if self.captures_keyboard() {
            self.cursor.insert(&mut self.draft, text);
        }
    }

    /// Call for key-down before dispatching shortcuts to the HUD, flycam or gameplay.
    pub fn handle_key(
        &mut self,
        code: KeyCode,
        text: Option<&str>,
        repeat: bool,
        shift: bool,
        ctrl: bool,
    ) -> bool {
        if self.suspended {
            return false;
        }
        if code == KeyCode::Escape && self.visible() {
            if !repeat {
                self.dismiss();
            }
            return true;
        }
        if !self.captures_keyboard() {
            let command = match code {
                KeyCode::KeyZ if ctrl => Some(EditorCommand::Undo),
                KeyCode::Delete if !self.inbox_open => {
                    self.opened.clone().map(EditorCommand::Delete)
                }
                _ => None,
            };
            if let Some(cmd) = command {
                if !repeat {
                    self.command = Some(cmd);
                }
                return true;
            }
            return false;
        }
        match code {
            KeyCode::Enter | KeyCode::NumpadEnter => {
                if !repeat {
                    if shift {
                        self.insert_text("\n");
                    } else {
                        let kind = if let Mode::Edit(kind) = self.mode {
                            kind
                        } else {
                            AnnotationKind::Instruction
                        };
                        self.submit(kind);
                    }
                }
            }
            KeyCode::KeyS if ctrl && !repeat && self.mode != Mode::Reply => {
                self.submit(if shift {
                    AnnotationKind::Rule
                } else {
                    AnnotationKind::Note
                });
            }
            KeyCode::KeyV if ctrl && !repeat => self.command = Some(EditorCommand::Paste),
            KeyCode::KeyC | KeyCode::KeyX if ctrl && !repeat => {
                let range = self.cursor.selection();
                if !range.is_empty() {
                    self.command = Some(EditorCommand::Copy(self.draft[range].to_owned()));
                    if code == KeyCode::KeyX {
                        self.insert_text("");
                    }
                }
            }
            KeyCode::Space if !ctrl => self.insert_text(" "),
            _ => self.cursor.key(&mut self.draft, code, text, shift, ctrl),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mycelium_protocol::AnnotationStatus;
    use sgl_2d::assets::Assets;
    use sgl_2d::canvas::{draw::DrawList, text::TextRenderer};
    use sgl_2d::ui::{Ui, UiInput};

    // Exercise the actual detail popover. A bottom-right click should edit an
    // existing rule, but answer a question on an agent instruction.
    fn open_detail_action(kind: AnnotationKind, status: AnnotationStatus) -> AnnotationEditor {
        let mut editor = AnnotationEditor::default();
        editor.annotations.push(DirectorAnnotation {
            id: "lamp".into(),
            text: "Keep this light warm.".into(),
            author: "agent".into(),
            kind,
            status,
            ..Default::default()
        });
        editor.open_annotation("lamp");
        let mut assets = Assets::new();
        let mut ui = Ui::new(&mut assets);
        let mut font = TextRenderer::new(include_bytes!(
            "../../mycelium-render/assets/IBMPlexSans-Regular.ttf"
        ))
        .unwrap();
        for down in [false, true, false] {
            let input = UiInput {
                mouse_pressed: down,
                mouse_down: down,
                mouse_released: !down,
                mouse_pos: Vec2::new(720., 467.),
                ..Default::default()
            };
            let mut list = DrawList::new();
            let mut frame = ui.begin(&mut font, &mut list, &input);
            editor.draw(
                &mut frame,
                &input,
                Vec2::new(800., 600.),
                500.,
                &Default::default(),
            );
            frame.end();
        }
        editor
    }

    #[test]
    fn reply_preserves_utf8_newlines_and_does_not_dispatch_while_editing() {
        let mut editor =
            open_detail_action(AnnotationKind::Instruction, AnnotationStatus::NeedsInput);
        editor.insert_text("Café");
        editor.handle_key(KeyCode::Enter, None, false, true, false);
        editor.insert_text("éclairé");
        editor.handle_key(KeyCode::Backspace, None, false, false, false);
        editor.handle_key(KeyCode::KeyZ, None, false, false, true);
        editor.handle_key(KeyCode::Enter, None, true, false, false);
        assert!(editor.command.is_none());
        assert_eq!(editor.draft, "Café\néclairé");
        editor.handle_key(KeyCode::Enter, None, false, false, false);
        assert!(matches!(editor.command, Some(EditorCommand::FollowUp(ref id)) if id=="lamp"));
    }

    #[test]
    fn refreshing_an_agent_rule_during_edit_never_overwrites_the_new_version() {
        let mut editor = open_detail_action(AnnotationKind::Rule, AnnotationStatus::Saved);
        editor.insert_text(" No flicker.");
        editor.annotations[0].revision += 1;
        editor.annotations[0].text = "Keep this light off during daytime.".into();
        editor.handle_key(KeyCode::Enter, None, false, false, false);
        assert!(editor.command.is_none());
        assert!(editor.error.is_some());
        assert_eq!(editor.draft, "Keep this light warm. No flicker.");
    }
}
