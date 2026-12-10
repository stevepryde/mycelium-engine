//! `.prefab.ron` loading, inheritance resolution, schema validation, and live registry
//! (`WORLD-3`, `WORLD-4`, `D-8`).

use std::collections::{BTreeMap, BTreeSet};

use mycelium_api::builtins::WorldTransform3d;
use mycelium_api::{Component, WorldPos3d};
use mycelium_ecs::{Arena, World};
use mycelium_schema::{
    SymbolId, SymbolResolver, decode_component_json_patch, validate_finite_bytes,
};

use crate::lineage::{LineageTable, OriginKind};
use crate::prefab_patch::{patch_instance, spawn_resolved_node};
use crate::prefab_types::ResolvedNode;

pub use crate::prefab_patch::ron_value_to_json;
pub use crate::prefab_types::{
    PrefabChildDef, PrefabDef, PrefabError, PrefabFlags, PrefabInstance, PrefabLiveNode,
    PrefabPatchReport,
};

#[derive(Clone, Debug)]
struct StoredPrefab {
    file: String,
    def: PrefabDef,
}

struct ArenaSymbols<'a>(&'a mut Arena);

impl SymbolResolver for ArenaSymbols<'_> {
    fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        self.0.resolve_symbol(id)
    }

    fn intern_symbol(&mut self, text: &str) -> SymbolId {
        self.0.intern_symbol(text)
    }

    fn resolve_asset_path(&self, id: mycelium_schema::AssetId) -> Option<&str> {
        self.0.resolve_asset_path(id)
    }

    fn intern_asset_path(&mut self, path: &str) -> mycelium_schema::AssetId {
        self.0.intern_asset_path(path)
    }
}

/// Registry of `.prefab.ron` templates and live prefab instances supporting 3-way patching (`WORLD-3`, `WORLD-4`).
#[derive(Clone, Debug, Default)]
pub struct PrefabRegistry {
    defs: BTreeMap<String, StoredPrefab>,
    instances: Vec<PrefabInstance>,
}

