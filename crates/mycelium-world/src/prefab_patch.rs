//! 3-way key-matched live prefab patching (`WORLD-4`, `D-8`) and RON-to-JSON conversion.

use std::collections::BTreeMap;

use mycelium_api::WorldHost;
use mycelium_ecs::World;
use mycelium_schema::{EntityId, MigrationPlan};
use serde_json::{Map as JsonMap, Value as Json};

use crate::lineage::{LineageTable, OriginKind};
use crate::prefab_types::{
    PrefabError, PrefabInstance, PrefabLiveNode, PrefabPatchReport, ResolvedNode,
};

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_resolved_node(
    file: &str,
    prefab_slug: &str,
    node: &ResolvedNode,
    parent: Option<EntityId>,
    origin_override: Option<OriginKind>,
    world: &mut World,
    lineage_table: &mut LineageTable,
    out_nodes: &mut BTreeMap<String, PrefabLiveNode>,
) -> Result<EntityId, PrefabError> {
    let origin = origin_override.unwrap_or_else(|| OriginKind::Prefab {
        file: file.to_string(),
        prefab_slug: prefab_slug.to_string(),
        key_path: node.key_path.clone(),
    });
    let lineage = lineage_table.register(origin);
    let entity = world
        .spawn_immediate(parent, node.flags, node.name.as_deref(), lineage)
        .map_err(|msg| PrefabError {
            file: file.to_string(),
            prefab_slug: prefab_slug.to_string(),
            path: node.key_path.clone(),
            message: msg,
        })?;

    for (comp_slug, bytes) in &node.components {
        let cid = world
            .components()
            .id_by_slug(comp_slug)
            .ok_or_else(|| PrefabError {
                file: file.to_string(),
                prefab_slug: prefab_slug.to_string(),
                path: format!("{}.{comp_slug}", node.key_path),
                message: format!("component `{comp_slug}` disappeared"),
            })?;
        world
            .insert_authored_raw(entity, cid, bytes)
            .map_err(|msg| PrefabError {
                file: file.to_string(),
                prefab_slug: prefab_slug.to_string(),
                path: format!("{}.{comp_slug}", node.key_path),
                message: msg,
            })?;
    }

    out_nodes.insert(
        node.key_path.clone(),
        PrefabLiveNode {
            entity,
            lineage,
            authored_components: node.components.clone(),
        },
    );

    for child in &node.children {
        spawn_resolved_node(
            file,
            prefab_slug,
            child,
            Some(entity),
            None,
            world,
            lineage_table,
            out_nodes,
        )?;
    }

    Ok(entity)
}

fn collect_expected_nodes<'a>(
    node: &'a ResolvedNode,
    parent_key_path: Option<String>,
    out: &mut BTreeMap<String, (Option<String>, &'a ResolvedNode)>,
) {
    out.insert(node.key_path.clone(), (parent_key_path, node));
    for child in &node.children {
        collect_expected_nodes(child, Some(node.key_path.clone()), out);
    }
}

pub(crate) fn patch_instance(
    file: &str,
    prefab_slug: &str,
    resolved_root: &ResolvedNode,
    inst: &mut PrefabInstance,
    world: &mut World,
    lineage_table: &mut LineageTable,
    report: &mut PrefabPatchReport,
) -> Result<(), PrefabError> {
    let mut expected = BTreeMap::new();
    collect_expected_nodes(resolved_root, None, &mut expected);

    let removed_keys: Vec<String> = inst
        .nodes
        .keys()
        .filter(|k| !expected.contains_key(*k))
        .cloned()
        .collect();
    for k in removed_keys.into_iter().rev() {
        if let Some(old_node) = inst.nodes.remove(&k)
            && world.despawn_immediate(old_node.entity)
        {
            report.entities_despawned += 1;
        }
    }

    for (key_path, (parent_kp, target)) in expected {
        if let Some(live_node) = inst.nodes.get_mut(&key_path)
            && world.entities().is_alive(live_node.entity)
        {
            let entity = live_node.entity;
            world.set_entity_flags(entity, target.flags);
            if let Some(ref name) = target.name {
                world.set_entity_name(entity, Some(name));
            }
            patch_node_components(file, prefab_slug, entity, live_node, target, world)?;
            report.entities_updated += 1;
        } else {
            let parent_ent = parent_kp
                .as_ref()
                .and_then(|pk| inst.nodes.get(pk))
                .map(|n| n.entity);
            let origin = OriginKind::Prefab {
                file: file.to_string(),
                prefab_slug: prefab_slug.to_string(),
                key_path: key_path.clone(),
            };
            let lineage = lineage_table.register(origin);
            let entity = world
                .spawn_immediate(parent_ent, target.flags, target.name.as_deref(), lineage)
                .map_err(|msg| PrefabError {
                    file: file.to_string(),
                    prefab_slug: prefab_slug.to_string(),
                    path: key_path.clone(),
                    message: msg,
                })?;
            for (comp_slug, bytes) in &target.components {
                if let Some(cid) = world.components().id_by_slug(comp_slug) {
                    let _ = world.insert_authored_raw(entity, cid, bytes);
                }
            }
            inst.nodes.insert(
                key_path,
                PrefabLiveNode {
                    entity,
                    lineage,
                    authored_components: target.components.clone(),
                },
            );
            report.entities_spawned += 1;
        }
    }

    Ok(())
}

