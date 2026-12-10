//! Game-side MCP tool execution (`AGT-3`..`AGT-6`).

use mycelium_ecs::{EntityQueryFilter, TraceFilter, World};
use mycelium_protocol::ToolOutcome;
use mycelium_schema::{EntityFlags, EntityId, LineageId};
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
pub use crate::tools_sim::replay_tape_with_vtable;

impl EngineRuntime {
    /// Execute a game-side MCP tool against the live runtime or one of its CoW forks.
    pub fn handle_tool(&mut self, tool: &str, args: &Json) -> ToolOutcome {
        match self.dispatch_tool(tool, args) {
            Ok(outcome) => outcome,
            Err(err) => ToolOutcome::error(err),
        }
    }

    fn dispatch_tool(&mut self, tool: &str, args: &Json) -> Result<ToolOutcome, String> {
        match tool {
            "get_director_focus" => {
                self.director_focus.tick = self.world.tick();
                self.director_focus.paused = self.paused;
                Ok(ToolOutcome::json(
                    &serde_json::to_value(&self.director_focus).map_err(|e| e.to_string())?,
                ))
            }
            "describe_schemas" => {
                let filter = args.get("filter").and_then(Json::as_str);
                let mut base = self.world.describe_schemas(filter);
                let vtable = self.logic.active_vtable();
                let matches = |s: &str| filter.is_none_or(|f| s.contains(f));
                let systems: Vec<Json> = vtable
                    .systems
                    .iter()
                    .filter(|s| matches(s.slug))
                    .map(|s| {
                        json!({
                            "slug": s.slug,
                            "phase": s.phase,
                            "domain": s.domain,
                            "before": s.before,
                            "after": s.after,
                        })
                    })
                    .collect();
                let procgen: Vec<Json> = vtable
                    .procgen_stages
                    .iter()
                    .filter(|p| matches(p.slug))
                    .map(|p| json!({ "slug": p.slug, "priority": p.priority }))
                    .collect();
                let probes: Vec<Json> = vtable
                    .probes
                    .iter()
                    .filter(|p| matches(p.slug))
                    .map(|p| json!({ "slug": p.slug, "description": p.description }))
                    .collect();
                if let Some(obj) = base.as_object_mut() {
                    obj.insert("systems".into(), Json::Array(systems));
                    obj.insert("procgen_stages".into(), Json::Array(procgen));
                    obj.insert("probes".into(), Json::Array(probes));
                    obj.insert("logic_generation".into(), json!(self.logic.generation()));
                }
                Ok(ToolOutcome::json(&base))
            }
            "present_tuners" => {
                let fields: Vec<String> = args
                    .get("fields")
                    .and_then(Json::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                self.presented_tuners.clone_from(&fields);
                self.tuner_drawer.present_tuners(&fields);
                Ok(ToolOutcome::json(&json!({
                    "presented_tuners": fields,
                })))
            }
            "commit_tuners" => self.tool_commit_tuners(),
            "query_entities" => self.tool_query_entities(args),
            "inspect_entity" => self.tool_inspect_entity(args),
            "read_trace" => self.tool_read_trace(args),
            "spatial_query" => self.tool_spatial_query(args),
            "patch_world" => self.tool_patch_world(args),
            "observe_view" => self.tool_observe_view(args),
            "pick_pixel" => self.tool_pick_pixel(args),
            "audit_region" => self.tool_audit_region(args),
            "capture_clip" => self.tool_capture_clip(args),
            "fork_world" => self.tool_fork_world(args),
            "step_sim" => self.tool_step_sim(args),
            "run_sequence" => self.tool_run_sequence(args),
            "run_probe" => self.tool_run_probe(args),
            "sim_batch" => self.tool_sim_batch(args),
            "save_tape" => self.tool_save_tape(args),
            "replay_tape" => self.tool_replay_tape(args),
            other => Err(format!("unknown game tool `{other}`")),
        }
    }

    pub(crate) fn resolve_world(&self, target: Option<&str>) -> Result<&World, String> {
        match target {
            None | Some("live") => Ok(&self.world),
            Some(fork_id) => self
                .forks
                .get(fork_id)
                .ok_or_else(|| format!("unknown fork `{fork_id}`")),
        }
    }

    pub(crate) fn resolve_world_mut(&mut self, target: Option<&str>) -> Result<&mut World, String> {
        match target {
            None | Some("live") => Ok(&mut self.world),
            Some(fork_id) => self
                .forks
                .get_mut(fork_id)
                .ok_or_else(|| format!("unknown fork `{fork_id}`")),
        }
    }

    fn tool_commit_tuners(&mut self) -> Result<ToolOutcome, String> {
        let mut committed = self.tuner_drawer.commit_to_source(&self.project_root)?;
        if !self.director_focus.dirty_tuners.is_empty() {
            let tuning_dir = self.project_root.join("world/tuning");
            std::fs::create_dir_all(&tuning_dir)
                .map_err(|e| format!("creating {}: {e}", tuning_dir.display()))?;
            for dirty in std::mem::take(&mut self.director_focus.dirty_tuners) {
                let file_path = tuning_dir.join(format!("{}.ron", dirty.target));
                let text = format!("(\n    {}: {},\n)\n", dirty.field, dirty.value);
                std::fs::write(&file_path, text)
                    .map_err(|e| format!("writing {}: {e}", file_path.display()))?;
                committed.push(format!("{}.{}", dirty.target, dirty.field));
            }
        }
        Ok(ToolOutcome::json(&json!({ "committed": committed })))
    }

    fn tool_query_entities(&self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let world = self.resolve_world(target)?;
        let filter = EntityQueryFilter {
            required_components: json_string_vec(args.get("components")),
            without_components: json_string_vec(args.get("without")),
            name: args.get("name").and_then(Json::as_str).map(str::to_string),
            lineage: args
                .get("lineage")
                .and_then(Json::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map(LineageId),
            limit: args.get("limit").and_then(Json::as_u64).map(|v| v as usize),
        };
        let rows = world.query_entities_filtered(&filter)?;
        Ok(ToolOutcome::json(&json!({
            "tick": world.tick(),
            "count": rows.len(),
            "entities": rows,
        })))
    }

    fn tool_inspect_entity(&self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let raw_id = if let Some(id) = args.get("entity").and_then(Json::as_u64) {
            id
        } else if let Some(pin_name) = args.get("pin").and_then(Json::as_str) {
            let pin = self
                .director_focus
                .pins
                .iter()
                .find(|p| {
                    p.name == pin_name
                        || p.name.trim_start_matches('@') == pin_name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @pin `{pin_name}`"))?;
            pin.entity
                .ok_or_else(|| format!("@pin `{pin_name}` is not attached to an entity"))?
        } else {
            return Err("inspect_entity requires `entity` (u64) or `pin` (`@1`)".into());
        };
        let eid = EntityId::from_raw(raw_id)
            .ok_or_else(|| format!("invalid EntityId {raw_id} (generation 0)"))?;
        let world = self.resolve_world(target)?;
        let mut inspected = world
            .inspect_entity_json(eid)
            .ok_or_else(|| format!("entity {raw_id} is not alive"))?;
        if let Some(obj) = inspected.as_object_mut() {
            let lin_id = obj
                .get("lineage")
                .and_then(Json::as_u64)
                .map_or(LineageId::DYNAMIC, |v| LineageId(v as u32));
            let lin_info = self.resolve_lineage_info(lin_id);
            if let Ok(val) = serde_json::to_value(lin_info) {
                obj.insert("lineage_info".into(), val);
            }
        }
        Ok(ToolOutcome::json(&inspected))
    }

    fn tool_spatial_query(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        use glam::Vec3;
        use mycelium_api::{NavQueryBackend, SpatialQueryBackend, WorldPos3d};
        use mycelium_schema::ChunkCoord;

        let kind = args
            .get("kind")
            .and_then(Json::as_str)
            .ok_or_else(|| "spatial_query requires `kind`".to_string())?;
        let params = args
            .get("params")
            .ok_or_else(|| "spatial_query requires `params` object".to_string())?;

        self.world_manager.physics.sync_from_world(&self.world);
        self.world_manager.nav.sync_dynamic_blockers(&self.world);

        let parse_chunk = |key: &str| -> ChunkCoord {
            params
                .get(key)
                .and_then(Json::as_array)
                .filter(|a| a.len() == 3)
                .map_or(ChunkCoord::ZERO, |a| {
                    ChunkCoord::new(
                        a[0].as_i64().unwrap_or(0) as i32,
                        a[1].as_i64().unwrap_or(0) as i32,
                        a[2].as_i64().unwrap_or(0) as i32,
                    )
                })
        };
        let parse_vec3 = |key: &str, default: Vec3| -> Vec3 {
            params
                .get(key)
                .and_then(Json::as_array)
                .filter(|a| a.len() == 3)
                .map_or(default, |a| {
                    Vec3::new(
                        a[0].as_f64().unwrap_or(0.0) as f32,
                        a[1].as_f64().unwrap_or(0.0) as f32,
                        a[2].as_f64().unwrap_or(0.0) as f32,
                    )
                })
        };
        let mask = params
            .get("mask")
            .and_then(Json::as_u64)
            .map_or(u32::MAX, |v| v as u32);
        let cs = self.world_manager.chunk_size;

        match kind {
            "raycast3d" => {
                let origin = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("origin_chunk"),
                    parse_vec3("origin_local", Vec3::ZERO),
                    cs,
                );
                let dir = parse_vec3("dir", Vec3::NEG_Z);
                let max_dist = params
                    .get("max_dist")
                    .and_then(Json::as_f64)
                    .unwrap_or(100.0) as f32;
                let hit = self
                    .world_manager
                    .pick_ray3d(origin, dir, max_dist, mask)
                    .map(|h| {
                        let abs = h.point.relative_to(ChunkCoord::ZERO, cs);
                        json!({
                            "entity": h.entity.map(EntityId::raw),
                            "collider_id": h.collider_id,
                            "distance": h.distance,
                            "chunk": [h.point.chunk.x, h.point.chunk.y, h.point.chunk.z],
                            "local": [h.point.local.x, h.point.local.y, h.point.local.z],
                            "point": [abs.x, abs.y, abs.z],
                            "normal": [h.normal.x, h.normal.y, h.normal.z],
                            "lineage": self.resolve_lineage_info(h.lineage),
                        })
                    });
                Ok(ToolOutcome::json(&json!({ "hit": hit })))
            }
            "cast_sphere3d" => {
                let origin = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("origin_chunk"),
                    parse_vec3("origin_local", Vec3::ZERO),
                    cs,
                );
                let radius = params.get("radius").and_then(Json::as_f64).unwrap_or(0.5) as f32;
                let dir = parse_vec3("dir", Vec3::NEG_Z);
                let max_dist = params
                    .get("max_dist")
                    .and_then(Json::as_f64)
                    .unwrap_or(100.0) as f32;
                let ignore_id = params
                    .get("ignore_entity")
                    .and_then(Json::as_u64)
                    .unwrap_or(0);
                let hit = self
                    .world_manager
                    .cast_sphere3d(origin, radius, dir, max_dist, mask, ignore_id)
                    .map(|h| {
                        let center_abs = h.center.relative_to(ChunkCoord::ZERO, cs);
                        let point_abs = h.point.relative_to(ChunkCoord::ZERO, cs);
                        json!({
                            "entity": h.entity.map(EntityId::raw),
                            "collider_id": h.collider_id,
                            "toi": h.toi,
                            "distance": h.distance,
                            "center_chunk": [h.center.chunk.x, h.center.chunk.y, h.center.chunk.z],
                            "center_local": [h.center.local.x, h.center.local.y, h.center.local.z],
                            "center": [center_abs.x, center_abs.y, center_abs.z],
                            "chunk": [h.point.chunk.x, h.point.chunk.y, h.point.chunk.z],
                            "local": [h.point.local.x, h.point.local.y, h.point.local.z],
                            "point": [point_abs.x, point_abs.y, point_abs.z],
                            "normal": [h.normal.x, h.normal.y, h.normal.z],
                            "lineage": self.resolve_lineage_info(h.lineage),
                        })
                    });
                Ok(ToolOutcome::json(&json!({ "hit": hit })))
            }
            "ground_under" => {
                let pos = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("chunk"),
                    parse_vec3("local", Vec3::ZERO),
                    cs,
                );
                let radius = params.get("radius").and_then(Json::as_f64).unwrap_or(0.4) as f32;
                let max_drop = params
                    .get("max_drop")
                    .and_then(Json::as_f64)
                    .unwrap_or(50.0) as f32;
                let hit = self
                    .world_manager
                    .ground_under3d(pos, radius, max_drop, mask)
                    .map(|g| {
                        json!({
                            "entity": g.entity.map(EntityId::raw),
                            "distance": g.distance,
                            "chunk": [g.point.chunk.x, g.point.chunk.y, g.point.chunk.z],
                            "local": [g.point.local.x, g.point.local.y, g.point.local.z],
                            "normal": [g.normal.x, g.normal.y, g.normal.z],
                            "collider_id": g.collider_id,
                            "material_id": g.material_id,
                            "lineage": self.resolve_lineage_info(g.lineage),
                        })
                    });
                Ok(ToolOutcome::json(&json!({ "ground": hit })))
            }
            "overlap_sphere" => {
                let center = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("chunk"),
                    parse_vec3("local", Vec3::ZERO),
                    cs,
                );
                let radius = params.get("radius").and_then(Json::as_f64).unwrap_or(2.0) as f32;
                let mut ids = Vec::new();
                self.world_manager
                    .overlap_sphere3d(center, radius, mask, &mut ids);
                Ok(ToolOutcome::json(&json!({
                    "count": ids.len(),
                    "collider_ids": ids,
                })))
            }
            "nav_path" => {
                let start = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("start_chunk"),
                    parse_vec3("start_local", Vec3::ZERO),
                    cs,
                );
                let goal = WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk("goal_chunk"),
                    parse_vec3("goal_local", Vec3::ZERO),
                    cs,
                );
                let profile = params.get("profile_id").and_then(Json::as_u64).unwrap_or(0) as u32;
                let mut waypoints = Vec::new();
                let complete = self
                    .world_manager
                    .find_path(profile, start, goal, &mut waypoints);
                let pts: Vec<Json> = waypoints
                    .into_iter()
                    .map(|w| {
                        json!({
                            "chunk": [w.chunk.x, w.chunk.y, w.chunk.z],
                            "local": [w.local.x, w.local.y, w.local.z],
                        })
                    })
                    .collect();
                Ok(ToolOutcome::json(&json!({
                    "complete": complete,
                    "waypoints": pts,
                })))
            }
            other => Err(format!("unknown spatial_query kind `{other}`")),
        }
    }

    fn tool_read_trace(&self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let world = self.resolve_world(target)?;
        let entity = match args.get("entity").and_then(Json::as_u64) {
            Some(raw) => Some(
                EntityId::from_raw(raw)
                    .ok_or_else(|| format!("invalid EntityId {raw} (generation 0)"))?,
            ),
            None => None,
        };
        let filter = TraceFilter {
            entity,
            component: args
                .get("component")
                .and_then(Json::as_str)
                .map(str::to_string),
            event: args.get("event").and_then(Json::as_str).map(str::to_string),
            system: args
                .get("system")
                .and_then(Json::as_str)
                .map(str::to_string),
            kind: None,
            since_tick: args.get("since_tick").and_then(Json::as_u64),
            limit: args.get("limit").and_then(Json::as_u64).map(|v| v as usize),
        };
        let entries = world.trace().query(&filter, world.arena());
        Ok(ToolOutcome::json(&json!({
            "tick": world.tick(),
            "count": entries.len(),
            "entries": entries,
        })))
    }

    fn tool_patch_world(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let op = args
            .get("op")
            .and_then(Json::as_str)
            .ok_or_else(|| "patch_world requires `op`".to_string())?;

        match op {
            "pause" => {
                self.paused = true;
                self.director_focus.paused = true;
                Ok(ToolOutcome::json(
                    &json!({ "paused": true, "tick": self.world.tick() }),
                ))
            }
            "resume" => {
                self.paused = false;
                self.director_focus.paused = false;
                Ok(ToolOutcome::json(
                    &json!({ "paused": false, "tick": self.world.tick() }),
                ))
            }
            "spawn" => {
                if let Some(prefab_slug) = args.get("prefab").and_then(Json::as_str)
                    && (target.is_none() || target == Some("live"))
                {
                    let root_eid = self
                        .world_manager
                        .prefabs
                        .spawn_prefab(
                            prefab_slug,
                            &mut self.world,
                            &mut self.world_manager.lineage,
                        )
                        .map_err(|e| e.to_string())?;
                    return Ok(ToolOutcome::json(&json!({
                        "spawned": root_eid.raw(),
                        "prefab": prefab_slug,
                    })));
                }
                let name = args.get("name").and_then(Json::as_str);
                let world = self.resolve_world_mut(target)?;
                let eid = world.spawn_immediate(
                    None,
                    EntityFlags::DEFAULT_ACTOR,
                    name,
                    LineageId::DYNAMIC,
                )?;
                if let (Some(comp), Some(fields)) = (
                    args.get("component").and_then(Json::as_str),
                    args.get("fields"),
                ) {
                    world.patch_component_json(eid, comp, fields)?;
                }
                Ok(ToolOutcome::json(&json!({ "spawned": eid.raw() })))
            }
            "despawn" => {
                let raw = args
                    .get("entity")
                    .and_then(Json::as_u64)
                    .ok_or_else(|| "despawn requires `entity`".to_string())?;
                let eid =
                    EntityId::from_raw(raw).ok_or_else(|| format!("invalid EntityId {raw}"))?;
                let world = self.resolve_world_mut(target)?;
                let removed = world.despawn_immediate(eid);
                Ok(ToolOutcome::json(
                    &json!({ "despawned": removed, "entity": raw }),
                ))
            }
            "set_component" | "teleport" => {
                let raw = args
                    .get("entity")
                    .and_then(Json::as_u64)
                    .ok_or_else(|| format!("{op} requires `entity`"))?;
                let eid =
                    EntityId::from_raw(raw).ok_or_else(|| format!("invalid EntityId {raw}"))?;
                let comp = args
                    .get("component")
                    .and_then(Json::as_str)
                    .unwrap_or("world_transform_3d");
                let fields = args
                    .get("fields")
                    .ok_or_else(|| format!("{op} requires `fields` object"))?;
                let world = self.resolve_world_mut(target)?;
                world.patch_component_json(eid, comp, fields)?;
                Ok(ToolOutcome::json(&json!({
                    "patched": true,
                    "entity": raw,
                    "component": comp,
                })))
            }
            "set_tuner" => {
                let slug = args
                    .get("tuner")
                    .or_else(|| args.get("slug"))
                    .and_then(Json::as_str)
                    .ok_or_else(|| "set_tuner requires `tuner` slug".to_string())?;
                let fields = args
                    .get("fields")
                    .ok_or_else(|| "set_tuner requires `fields` object".to_string())?;
                let world = self.resolve_world_mut(target)?;
                let value = world.patch_tuner_json(slug, fields)?;
                Ok(ToolOutcome::json(&json!({
                    "patched": true,
                    "tuner": slug,
                    "value": value,
                })))
            }
            other => Err(format!("unsupported patch_world op `{other}`")),
        }
    }
}

fn json_string_vec(val: Option<&Json>) -> Vec<String> {
    val.and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}