impl PrefabRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse and register a `.prefab.ron` definition (without instantiating yet).
    pub fn load_prefab_ron(&mut self, file: &str, ron_str: &str) -> Result<String, PrefabError> {
        let def: PrefabDef = ron::from_str(ron_str).map_err(|err| PrefabError {
            file: file.to_string(),
            prefab_slug: String::new(),
            path: format!("{}:{}", err.span.start.line, err.span.start.col),
            message: err.code.to_string(),
        })?;
        let slug = def.slug.clone();
        self.defs.insert(
            slug.clone(),
            StoredPrefab {
                file: file.to_string(),
                def,
            },
        );
        Ok(slug)
    }

    /// Look up a raw loaded [`PrefabDef`] by slug.
    #[must_use]
    pub fn get(&self, slug: &str) -> Option<&PrefabDef> {
        self.defs.get(slug).map(|s| &s.def)
    }

    /// Iterate all loaded `(slug, source_file, def)` prefab definitions in deterministic order (`AGT-4`).
    pub fn entries(&self) -> impl Iterator<Item = (&str, &str, &PrefabDef)> {
        self.defs
            .iter()
            .map(|(slug, stored)| (slug.as_str(), stored.file.as_str(), &stored.def))
    }

    /// Check whether a registered prefab (resolving `inherit` chains) resolves to `EntityFlags::PERSISTENT`.
    #[must_use]
    pub fn is_prefab_persistent(&self, slug: &str) -> Option<bool> {
        let mut visiting = BTreeSet::new();
        self.merge_inheritance(slug, &mut visiting)
            .ok()
            .map(|def| def.flags.persistent)
    }

    /// List all tracked live prefab instances.
    #[must_use]
    pub fn instances(&self) -> &[PrefabInstance] {
        &self.instances
    }

    /// Validate a loaded prefab (and its inheritance/child hierarchy) against `world` schemas.
    pub fn validate(&self, slug: &str, world: &mut World) -> Result<(), PrefabError> {
        let mut stack = BTreeSet::new();
        self.resolve_tree(slug, world, &mut stack).map(|_| ())
    }

    /// Instantiate `slug` into `world`, registering `LineageRecord`s and tracking the live instance.
    pub fn spawn_prefab(
        &mut self,
        slug: &str,
        world: &mut World,
        lineage_table: &mut LineageTable,
    ) -> Result<mycelium_schema::EntityId, PrefabError> {
        self.spawn_prefab_at(slug, world, lineage_table, None, None)
    }

    /// Instantiate `slug` at an optional world position override and optional root `OriginKind`.
    pub fn spawn_prefab_at(
        &mut self,
        slug: &str,
        world: &mut World,
        lineage_table: &mut LineageTable,
        root_pos: Option<WorldPos3d>,
        root_origin_override: Option<OriginKind>,
    ) -> Result<mycelium_schema::EntityId, PrefabError> {
        let file = self
            .defs
            .get(slug)
            .map(|s| s.file.clone())
            .ok_or_else(|| PrefabError {
                file: String::new(),
                prefab_slug: slug.to_string(),
                path: String::new(),
                message: format!("unknown prefab `{slug}`"),
            })?;

        let mut stack = BTreeSet::new();
        let mut resolved = self.resolve_tree(slug, world, &mut stack)?;

        if let Some(pos) = root_pos {
            let mut wt = if let Some(existing) = resolved.components.get("world_transform3d")
                && existing.len() == core::mem::size_of::<WorldTransform3d>()
            {
                WorldTransform3d::read_component_bytes(existing)
            } else {
                WorldTransform3d::default()
            };
            wt.chunk = pos.chunk;
            wt.local_position = pos.local;
            let mut wt_bytes = vec![0u8; core::mem::size_of::<WorldTransform3d>()];
            wt.write_component_bytes(&mut wt_bytes);
            resolved
                .components
                .insert("world_transform3d".to_string(), wt_bytes);
        }

        let mut nodes = BTreeMap::new();
        let root_entity = spawn_resolved_node(
            &file,
            slug,
            &resolved,
            None,
            root_origin_override,
            world,
            lineage_table,
            &mut nodes,
        )?;

        self.instances.push(PrefabInstance {
            prefab_slug: slug.to_string(),
            root_entity,
            nodes,
        });
        Ok(root_entity)
    }

    /// Reload a `.prefab.ron` definition and 3-way patch all live instances matching it or inheriting from it (`WORLD-4`, `D-8`).
    pub fn reload_prefab_ron(
        &mut self,
        file: &str,
        ron_str: &str,
        world: &mut World,
        lineage_table: &mut LineageTable,
    ) -> Result<PrefabPatchReport, PrefabError> {
        let slug = self.load_prefab_ron(file, ron_str)?;
        let mut stack = BTreeSet::new();
        let _ = self.resolve_tree(&slug, world, &mut stack)?;

        let affected_slugs: BTreeSet<String> = self
            .defs
            .keys()
            .filter(|cand| self.inherits_from(cand, &slug))
            .cloned()
            .collect();

        let mut report = PrefabPatchReport {
            prefab_slug: slug,
            ..PrefabPatchReport::default()
        };

        self.instances
            .retain(|inst| world.entities().is_alive(inst.root_entity));

        for idx in 0..self.instances.len() {
            let inst_slug = self.instances[idx].prefab_slug.clone();
            if !affected_slugs.contains(&inst_slug) {
                continue;
            }
            let inst_file = self
                .defs
                .get(&inst_slug)
                .map(|s| s.file.clone())
                .unwrap_or_else(|| file.to_string());
            let mut stack = BTreeSet::new();
            let resolved = self.resolve_tree(&inst_slug, world, &mut stack)?;
            let mut inst = self.instances[idx].clone();
            patch_instance(
                &inst_file,
                &inst_slug,
                &resolved,
                &mut inst,
                world,
                lineage_table,
                &mut report,
            )?;
            self.instances[idx] = inst;
            report.instances_patched += 1;
        }

        Ok(report)
    }

    fn inherits_from(&self, candidate: &str, target: &str) -> bool {
        let mut cur = Some(candidate);
        let mut visited = BTreeSet::new();
        while let Some(slug) = cur {
            if slug == target {
                return true;
            }
            if !visited.insert(slug.to_string()) {
                break;
            }
            cur = self.defs.get(slug).and_then(|s| s.def.inherit.as_deref());
        }
        false
    }

    fn resolve_tree(
        &self,
        slug: &str,
        world: &mut World,
        visiting: &mut BTreeSet<String>,
    ) -> Result<ResolvedNode, PrefabError> {
        let merged = self.merge_inheritance(slug, visiting)?;
        let file = self
            .defs
            .get(slug)
            .map(|s| s.file.clone())
            .unwrap_or_default();
        self.build_resolved_node(
            &file,
            slug,
            "",
            Some(slug.to_string()),
            merged.flags,
            &merged.components,
            &merged.children,
            world,
            visiting,
        )
    }

    fn merge_inheritance(
        &self,
        slug: &str,
        visiting: &mut BTreeSet<String>,
    ) -> Result<PrefabDef, PrefabError> {
        if !visiting.insert(slug.to_string()) {
            return Err(PrefabError {
                file: String::new(),
                prefab_slug: slug.to_string(),
                path: "inherit".into(),
                message: format!("inheritance cycle involving `{slug}`"),
            });
        }
        let stored = self.defs.get(slug).ok_or_else(|| PrefabError {
            file: String::new(),
            prefab_slug: slug.to_string(),
            path: String::new(),
            message: format!("unknown prefab `{slug}`"),
        })?;
        let def = stored.def.clone();

        let result = if let Some(ref base_slug) = def.inherit {
            let mut base = self.merge_inheritance(base_slug, visiting)?;
            base.slug = def.slug.clone();
            base.flags = merge_flags(base.flags, def.flags);
            merge_component_maps(&mut base.components, &def.components);
            merge_children(&mut base.children, &def.children, &stored.file, slug)?;
            Ok(base)
        } else {
            validate_unique_child_keys(&def.children, &stored.file, slug, "")?;
            Ok(def)
        };

        visiting.remove(slug);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn build_resolved_node(
        &self,
        file: &str,
        prefab_slug: &str,
        key_path: &str,
        name: Option<String>,
        flags: PrefabFlags,
        components: &BTreeMap<String, ron::Value>,
        children: &[PrefabChildDef],
        world: &mut World,
        visiting: &mut BTreeSet<String>,
    ) -> Result<ResolvedNode, PrefabError> {
        let mut encoded_components = BTreeMap::new();
        for (comp_slug, ron_val) in components {
            let cid = world
                .components()
                .id_by_slug(comp_slug)
                .ok_or_else(|| PrefabError {
                    file: file.to_string(),
                    prefab_slug: prefab_slug.to_string(),
                    path: format!("{key_path}.{comp_slug}"),
                    message: format!("unknown component `{comp_slug}`"),
                })?;
            let schema = *world.components().schema(cid);
            let json_val = ron_value_to_json(ron_val).map_err(|msg| PrefabError {
                file: file.to_string(),
                prefab_slug: prefab_slug.to_string(),
                path: format!("{key_path}.{comp_slug}"),
                message: msg,
            })?;
            let mut bytes = schema.default_bytes();
            let mut syms = ArenaSymbols(world.arena_mut());
            decode_component_json_patch(&schema, &json_val, &mut bytes, &mut syms).map_err(
                |err| PrefabError {
                    file: file.to_string(),
                    prefab_slug: prefab_slug.to_string(),
                    path: format!("{key_path}.{}", err.path),
                    message: err.message,
                },
            )?;
            validate_finite_bytes(&schema, &bytes).map_err(|err| PrefabError {
                file: file.to_string(),
                prefab_slug: prefab_slug.to_string(),
                path: format!("{key_path}.{}", err.path),
                message: err.message,
            })?;
            encoded_components.insert(comp_slug.clone(), bytes);
        }

        let has_mover = encoded_components.contains_key("mover3d")
            || encoded_components.contains_key("mover2d");
        let resolved_flags = flags.resolve_entity_flags(has_mover);

        validate_unique_child_keys(children, file, prefab_slug, key_path)?;

        let mut resolved_children = Vec::with_capacity(children.len());
        for child in children {
            let child_path = if key_path.is_empty() {
                child.key.clone()
            } else {
                format!("{key_path}/{}", child.key)
            };
            if let Some(ref sub_slug) = child.prefab {
                let mut sub = self.merge_inheritance(sub_slug, visiting)?;
                let c_flags = child.flags.map_or(sub.flags, |f| merge_flags(sub.flags, f));
                merge_component_maps(&mut sub.components, &child.components);
                merge_children(&mut sub.children, &child.children, file, prefab_slug)?;
                resolved_children.push(self.build_resolved_node(
                    file,
                    prefab_slug,
                    &child_path,
                    child.name.clone().or_else(|| Some(child.key.clone())),
                    c_flags,
                    &sub.components,
                    &sub.children,
                    world,
                    visiting,
                )?);
            } else {
                resolved_children.push(self.build_resolved_node(
                    file,
                    prefab_slug,
                    &child_path,
                    child.name.clone().or_else(|| Some(child.key.clone())),
                    child.flags.unwrap_or_default(),
                    &child.components,
                    &child.children,
                    world,
                    visiting,
                )?);
            }
        }

        Ok(ResolvedNode {
            key_path: key_path.to_string(),
            name,
            flags: resolved_flags,
            components: encoded_components,
            children: resolved_children,
        })
    }
}

