//! Browser tabs write through the supervised dev host. Leave the draft intact
//! until the host accepts the edit and keep the inbox in sync with agent replies.

use mycelium_director::{AnnotationEditor, EditorCommand, HoverTarget};
use mycelium_protocol::{
    DirectorAnnotation, HostMessage, RewindClipBookmark, SpatialZone,
    wire::BrowserAnnotationRequest as Request,
};

use super::ClientWindowApp;

#[derive(Default)]
pub(super) struct WebAnnotations {
    pub(super) clipboard: super::clipboard::browser::Clipboard,
    pub(super) reload_pending: bool,
    next_refresh: f32,
    pending: Option<Draft>,
}

#[derive(PartialEq)]
struct Draft {
    text: String,
    opened: Option<String>,
    selected: Vec<HoverTarget>,
    zone: Option<SpatialZone>,
    clip: Option<RewindClipBookmark>,
}

impl From<&AnnotationEditor> for Draft {
    fn from(editor: &AnnotationEditor) -> Self {
        Self {
            text: editor.draft.clone(),
            opened: editor.open_id().map(str::to_owned),
            selected: editor.selected.clone(),
            zone: editor.zone.clone(),
            clip: editor.clip.clone(),
        }
    }
}

impl ClientWindowApp {
    pub(super) fn reload_when_saved(&mut self) {
        if self.web_annotations.reload_pending
            && self.web_annotations.pending.is_none()
            && !self.director.as_ref().is_some_and(|d| d.editor.has_draft())
        {
            self.web_annotations.reload_pending = false;
            if let Some(window) = web_sys::window() {
                let _ = window.location().reload();
            }
        }
    }

    pub(super) fn poll_web_annotations(&mut self, dt_seconds: f32) {
        let Some(dir) = &mut self.director else {
            return;
        };
        let sync = &mut self.web_annotations;
        sync.clipboard.poll(dir);
        let Some(client) = &self.control else { return };
        for message in client.annotation_replies.borrow_mut().drain(..) {
            let HostMessage::BrowserAnnotations { submitted, result } = message else {
                continue;
            };
            let pending = if submitted { sync.pending.take() } else { None };
            match result {
                Ok(records) => {
                    if pending.is_some_and(|d| d == Draft::from(&dir.editor)) {
                        dir.editor.cancel();
                        dir.deixis.selected_entity = None;
                    }
                    if dir.editor.annotations != records {
                        super::annotations::set_annotations(dir, records);
                        self.annotations.bind(dir, &self.runtime, true);
                    }
                }
                Err(error) => dir.editor.error = Some(error),
            }
        }
        if !client.browser_connected() {
            if sync.pending.take().is_some() {
                dir.editor.error = Some("Disconnected. Check the inbox before resending.".into());
            }
            return;
        }
        if dir.active {
            sync.next_refresh -= dt_seconds;
            if sync.next_refresh <= 0.0 && sync.pending.is_none() {
                sync.next_refresh = 1.0;
                if let Err(error) = client.request_annotations(Request::Refresh) {
                    dir.editor.error = Some(error);
                }
            }
        }
    }

    pub(super) fn web_annotation_command(
        &mut self,
        command: &EditorCommand,
        note: Option<DirectorAnnotation>,
    ) -> Result<(), String> {
        let dir = self.director.as_ref().ok_or("Open Director Mode")?;
        let client = self
            .control
            .as_ref()
            .ok_or("Launch this tab from the dev host to save annotations")?;
        if self.web_annotations.pending.is_some() {
            return Err("Waiting for the previous change".into());
        }
        let editor = &dir.editor;
        let revision = |id: &str| {
            editor
                .annotations
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.revision)
                .ok_or("The annotation was removed")
        };
        let request = match command {
            EditorCommand::Save(_) => Request::Create {
                note: Box::new(note.ok_or("No annotation to save")?),
            },
            EditorCommand::Update(id, kind) => Request::Update {
                id: id.clone(),
                revision: editor.edit_revision.unwrap_or(revision(id)?),
                kind: *kind,
                text: editor.draft.clone(),
            },
            EditorCommand::FollowUp(id) => Request::Reply {
                id: id.clone(),
                revision: revision(id)?,
                text: editor.draft.clone(),
            },
            EditorCommand::Resolve(id) => Request::Resolve {
                id: id.clone(),
                revision: revision(id)?,
            },
            EditorCommand::Delete(id) => Request::Delete {
                id: id.clone(),
                revision: revision(id)?,
            },
            EditorCommand::Undo => Request::Undo,
            EditorCommand::Retry(id) => Request::Retry {
                id: id.clone(),
                revision: revision(id)?,
            },
            _ => return Err("Unsupported browser annotation action".into()),
        };
        client.request_annotations(request)?;
        self.web_annotations.pending = Some(Draft::from(editor));
        Ok(())
    }
}
