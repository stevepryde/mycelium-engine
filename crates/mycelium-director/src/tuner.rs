//! Live `#[tune]` scrub drawer, baseline revert, `present_tuners`, and disk commit (`DIR-6`, `AGT-4`).

use std::path::Path;

use mycelium_api::WorldHost;
use mycelium_ecs::World;
use mycelium_protocol::DirtyTunerValue;
use mycelium_schema::{EntityId, FieldKind, TuneRange, encode_field_json};
use serde_json::{Map, Value as Json};

use crate::tuner_source::commit_single_field;

/// Internal dirty record preserving the pre-scrub baseline for one-click **Revert** (`DIR-6`).
#[derive(Clone, Debug, PartialEq)]
struct DirtyTunerEntry {
    target: String,
    entity: Option<EntityId>,
    field: String,
    baseline: Json,
    current: Json,
}

/// One inspectable `#[tune]` (or explicitly presented) field shown in the HUD drawer (`DIR-6`).
#[derive(Clone, Debug, PartialEq)]
pub struct TuneableFieldItem {
    pub target: String,
    pub entity: Option<EntityId>,
    pub field: String,
    pub kind: FieldKind,
    pub tune: Option<TuneRange>,
    pub value: Json,
    pub dirty: bool,
}

/// State and operations for the `F2` live `#[tune]` drawer (`DIR-6`, `AGT-4`).
#[derive(Clone, Debug, Default)]
pub struct TunerDrawer {
    pub open: bool,
    pub scroll_offset: f32,
    pub presented_fields: Vec<String>,
    pub dirty_tuners: Vec<DirtyTunerValue>,
    pub last_commit_paths: Vec<String>,
    pub last_error: Option<String>,
    entries: Vec<DirtyTunerEntry>,
}

impl TunerDrawer {
    /// Open the drawer focused on agent-requested `slug.field` controls (`AGT-4`).
    pub fn present_tuners(&mut self, specs: &[String]) {
        self.presented_fields = specs.to_vec();
        self.open = true;
    }

    /// Clear any `present_tuners` filter so all `#[tune]` fields are listed.
    pub fn clear_presented(&mut self) {
        self.presented_fields.clear();
    }

