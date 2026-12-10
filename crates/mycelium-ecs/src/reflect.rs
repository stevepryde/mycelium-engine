//! Runtime schema reflection, entity querying, JSON patching, and immediate spawn/despawn helpers (`AGT-4`..`AGT-6`).

use mycelium_api::WorldHost;
use mycelium_schema::{
    ComponentId, EntityFlags, EntityId, LineageId, SchemaInfo, SymbolId,
    decode_component_json_patch, encode_component_json, validate_finite_bytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::world::World;

/// Filter criteria for [`World::query_entities_filtered`] (`AGT-5`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EntityQueryFilter {
    pub required_components: Vec<String>,
    pub without_components: Vec<String>,
    pub name: Option<String>,
    pub lineage: Option<LineageId>,
    pub limit: Option<usize>,
}

/// Summary row returned by [`World::query_entities_filtered`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitySummary {
    pub entity: u64,
    pub name: Option<String>,
    pub flags: u16,
    pub lineage: u32,
    pub parent: Option<u64>,
    pub components: Vec<String>,
}

impl World {
    /// Immediately spawn a live entity (with optional parent, flags, name, and lineage) outside a system phase.
    pub fn spawn_immediate(
        &mut self,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: Option<&str>,
        lineage: LineageId,
    ) -> Result<EntityId, String> {
        if let Some(p) = parent
            && !self.entities.is_alive(p)
        {
            return Err(format!("parent entity {p} is not alive"));
        }
        let name_sym = match name {
            Some(s) if !s.is_empty() => self.arena.intern_symbol(s),
            _ => SymbolId::EMPTY,
        };
        let entity = self.entities.reserve();
        if !self.activate_spawn_internal(entity, parent, flags, name_sym, lineage) {
            return Err("failed to activate reserved entity slot".into());
        }
        Ok(entity)
    }

    /// Immediately despawn an entity and all recursive descendants (`ECS-2`).
    pub fn despawn_immediate(&mut self, entity: EntityId) -> bool {
        self.despawn_recursive_internal(entity)
    }

    pub fn set_entity_lineage(&mut self, entity: EntityId, lineage: LineageId) -> bool {
        if let Some(slot) = self.entities.get_alive_mut(entity) {
            slot.lineage = lineage;
            true
        } else {
            false
        }
    }

    pub fn set_entity_flags(&mut self, entity: EntityId, flags: EntityFlags) -> bool {
        if let Some(slot) = self.entities.get_alive_mut(entity) {
            slot.flags = flags;
            true
        } else {
            false
        }
    }

    pub fn set_entity_name(&mut self, entity: EntityId, name: Option<&str>) -> bool {
        if !self.entities.is_alive(entity) {
            return false;
        }
        let sym = match name {
            Some(s) if !s.is_empty() => self.arena.intern_symbol(s),
            _ => SymbolId::EMPTY,
        };
        if let Some(slot) = self.entities.get_alive_mut(entity) {
            slot.name = sym;
            true
        } else {
            false
        }
    }

    pub fn set_entity_parent(
        &mut self,
        child: EntityId,
        parent: Option<EntityId>,
    ) -> Result<(), String> {
        match parent {
            Some(p) => self.entities.link_child(child, p),
            None => {
                if !self.entities.is_alive(child) {
                    return Err(format!("entity {child} is not alive"));
                }
                self.entities.unlink_from_parent(child);
                Ok(())
            }
        }
    }

    /// Inspect all headers, hierarchy links, and reflected component fields of `entity` as JSON (`AGT-5`).
    #[must_use]
    pub fn inspect_entity_json(&self, entity: EntityId) -> Option<Json> {
        let slot = self.entities.get(entity)?;
        let name = if slot.name == SymbolId::EMPTY {
            None
        } else {
            self.arena.resolve_symbol(slot.name)
        };
        let children: Vec<u64> = self
            .entities
            .children_of(entity)
            .into_iter()
            .map(EntityId::raw)
            .collect();

        let arch = &self.archetypes.archetypes[slot.archetype_id as usize];
        let page = &arch.pages[slot.page_idx as usize];
        let mut comp_map = Map::with_capacity(arch.layout.columns.len());
        for (col_idx, col) in arch.layout.columns.iter().enumerate() {
            let schema = self.components.schema(col.component);
            let bytes = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
            comp_map.insert(
                schema.slug.to_string(),
                encode_component_json(schema, bytes, &self.arena),
            );
        }

        Some(json!({
            "entity": entity.raw(),
            "slot": entity.slot(),
            "generation": entity.generation(),
            "name": name,
            "lineage": slot.lineage.0,
            "flags": {
                "bits": slot.flags.0,
                "visible": slot.flags.contains(EntityFlags::VISIBLE),
                "enabled": slot.flags.contains(EntityFlags::ENABLED),
                "persistent": slot.flags.contains(EntityFlags::PERSISTENT),
                "static": slot.flags.contains(EntityFlags::STATIC),
                "local_only": slot.flags.contains(EntityFlags::LOCAL_ONLY),
            },
            "parent": slot.parent.map(EntityId::raw),
            "children": children,
            "components": Json::Object(comp_map),
        }))
    }

