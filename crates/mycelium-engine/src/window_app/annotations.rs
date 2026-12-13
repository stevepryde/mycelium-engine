//! Project annotations and explicit, human-initiated delivery from the window.
use super::{ClientWindowApp, EngineRuntime, capture};
use mycelium_api::WorldPos3d;
use mycelium_director::{DirectorController, EditorCommand};
use mycelium_protocol::{AnnotationKind, AnnotationStatus, DirectorAnnotation};
#[cfg(not(target_arch = "wasm32"))]
use mycelium_protocol::{AnnotationReply, GameMessage, annotations};
use mycelium_render::RenderBridge;

#[derive(Default)]
pub(super) struct Session {
    #[cfg(not(target_arch = "wasm32"))]
    undo: Option<Change>,
    #[cfg(not(target_arch = "wasm32"))]
    last_poll: Option<web_time::Instant>,
    #[cfg(not(target_arch = "wasm32"))]
    modified: Option<std::time::SystemTime>,
    binding: Option<(u64, usize, usize)>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Change {
    before: Option<DirectorAnnotation>,
    after: Option<DirectorAnnotation>,
}

pub(super) fn set_annotations(dir: &mut DirectorController, records: Vec<DirectorAnnotation>) {
    dir.deixis.pins = records
        .iter()
        .flat_map(|a| a.pins.iter().cloned())
        .collect();
    dir.deixis.zones = records.iter().filter_map(|a| a.zone.clone()).collect();
    dir.editor.annotations = records;
}

impl Session {
    /// A raw entity id is only valid in the world where it was captured. Rebind
    /// the display copy after loading, streaming or changing the inspected world.
    /// The authored pin and its captured components stay unchanged on disk.
    pub(super) fn bind(
        &mut self,
        dir: &mut DirectorController,
        runtime: &EngineRuntime,
        force: bool,
    ) {
        use mycelium_protocol::LineageInfo;
        let (world, manager) = runtime.viewed_parts();
        let key = (
            manager.residency_generation(),
            world.entities().live_count(),
            dir.deixis.pins.len(),
        );
        if dir.deixis.pins.is_empty() || (!force && self.binding == Some(key)) {
            return;
        }
        self.binding = Some(key);
        let mut entities = Vec::new();
        world.entities().collect_live_sorted(&mut entities);
        let saved = dir.editor.annotations.iter().flat_map(|a| &a.pins);
        for (pin, source) in dir.deixis.pins.iter_mut().zip(saved) {
            if source.entity.is_none() {
                continue;
            }
            let authored = source.lineage != LineageInfo::Dynamic;
            let mut matches = 0;
            let mut candidate = None;
            let mut nearby = None;
            let mut ambiguous = false;
            for &(id, slot) in &entities {
                if authored {
                    if runtime.resolve_viewed_lineage_info(slot.lineage) != source.lineage {
                        continue;
                    }
                } else if let Some(path) = source.asset_path.as_deref() {
                    if EngineRuntime::mesh_path(world, id) != Some(path) {
                        continue;
                    }
                } else if Some(id.raw()) != source.entity {
                    continue;
                }
                matches += 1;
                candidate = Some(id.raw());
                // Shared assets need a spatial match. Compare collider centres
                // (including hierarchy and offsets), not the clicked surface.
                let at_anchor = if let Some(saved) = source.world_aabb {
                    let centre =
                        |(lo, hi)| (glam::Vec3::from_array(lo) + glam::Vec3::from_array(hi)) * 0.5;
                    EngineRuntime::entity_aabb_in(manager, world, id, true)
                        .is_some_and(|now| centre(now).distance_squared(centre(saved)) < 0.01)
                } else {
                    let anchor = WorldPos3d::new(source.chunk, source.local_pos);
                    world
                        .get_component::<mycelium_api::WorldTransform3d>(id)
                        .is_some_and(|pose| {
                            let pos = WorldPos3d::new(pose.chunk, pose.local_position);
                            pos.delta_to(anchor, manager.chunk_size).length_squared() < 0.01
                        })
                };
                if at_anchor && nearby.replace(id.raw()).is_some() {
                    ambiguous = true;
                    break;
                }
            }
            pin.entity = if matches == 1 && (authored || source.asset_path.is_some()) {
                candidate
            } else if ambiguous {
                None
            } else {
                nearby
            };
        }
    }