    /// True if `(target, entity, field)` currently has an uncommitted live scrub.
    #[must_use]
    pub fn is_dirty(&self, target: &str, entity: Option<EntityId>, field: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.target == target && e.entity == entity && e.field == field)
    }

    /// True if any uncommitted live `#[tune]` edits are pending.
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Inspect `#[tune]` fields on all registered `#[derive(Tune)]` resources and
    /// `selected_entity`'s components in `world` (`DIR-6`).
    #[must_use]
    pub fn collect_fields(
        &self,
        world: &World,
        selected_entity: Option<EntityId>,
    ) -> Vec<TuneableFieldItem> {
        let mut out = Vec::new();
        let has_filter = !self.presented_fields.is_empty();

        // 1. Registered `#[derive(Tune)]` singleton resources plus lazy built-in tuners.
        for info in world.tuners().infos() {
            let Some(entry) = world.tuners().get_by_slug(&info.slug) else {
                continue;
            };
            for field in entry.schema.fields {
                let matches_presented = self.matches_presented(entry.schema.slug, field.name);
                let include = if has_filter {
                    matches_presented
                } else {
                    field.tune.is_some()
                };
                if !include {
                    continue;
                }
                let slice = &entry.bytes[field.offset..field.offset + field.size];
                let value = encode_field_json(field.kind, slice, world.arena());
                out.push(TuneableFieldItem {
                    target: entry.schema.slug.to_string(),
                    entity: None,
                    field: field.name.to_string(),
                    kind: field.kind,
                    tune: field.tune,
                    value,
                    dirty: self.is_dirty(entry.schema.slug, None, field.name),
                });
            }
        }
        for binding in mycelium_api::builtin_tuner_bindings() {
            if world.tuners().get_by_slug(binding.schema.slug).is_some() {
                continue;
            }
            let mut defaults = vec![0u8; binding.schema.size];
            (binding.schema.write_default)(&mut defaults);
            for field in binding.schema.fields {
                let matches_presented = self.matches_presented(binding.schema.slug, field.name);
                let include = if has_filter {
                    matches_presented
                } else {
                    field.tune.is_some()
                };
                if !include {
                    continue;
                }
                let slice = &defaults[field.offset..field.offset + field.size];
                let value = encode_field_json(field.kind, slice, world.arena());
                out.push(TuneableFieldItem {
                    target: binding.schema.slug.to_string(),
                    entity: None,
                    field: field.name.to_string(),
                    kind: field.kind,
                    tune: field.tune,
                    value,
                    dirty: self.is_dirty(binding.schema.slug, None, field.name),
                });
            }
        }

        // 2. Selected / pinned entity components.
        if let Some(eid) = selected_entity
            && let Some(slot) = world.entities().get(eid)
        {
            let arch = &world.archetypes().archetypes[slot.archetype_id as usize];
            let page = &arch.pages[slot.page_idx as usize];
            for (col_idx, col) in arch.layout.columns.iter().enumerate() {
                let schema = world.components().schema(col.component);
                let bytes = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
                for field in schema.fields {
                    let matches_presented = self.matches_presented(schema.slug, field.name);
                    let include = if has_filter {
                        matches_presented
                    } else {
                        field.tune.is_some()
                    };
                    if !include {
                        continue;
                    }
                    let slice = &bytes[field.offset..field.offset + field.size];
                    let value = encode_field_json(field.kind, slice, world.arena());
                    out.push(TuneableFieldItem {
                        target: schema.slug.to_string(),
                        entity: Some(eid),
                        field: field.name.to_string(),
                        kind: field.kind,
                        tune: field.tune,
                        value,
                        dirty: self.is_dirty(schema.slug, Some(eid), field.name),
                    });
                }
            }
        }

        out
    }

    fn matches_presented(&self, target: &str, field: &str) -> bool {
        self.presented_fields.iter().any(|spec| {
            if let Some((spec_target, spec_field)) = spec.split_once('.') {
                spec_target == target && spec_field == field
            } else {
                spec == field || spec == target
            }
        })
    }

    /// Update a `#[tune]` field live in `world` at 60 FPS, cache its original baseline on first edit,
    /// and record it in `dirty_tuners` (`DIR-6`).
    pub fn scrub_field(
        &mut self,
        world: &mut World,
        target: &str,
        entity: Option<EntityId>,
        field: &str,
        new_val: Json,
    ) -> Result<(), String> {
        let baseline = read_current_field_json(world, target, entity, field)?;

        let mut patch_map = Map::with_capacity(1);
        patch_map.insert(field.to_string(), new_val.clone());
        let patch = Json::Object(patch_map);

        if let Some(eid) = entity {
            world.patch_component_json(eid, target, &patch)?;
        } else {
            world.patch_tuner_json(target, &patch)?;
        }

        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| e.target == target && e.entity == entity && e.field == field)
        {
            existing.current = new_val;
        } else {
            self.entries.push(DirtyTunerEntry {
                target: target.to_string(),
                entity,
                field: field.to_string(),
                baseline,
                current: new_val,
            });
        }
        self.sync_dirty_wire();
        self.last_error = None;
        Ok(())
    }

    /// Restore all uncommitted `#[tune]` edits back to their pre-scrub values in `world` (`DIR-6`).
    pub fn revert_all(&mut self, world: &mut World) -> Result<usize, String> {
        let mut reverted = 0usize;
        for entry in &self.entries {
            let mut patch_map = Map::with_capacity(1);
            patch_map.insert(entry.field.clone(), entry.baseline.clone());
            let patch = Json::Object(patch_map);
            if let Some(eid) = entry.entity {
                if world.entities().is_alive(eid) {
                    world.patch_component_json(eid, &entry.target, &patch)?;
                    reverted += 1;
                }
            } else {
                world.patch_tuner_json(&entry.target, &patch)?;
                reverted += 1;
            }
        }
        self.entries.clear();
        self.dirty_tuners.clear();
        self.last_error = None;
        Ok(reverted)
    }

    /// Commit all dirty `#[tune]` values to `.ron` or Rust `const` / `impl Default` source on disk (`DIR-6`).
    pub fn commit_to_source(&mut self, project_root: &Path) -> Result<Vec<String>, String> {
        let mut committed = Vec::new();
        for entry in &self.entries {
            let path = commit_single_field(
                project_root,
                &entry.target,
                &entry.field,
                &entry.current,
                entry.entity.is_some(),
            )?;
            if !committed.contains(&path) {
                committed.push(path);
            }
        }
        self.entries.clear();
        self.dirty_tuners.clear();
        self.last_commit_paths.clone_from(&committed);
        self.last_error = None;
        Ok(committed)
    }

    fn sync_dirty_wire(&mut self) {
        self.dirty_tuners.clear();
        self.dirty_tuners
            .extend(self.entries.iter().map(|e| DirtyTunerValue {
                target: e.target.clone(),
                field: e.field.clone(),
                value: e.current.clone(),
            }));
    }
}

fn read_current_field_json(
    world: &World,
    target: &str,
    entity: Option<EntityId>,
    field: &str,
) -> Result<Json, String> {
    if let Some(eid) = entity {
        if !world.entities().is_alive(eid) {
            return Err(format!("entity {eid} is not alive"));
        }
        let cid = world
            .components()
            .id_by_slug(target)
            .ok_or_else(|| format!("unknown component `{target}`"))?;
        let schema = *world.components().schema(cid);
        let fd = schema
            .field(field)
            .ok_or_else(|| format!("unknown field `{field}` on component `{target}`"))?;
        let mut buf = vec![0u8; schema.size];
        if !world.read_component_raw(eid, cid, &mut buf) {
            (schema.write_default)(&mut buf);
        }
        Ok(encode_field_json(
            fd.kind,
            &buf[fd.offset..fd.offset + fd.size],
            world.arena(),
        ))
    } else if let Some(entry) = world.tuners().get_by_slug(target) {
        let fd = entry
            .schema
            .field(field)
            .ok_or_else(|| format!("unknown field `{field}` on tuner `{target}`"))?;
        Ok(encode_field_json(
            fd.kind,
            &entry.bytes[fd.offset..fd.offset + fd.size],
            world.arena(),
        ))
    } else if let Some(binding) = mycelium_api::builtin_tuner_bindings()
        .iter()
        .find(|b| b.schema.slug == target)
    {
        let fd = binding
            .schema
            .field(field)
            .ok_or_else(|| format!("unknown field `{field}` on tuner `{target}`"))?;
        let mut defaults = vec![0u8; binding.schema.size];
        (binding.schema.write_default)(&mut defaults);
        Ok(encode_field_json(
            fd.kind,
            &defaults[fd.offset..fd.offset + fd.size],
            world.arena(),
        ))
    } else {
        Err(format!("unknown tuner `{target}`"))
    }
}