    /// Query live entities matching `filter` (`AGT-5`).
    pub fn query_entities_filtered(
        &self,
        filter: &EntityQueryFilter,
    ) -> Result<Vec<EntitySummary>, String> {
        let limit = filter.limit.unwrap_or(100);
        if limit == 0 {
            return Ok(Vec::new());
        }

        let mut required_ids: Vec<ComponentId> =
            Vec::with_capacity(filter.required_components.len());
        for slug in &filter.required_components {
            let Some(cid) = self.components.id_by_slug(slug) else {
                return Ok(Vec::new());
            };
            required_ids.push(cid);
        }

        let mut without_ids: Vec<ComponentId> = Vec::with_capacity(filter.without_components.len());
        for slug in &filter.without_components {
            if let Some(cid) = self.components.id_by_slug(slug) {
                without_ids.push(cid);
            }
        }

        let mut results = Vec::new();
        for arch in &self.archetypes.archetypes {
            if !arch.layout.matches(&required_ids, &without_ids) {
                continue;
            }
            let comp_names: Vec<String> = arch
                .layout
                .signature
                .iter()
                .map(|&cid| self.components.schema(cid).slug.to_string())
                .collect();

            for page in &arch.pages {
                for &entity in &page.entities[..page.len] {
                    let Some(slot) = self.entities.get(entity) else {
                        continue;
                    };
                    if let Some(lin) = filter.lineage
                        && slot.lineage != lin
                    {
                        continue;
                    }
                    let name = if slot.name == SymbolId::EMPTY {
                        None
                    } else {
                        self.arena.resolve_symbol(slot.name).map(str::to_string)
                    };
                    if let Some(ref expected_name) = filter.name
                        && name.as_deref() != Some(expected_name.as_str())
                    {
                        continue;
                    }
                    results.push(EntitySummary {
                        entity: entity.raw(),
                        name,
                        flags: slot.flags.0,
                        lineage: slot.lineage.0,
                        parent: slot.parent.map(EntityId::raw),
                        components: comp_names.clone(),
                    });
                    if results.len() >= limit {
                        return Ok(results);
                    }
                }
            }
        }

        Ok(results)
    }

    /// Patch (or insert with defaults + patch) a reflected component on `entity` from JSON (`AGT-6`).
    pub fn patch_component_json(
        &mut self,
        entity: EntityId,
        component_slug: &str,
        patch: &Json,
    ) -> Result<(), String> {
        if !self.entities.is_alive(entity) {
            return Err(format!("entity {entity} is not alive"));
        }
        let cid = self
            .components
            .id_by_slug(component_slug)
            .ok_or_else(|| format!("unknown component `{component_slug}`"))?;
        let schema = *self.components.schema(cid);

        let mut buf = vec![0u8; schema.size];
        if !self.read_component_raw(entity, cid, &mut buf) {
            (schema.write_default)(&mut buf);
        }
        decode_component_json_patch(&schema, patch, &mut buf, &mut self.arena)
            .map_err(|e| e.to_string())?;
        validate_finite_bytes(&schema, &buf).map_err(|e| e.to_string())?;
        self.insert_raw_internal(entity, cid, &buf)
    }

    /// Read a registered or built-in `#[derive(Tune)]` singleton as JSON without mutating world state (`DIR-6`, `AGT-4`).
    #[must_use]
    pub fn tuner_json(&self, slug: &str) -> Option<Json> {
        if let Some(entry) = self.tuners.get_by_slug(slug) {
            return Some(encode_component_json(
                &entry.schema,
                &entry.bytes,
                &self.arena,
            ));
        }
        let binding = mycelium_api::builtin_tuner_bindings()
            .iter()
            .find(|b| b.schema.slug == slug)?;
        let defaults = binding.schema.default_bytes();
        Some(encode_component_json(
            &binding.schema,
            &defaults,
            &self.arena,
        ))
    }

    /// Patch a registered or built-in `#[derive(Tune)]` singleton from JSON (`DIR-6`, `AGT-4`).
    pub fn patch_tuner_json(&mut self, slug: &str, patch: &Json) -> Result<Json, String> {
        if self.tuners.get_by_slug(slug).is_none()
            && let Some(binding) = mycelium_api::builtin_tuner_bindings()
                .iter()
                .find(|b| b.schema.slug == slug)
        {
            self.tuners.register_or_migrate(binding.schema);
        }
        let entry = self
            .tuners
            .get_by_slug(slug)
            .ok_or_else(|| format!("unknown tuner `{slug}`"))?;
        let schema = entry.schema;
        let mut buf = entry.bytes.clone();
        decode_component_json_patch(&schema, patch, &mut buf, &mut self.arena)
            .map_err(|e| e.to_string())?;
        validate_finite_bytes(&schema, &buf).map_err(|e| e.to_string())?;
        self.tuners.write_raw(schema.slug_hash, &buf);
        Ok(encode_component_json(&schema, &buf, &self.arena))
    }