fn patch_node_components(
    file: &str,
    prefab_slug: &str,
    entity: EntityId,
    live_node: &mut PrefabLiveNode,
    target: &ResolvedNode,
    world: &mut World,
) -> Result<(), PrefabError> {
    let removed_comps: Vec<String> = live_node
        .authored_components
        .keys()
        .filter(|slug| !target.components.contains_key(*slug))
        .cloned()
        .collect();
    for slug in removed_comps {
        if let Some(cid) = world.components().id_by_slug(&slug) {
            world.remove_raw(entity, cid);
        }
        live_node.authored_components.remove(&slug);
    }

    for (comp_slug, new_authored) in &target.components {
        let Some(cid) = world.components().id_by_slug(comp_slug) else {
            continue;
        };
        let schema = *world.components().schema(cid);
        let mut old_live = vec![0u8; schema.size];
        if world.read_component_raw(entity, cid, &mut old_live) {
            let plan = MigrationPlan::compute(&schema, &schema);
            let mut out_new = vec![0u8; schema.size];
            let old_authored = live_node
                .authored_components
                .get(comp_slug)
                .map(Vec::as_slice);
            plan.migrate_row(&old_live, old_authored, Some(new_authored), &mut out_new);
            world
                .insert_authored_raw(entity, cid, new_authored)
                .map_err(|msg| PrefabError {
                    file: file.to_string(),
                    prefab_slug: prefab_slug.to_string(),
                    path: format!("{}.{comp_slug}", target.key_path),
                    message: msg,
                })?;
            if out_new != *new_authored {
                world
                    .insert_raw(entity, cid, &out_new)
                    .map_err(|msg| PrefabError {
                        file: file.to_string(),
                        prefab_slug: prefab_slug.to_string(),
                        path: format!("{}.{comp_slug}", target.key_path),
                        message: msg,
                    })?;
            }
        } else {
            world
                .insert_authored_raw(entity, cid, new_authored)
                .map_err(|msg| PrefabError {
                    file: file.to_string(),
                    prefab_slug: prefab_slug.to_string(),
                    path: format!("{}.{comp_slug}", target.key_path),
                    message: msg,
                })?;
        }
        live_node
            .authored_components
            .insert(comp_slug.clone(), new_authored.clone());
    }

    Ok(())
}

/// Convert a parsed [`ron::Value`] into [`serde_json::Value`] for `mycelium-schema` reflection decoding.
pub fn ron_value_to_json(val: &ron::Value) -> Result<Json, String> {
    match val {
        ron::Value::Bool(b) => Ok(Json::Bool(*b)),
        ron::Value::Char(c) => Ok(Json::String(c.to_string())),
        ron::Value::String(s) => Ok(Json::String(s.clone())),
        ron::Value::Unit => Ok(Json::Null),
        ron::Value::Option(opt) => match opt {
            Some(inner) => ron_value_to_json(inner),
            None => Ok(Json::Null),
        },
        ron::Value::Seq(items) => {
            let mut arr = Vec::with_capacity(items.len());
            for item in items {
                arr.push(ron_value_to_json(item)?);
            }
            Ok(Json::Array(arr))
        }
        ron::Value::Bytes(bytes) => Ok(Json::Array(bytes.iter().map(|&b| Json::from(b)).collect())),
        ron::Value::Number(num) => ron_number_to_json(num),
        ron::Value::Map(map) => {
            let mut obj = JsonMap::with_capacity(map.len());
            for (k, v) in map.iter() {
                let key = match k {
                    ron::Value::String(s) => s.clone(),
                    _ => return Err(format!("expected string map key in RON, got {k:?}")),
                };
                obj.insert(key, ron_value_to_json(v)?);
            }
            Ok(Json::Object(obj))
        }
    }
}

fn ron_number_to_json(num: &ron::Number) -> Result<Json, String> {
    match num {
        ron::Number::I8(v) => Ok(Json::from(*v)),
        ron::Number::I16(v) => Ok(Json::from(*v)),
        ron::Number::I32(v) => Ok(Json::from(*v)),
        ron::Number::I64(v) => Ok(Json::from(*v)),
        ron::Number::U8(v) => Ok(Json::from(*v)),
        ron::Number::U16(v) => Ok(Json::from(*v)),
        ron::Number::U32(v) => Ok(Json::from(*v)),
        ron::Number::U64(v) => Ok(Json::from(*v)),
        ron::Number::F32(v) => {
            let f = f64::from(v.get());
            if !f.is_finite() {
                return Err("non-finite f32 in RON".into());
            }
            serde_json::Number::from_f64(f)
                .map(Json::Number)
                .ok_or_else(|| "invalid f32 number for JSON".into())
        }
        ron::Number::F64(v) => {
            let f = v.get();
            if !f.is_finite() {
                return Err("non-finite f64 in RON".into());
            }
            serde_json::Number::from_f64(f)
                .map(Json::Number)
                .ok_or_else(|| "invalid f64 number for JSON".into())
        }
        _ => Err("unsupported RON numeric variant".into()),
    }
}