fn merge_flags(base: PrefabFlags, over: PrefabFlags) -> PrefabFlags {
    PrefabFlags {
        is_static: over.is_static.or(base.is_static),
        visible: over.visible,
        enabled: over.enabled,
        persistent: over.persistent,
        local_only: over.local_only,
    }
}

fn merge_component_maps(
    base: &mut BTreeMap<String, ron::Value>,
    over: &BTreeMap<String, ron::Value>,
) {
    for (slug, val) in over {
        match (base.get_mut(slug), val) {
            (Some(ron::Value::Map(bmap)), ron::Value::Map(omap)) => {
                for (k, v) in omap.iter() {
                    bmap.insert(k.clone(), v.clone());
                }
            }
            _ => {
                base.insert(slug.clone(), val.clone());
            }
        }
    }
}

fn validate_unique_child_keys(
    children: &[PrefabChildDef],
    file: &str,
    slug: &str,
    parent_path: &str,
) -> Result<(), PrefabError> {
    let mut seen = BTreeSet::new();
    for child in children {
        if child.key.is_empty() {
            return Err(PrefabError {
                file: file.to_string(),
                prefab_slug: slug.to_string(),
                path: parent_path.to_string(),
                message: "child node key must not be empty".into(),
            });
        }
        if !seen.insert(&child.key) {
            return Err(PrefabError {
                file: file.to_string(),
                prefab_slug: slug.to_string(),
                path: parent_path.to_string(),
                message: format!("duplicate sibling child key `{}`", child.key),
            });
        }
    }
    Ok(())
}

fn merge_children(
    base: &mut Vec<PrefabChildDef>,
    over: &[PrefabChildDef],
    file: &str,
    slug: &str,
) -> Result<(), PrefabError> {
    validate_unique_child_keys(over, file, slug, "")?;
    for child in over {
        if let Some(existing) = base.iter_mut().find(|c| c.key == child.key) {
            if child.prefab.is_some() {
                existing.prefab = child.prefab.clone();
            }
            if child.name.is_some() {
                existing.name = child.name.clone();
            }
            if let Some(f) = child.flags {
                existing.flags = Some(match existing.flags {
                    Some(prev) => merge_flags(prev, f),
                    None => f,
                });
            }
            merge_component_maps(&mut existing.components, &child.components);
            merge_children(&mut existing.children, &child.children, file, slug)?;
        } else {
            base.push(child.clone());
        }
    }
    Ok(())
}