    /// Describe all registered component, event, and tuner schemas (`AGT-4`).
    #[must_use]
    pub fn describe_schemas(&self, filter: Option<&str>) -> Json {
        let matches = |info: &SchemaInfo| filter.is_none_or(|f| info.slug.contains(f));
        let components: Vec<SchemaInfo> = self
            .components
            .infos()
            .into_iter()
            .filter(matches)
            .collect();
        let events: Vec<SchemaInfo> = self.events.infos().into_iter().filter(matches).collect();
        let mut tuners: Vec<SchemaInfo> = self.tuners.infos().into_iter().filter(matches).collect();
        for binding in mycelium_api::builtin_tuner_bindings() {
            if self.tuners.get_by_slug(binding.schema.slug).is_none() {
                let info = binding.schema.to_info();
                if matches(&info) {
                    tuners.push(info);
                }
            }
        }
        tuners.sort_by(|a, b| a.slug.cmp(&b.slug));
        let tuners_with_values: Vec<Json> = tuners
            .into_iter()
            .map(|info| {
                let current_value = self.tuner_json(&info.slug);
                let mut val = serde_json::to_value(&info).unwrap_or(Json::Null);
                if let (Some(obj), Some(cv)) = (val.as_object_mut(), current_value) {
                    obj.insert("current_value".into(), cv);
                }
                val
            })
            .collect();
        json!({
            "components": components,
            "events": events,
            "tuners": tuners_with_values,
        })
    }
}

#[cfg(test)]
mod tests {
    use mycelium_api::{Decal3d, Environment3d, GraphicsSettings3d, SimRole, ToneMapping3d};
    use mycelium_schema::{AssetId, EntityFlags, LineageId};
    use serde_json::json;

    use crate::World;

    #[test]
    fn lazy_builtin_tuner_patch_and_empty_world_digest_determinism() {
        let w1 = World::new(42, 60, SimRole::Standalone);
        let mut w2 = World::new(42, 60, SimRole::Standalone);
        assert_eq!(w1.state_digest(), w2.state_digest());

        // Reading lazy built-in tuners does not mutate the registry or alter empty-world digest.
        let env_json = w2.tuner_json("environment3d").expect("lazy env tuner json");
        assert_eq!(env_json["ddgi_cascade_count"], json!(4));
        let gs_json = w2
            .tuner_json("graphics_settings3d")
            .expect("lazy graphics settings json");
        assert_eq!(gs_json["tone_mapping"], json!(0));
        assert!(w2.tuners().get_by_slug("environment3d").is_none());
        assert_eq!(w1.state_digest(), w2.state_digest());

        // Patching lazily registers and updates >256-byte Environment3d and GraphicsSettings3d.
        let patched_gs = w2
            .patch_tuner_json(
                "graphics_settings3d",
                &json!({ "tone_mapping": ToneMapping3d::Agx as u32, "occlusion_culling": true }),
            )
            .expect("patch graphics_settings3d");
        assert_eq!(patched_gs["tone_mapping"], json!(ToneMapping3d::Agx as u32));
        let gs = w2.get_tuner::<GraphicsSettings3d>();
        assert_eq!(gs.tone_mapping, ToneMapping3d::Agx as u32);
        assert!(gs.occlusion_culling);

        let patched_env = w2
            .patch_tuner_json(
                "environment3d",
                &json!({
                    "exposure_stops": 1.25,
                    "auto_exposure": true,
                    "ddgi_spacings": [0.4, 0.95, 2.2, 6.0],
                    "cg_agx_look": 1
                }),
            )
            .expect("patch environment3d");
        assert_eq!(patched_env["auto_exposure"], json!(true));
        let env = w2.get_tuner::<Environment3d>();
        assert!((env.exposure_stops - 1.25).abs() < 1e-5);
        assert!(env.auto_exposure);
        assert!((env.ddgi_spacings[0] - 0.4).abs() < 1e-5);
        assert_eq!(env.cg_agx_look, 1);
    }

    #[test]
    fn decal_asset_id_path_roundtrips_through_world_json_reflection() {
        let mut world = World::new(7, 60, SimRole::Standalone);
        let e = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("scorch"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .patch_component_json(
                e,
                "decal3d",
                &json!({
                    "base_color_map": "./assets\\decals\\scorch.png",
                    "normal_fade": 0.4
                }),
            )
            .expect("patch decal3d");

        let decal = world.get_component::<Decal3d>(e).expect("decal3d present");
        assert_eq!(
            decal.base_color_map,
            AssetId::from_path("assets/decals/scorch.png")
        );
        let inspected = world.inspect_entity_json(e).expect("inspect entity");
        assert_eq!(
            inspected["components"]["decal3d"]["base_color_map"],
            json!("assets/decals/scorch.png")
        );
    }
}