    pub(super) fn refresh(
        &mut self,
        dir: &mut DirectorController,
        runtime: &EngineRuntime,
        force: bool,
    ) {
        #[cfg(target_arch = "wasm32")]
        let _ = (dir, runtime, force);
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !force
                && self
                    .last_poll
                    .is_some_and(|t| t.elapsed().as_millis() < 350)
            {
                return;
            }
            self.last_poll = Some(web_time::Instant::now());
            let root = &runtime.project_root;
            let modified = annotations::annotation_path(root)
                .metadata()
                .and_then(|m| m.modified())
                .ok();
            if !force && self.modified == modified {
                return;
            }
            // Keep the revision that the user started editing. A concurrent save
            // must produce a conflict instead of silently replacing their text.
            if !force && dir.editor.has_draft() && dir.editor.open_id().is_some() {
                return;
            }
            match annotations::load(root) {
                Ok(records) => {
                    set_annotations(dir, records);
                    self.binding = None;
                    self.bind(dir, runtime, true);
                    self.modified = modified;
                }
                Err(e) => dir.editor.error = Some(e),
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn undo(&mut self, root: &std::path::Path) -> Result<(), String> {
        let Some(change) = &self.undo else {
            return Ok(());
        };
        match (&change.before, &change.after) {
            (Some(old), Some(new)) => {
                annotations::replace(root, new, old.clone())?;
            }
            (Some(old), None) => {
                annotations::insert(root, old.clone())?;
            }
            (None, Some(new)) => annotations::remove(root, new)?,
            (None, None) => unreachable!(),
        }
        self.undo = None;
        Ok(())
    }
}

fn find(dir: &DirectorController, id: &str) -> Result<DirectorAnnotation, String> {
    dir.editor
        .annotations
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .ok_or_else(|| "Annotation no longer exists".into())
}

fn camera(dir: &mut DirectorController, note: &DirectorAnnotation) {
    dir.flycam.cancel_glide();
    if note.camera_forward.length_squared() > 0.0 {
        dir.flycam.chunk = note.camera_chunk;
        dir.flycam.local_pos = note.camera_local;
        dir.flycam.set_heading(note.camera_forward);
        dir.flycam.fov_y_degrees = note.fov_y_degrees.clamp(10., 165.);
    } else if let Some(pin) = note.pins.first() {
        dir.flycam
            .begin_glide_to(WorldPos3d::new(pin.chunk, pin.local_pos), 4.);
    }
}

impl ClientWindowApp {
    pub(super) fn execute_editor_command(&mut self, bridge: &mut RenderBridge) {
        let Some(command) = self
            .director
            .as_mut()
            .and_then(|dir| dir.editor.command.take())
        else {
            return;
        };
        if let Err(error) = self.editor_action(bridge, command)
            && let Some(dir) = &mut self.director
        {
            dir.editor.error = Some(error);
        }
    }

    fn editor_action(
        &mut self,
        bridge: &mut RenderBridge,
        command: EditorCommand,
    ) -> Result<(), String> {
        use EditorCommand as Cmd;
        let Some(dir) = &mut self.director else {
            return Ok(());
        };
        dir.editor.error = None;
        let mut attachment_warning = None;
        let mut new_note = None;
        match &command {
            Cmd::Save(kind) => {
                let mut note = DirectorAnnotation {
                    kind: *kind,
                    status: if *kind == AnnotationKind::Instruction {
                        AnnotationStatus::Queued
                    } else {
                        AnnotationStatus::Saved
                    },
                    author: "human".into(),
                    text: dir.editor.draft.trim().into(),
                    clip: dir
                        .editor
                        .clip
                        .clone()
                        .or_else(|| dir.rewind.active_clip().cloned()),
                    ..Default::default()
                };
                if note.text.is_empty() {
                    return Err("Enter a note or instruction".into());
                }
                attachment_warning =
                    capture::capture(&mut self.runtime, bridge, dir, &mut note).err();
                new_note = Some(note);
            }
            Cmd::Focus | Cmd::Teleport => {
                let pos = dir
                    .editor
                    .selected
                    .first()
                    .map(|h| h.position)
                    .or_else(|| {
                        dir.editor
                            .zone
                            .as_ref()
                            .map(|z| WorldPos3d::new(z.center_chunk, z.center_local))
                    })
                    .or_else(|| {
                        dir.editor
                            .open_id()
                            .and_then(|id| find(dir, id).ok())
                            .and_then(|a| {
                                a.pins
                                    .first()
                                    .map(|p| WorldPos3d::new(p.chunk, p.local_pos))
                            })
                    })
                    .ok_or("Select a surface first")?;
                if command == Cmd::Focus {
                    let distance = dir
                        .flycam
                        .world_pos()
                        .delta_to(pos, dir.chunk_size)
                        .length();
                    dir.flycam
                        .begin_glide_to(pos, (0.35 * distance).clamp(1.5, 12.));
                } else {
                    if self.runtime.history_tick().is_some()
                        || dir.rewind.is_rewound()
                        || self.runtime.net_client.is_some()
                    {
                        return Err(
                            "Teleport is available only in the live standalone world".into()
                        );
                    }
                    let normal = dir
                        .editor
                        .selected
                        .first()
                        .map_or(glam::Vec3::Y, |h| h.normal);
                    let target = pos.add_offset(normal.normalize_or_zero() * 0.1, dir.chunk_size);
                    dir.editor.cancel();
                    dir.deixis.selected_entity = None;
                    self.teleport_local_avatar(target);
                    self.runtime.checkpoint_director_edit();
                }
                return Ok(());
            }
            #[cfg(target_arch = "wasm32")]
            Cmd::Copy(text) => return self.web_annotations.clipboard.copy(text),
            #[cfg(target_arch = "wasm32")]
            Cmd::Paste => return Err("Use Paste with the game canvas focused".into()),
            #[cfg(not(target_arch = "wasm32"))]
            Cmd::Copy(text) => return super::clipboard::copy(text),
            #[cfg(not(target_arch = "wasm32"))]
            Cmd::Paste => {
                dir.editor.insert_text(&super::clipboard::paste()?);
                return Ok(());
            }
            Cmd::ReturnToView(id) | Cmd::Compare(id) | Cmd::Replay(id) => {
                let note = find(dir, id)?;
                camera(dir, &note);
                dir.paused = true;
                self.runtime.paused = true;
                dir.rewind.latest();
                dir.review_tick = None;
                self.runtime.inspect_history(None)?;
                #[cfg(feature = "render-3d")]
                bridge.extractor.mark_camera_cut();
                if matches!(command, Cmd::Compare(_)) {
                    capture::compare(&self.runtime, bridge, dir, &note)?;
                } else if matches!(command, Cmd::Replay(_)) {
                    let clip = note.clip.as_ref().ok_or("No saved clip")?;
                    if let Some(path) = note
                        .tape_path
                        .as_deref()
                        .filter(|_| !cfg!(target_arch = "wasm32"))
                    {
                        self.runtime
                            .review_tape(path, clip.start_tick, clip.end_tick)?;
                        dir.review_tick = self.runtime.history_tick();
                    } else if dir.rewind.clips.contains(clip) {
                        dir.rewind.play_clip(clip);
                    } else {
                        return Err("This clip is no longer in the recording".into());
                    }
                    dir.editor.cancel();
                }
                #[cfg(feature = "render-3d")]
                self.runtime.sync_chunks_to_render_bridge(bridge)?;
                return Ok(());
            }
            _ => {}
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = attachment_warning;
            self.web_annotation_command(&command, new_note)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.persist(command, new_note, attachment_warning)
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn persist(
        &mut self,
        command: EditorCommand,
        new_note: Option<DirectorAnnotation>,
        warning: Option<String>,
    ) -> Result<(), String> {
        use EditorCommand as Cmd;
        let dir = self.director.as_mut().expect("active editor");
        let root = &self.runtime.project_root;
        let mut delivery = None;
        match command {
            Cmd::Save(_) => {
                let note = annotations::insert(root, new_note.expect("captured selection"))?;
                if note.kind == AnnotationKind::Instruction {
                    delivery = Some(note.clone());
                }
                self.annotations.undo = Some(Change {
                    before: None,
                    after: Some(note),
                });
            }
            Cmd::Retry(ref id) => delivery = Some(find(dir, id)?),
            Cmd::Undo => self.annotations.undo(root)?,
            Cmd::Delete(ref id) => {
                let old = find(dir, id)?;
                annotations::remove(root, &old)?;
                self.annotations.undo = Some(Change {
                    before: Some(old),
                    after: None,
                });
            }
            Cmd::Update(ref id, _) | Cmd::FollowUp(ref id) | Cmd::Resolve(ref id) => {
                let old = find(dir, id)?;
                if dir
                    .editor
                    .edit_revision
                    .is_some_and(|revision| revision != old.revision)
                {
                    return Err("This annotation changed. Copy your edit and reopen it.".into());
                }
                let mut note = old.clone();
                match command {
                    Cmd::Update(_, kind) => {
                        note.text = dir.editor.draft.trim().to_owned();
                        note.kind = kind;
                    }
                    Cmd::FollowUp(_) => {
                        let text = dir.editor.draft.trim();
                        if text.is_empty() {
                            return Err("Enter a reply".into());
                        }
                        note.replies.push(AnnotationReply {
                            author: "human".into(),
                            text: text.into(),
                        });
                        note.status = AnnotationStatus::Queued;
                    }
                    Cmd::Resolve(_) => note.status = AnnotationStatus::Resolved,
                    _ => unreachable!(),
                }
                let note = annotations::replace(root, &old, note)?;
                if matches!(command, Cmd::FollowUp(_)) {
                    delivery = Some(note.clone());
                }
                self.annotations.undo = Some(Change {
                    before: Some(old),
                    after: Some(note),
                });
            }
            _ => unreachable!(),
        }
        dir.editor.cancel();
        dir.deixis.selected_entity = None;
        self.annotations.refresh(dir, &self.runtime, true);
        if let Some(note) = delivery {
            if let Some(client) = &self.control {
                client.send(GameMessage::DirectorInstruction {
                    id: note.id,
                    revision: note.revision,
                    ticket: std::env::var("MYCELIUM_DIRECTOR_TICKET").unwrap_or_default(),
                });
            } else {
                dir.editor.open_annotation(&note.id);
                dir.editor.error = Some("Offline. Saved in Annotations.".into());
            }
        }
        if let Some(warning) = warning {
            dir.editor.error = Some(warning);
        }
        Ok(())
    }
}
