//! Game-side MCP tool execution (`AGT-3`..`AGT-6`).

use glam::Vec3;
use mycelium_api::{
    Component, Mover3d, NavQueryBackend, SpatialQueryBackend, WorldHost, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::{EntityQueryFilter, TraceFilter, TraceKind, World};
use mycelium_protocol::ToolOutcome;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
pub use crate::tools_sim::{replay_tape_in_project, replay_tape_with_vtable};

impl EngineRuntime {
    /// Execute a game-side MCP tool against the live runtime or one of its CoW forks.
    pub fn handle_tool(&mut self, tool: &str, args: &Json) -> ToolOutcome {
        self.handle_tool_with_bridge(
            tool,
            args,
            #[cfg(feature = "client")]
            None,
        )
    }

    /// Execute a game-side MCP tool while optionally sharing the live window's [`mycelium_render::RenderBridge`].
    pub fn handle_tool_with_bridge(
        &mut self,
        tool: &str,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> ToolOutcome {
        match self.dispatch_tool(
            tool,
            args,
            #[cfg(feature = "client")]
            live_bridge,
        ) {
            Ok(outcome) => outcome,
            Err(err) => ToolOutcome::error(err),
        }
    }

    fn dispatch_tool(
        &mut self,
        tool: &str,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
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
                let prefabs: Vec<Json> = self
                    .world_manager
                    .prefabs
                    .entries()
                    .filter(|(slug, _, _)| matches(slug))
                    .map(|(slug, file, _)| json!({ "slug": slug, "file": file }))
                    .collect();
                let regions: Vec<Json> = self
                    .world_manager
                    .regions
                    .entries()
                    .filter(|(slug, _)| matches(slug))
                    .map(|(slug, reg)| json!({ "slug": slug, "file": reg.file }))
                    .collect();
                let tactical_steps: Vec<Json> = [
                    "teleport",
                    "move_to",
                    "look_at",
                    "hold_action",
                    "tap_action",
                    "interact",
                    "wait_ticks",
                    "wait_until",
                    "assert",
                ]
                .into_iter()
                .filter(|s| matches(s))
                .map(Json::from)
                .collect();

                if let Some(obj) = base.as_object_mut() {
                    obj.insert("systems".into(), Json::Array(systems));
                    obj.insert("procgen_stages".into(), Json::Array(procgen));
                    obj.insert("probes".into(), Json::Array(probes));
                    obj.insert("prefabs".into(), Json::Array(prefabs));
                    obj.insert("regions".into(), Json::Array(regions));
                    obj.insert("tactical_steps".into(), Json::Array(tactical_steps));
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
                self.tuner_sync_generation = self.tuner_sync_generation.wrapping_add(1);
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
            "observe_view" => self.tool_observe_view(
                args,
                #[cfg(feature = "client")]
                live_bridge,
            ),
            "pick_pixel" => self.tool_pick_pixel(args),
            "audit_region" => self.tool_audit_region(
                args,
                #[cfg(feature = "client")]
                live_bridge,
            ),
            "capture_clip" => self.tool_capture_clip(
                args,
                #[cfg(feature = "client")]
                live_bridge,
            ),
            "fork_world" => self.tool_fork_world(args),
            "step_sim" => self.tool_step_sim(args),
            "run_sequence" => self.tool_run_sequence(
                args,
                #[cfg(feature = "client")]
                live_bridge,
            ),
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
        let had_drawer_dirty = self.tuner_drawer.has_dirty();
        let mut committed = self.tuner_drawer.commit_to_source(&self.project_root)?;

        if !had_drawer_dirty && !self.director_focus.dirty_tuners.is_empty() {
            let mut temp_drawer = mycelium_director::TunerDrawer::default();
            for dirty in std::mem::take(&mut self.director_focus.dirty_tuners) {
                let is_tuner = self.world.tuners().get_by_slug(&dirty.target).is_some()
                    || mycelium_api::builtin_tuner_bindings()
                        .iter()
                        .any(|b| b.schema.slug == dirty.target);
                let entity_opt = if is_tuner {
                    None
                } else {
                    self.find_entity_for_tuner_target(&dirty.target)
                };
                if temp_drawer
                    .scrub_field(
                        &mut self.world,
                        &dirty.target,
                        entity_opt,
                        &dirty.field,
                        dirty.value.clone(),
                    )
                    .is_ok()
                {
                    for path in temp_drawer.commit_to_source(&self.project_root)? {
                        if !committed.contains(&path) {
                            committed.push(path);
                        }
                    }
                } else {
                    // Fallback when a test populates a custom `.ron` tuning file slug not registered as a Rust Tuner/Component:
                    // register/replay via surgical `.ron` append/rewrite without clobbering sibling fields.
                    let path = commit_unregistered_ron_field(
                        &self.project_root,
                        &dirty.target,
                        &dirty.field,
                        &dirty.value,
                    )?;
                    if !committed.contains(&path) {
                        committed.push(path);
                    }
                }
            }
        } else {
            self.director_focus.dirty_tuners.clear();
        }

        self.tuner_sync_generation = self.tuner_sync_generation.wrapping_add(1);
        Ok(ToolOutcome::json(&json!({ "committed": committed })))
    }

    fn find_entity_for_tuner_target(&self, comp_slug: &str) -> Option<EntityId> {
        let cid = self.world.components().id_by_slug(comp_slug)?;
        for pin in &self.director_focus.pins {
            if let Some(raw) = pin.entity
                && let Some(eid) = EntityId::from_raw(raw)
                && self.world.entities().is_alive(eid)
            {
                let mut buf = vec![0u8; self.world.components().schema(cid).size];
                if self.world.read_component_raw(eid, cid, &mut buf) {
                    return Some(eid);
                }
            }
        }
        let mut found = None;
        self.world
            .for_each_read_pages(&[cid], &[], &mut |ids, _| {
                if found.is_none() && !ids.is_empty() {
                    found = Some(ids[0]);
                }
            });
        found
    }

    fn tool_query_entities(&self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let is_live = target.is_none() || target == Some("live");
        let world = self.resolve_world(target)?;
        let cs = self.world_manager.chunk_size;

        let numeric_lineage = args
            .get("lineage")
            .and_then(Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .map(LineageId);
        let substr_lineage = args.get("lineage").and_then(Json::as_str);
        let name_query = args.get("name").and_then(Json::as_str);
        let limit = args
            .get("limit")
            .and_then(Json::as_u64)
            .map_or(100, |v| v as usize);

        let near_filter: Option<(WorldPos3d, f32)> =
            if let Some(near_obj) = args.get("near").and_then(Json::as_object) {
                let radius = near_obj
                    .get("radius")
                    .and_then(Json::as_f64)
                    .unwrap_or(5.0)
                    .max(0.0) as f32;
                let center = if let Some(pin_name) = near_obj.get("pin").and_then(Json::as_str) {
                    let pin = self
                        .director_focus
                        .pins
                        .iter()
                        .find(|p| {
                            p.name == pin_name
                                || p.name.trim_start_matches('@')
                                    == pin_name.trim_start_matches('@')
                        })
                        .ok_or_else(|| format!("unknown @pin `{pin_name}` in `near`"))?;
                    WorldPos3d::new(pin.chunk, pin.local_pos)
                } else if near_obj.contains_key("local") || near_obj.contains_key("chunk") {
                    let chunk = parse_json_chunk(near_obj.get("chunk")).unwrap_or(ChunkCoord::ZERO);
                    let local = parse_json_vec3(near_obj.get("local")).unwrap_or(Vec3::ZERO);
                    WorldPos3d::from_chunk_and_local_normalized(chunk, local, cs)
                } else if let Some(pos) = parse_json_vec3(near_obj.get("pos")) {
                    WorldPos3d::from_chunk_and_local_normalized(ChunkCoord::ZERO, pos, cs)
                } else {
                    return Err(
                        "query_entities `near` requires `pin`, `chunk`/`local`, or `pos`".into(),
                    );
                };
                Some((center, radius))
            } else {
                None
            };

        let base_filter = EntityQueryFilter {
            required_components: json_string_vec(args.get("components")),
            without_components: json_string_vec(args.get("without")),
            name: None,
            lineage: numeric_lineage,
            limit: Some(usize::MAX),
        };
        let mut rows = world.query_entities_filtered(&base_filter)?;

        if let Some(q) = name_query {
            let has_exact = rows.iter().any(|r| r.name.as_deref() == Some(q));
            if has_exact {
                rows.retain(|r| r.name.as_deref() == Some(q));
            } else {
                rows.retain(|r| r.name.as_deref().is_some_and(|n| n.contains(q)));
            }
        }

        if let Some(sub) = substr_lineage {
            rows.retain(|r| {
                let info = self.resolve_lineage_info(LineageId(r.lineage));
                serde_json::to_string(&info)
                    .unwrap_or_default()
                    .contains(sub)
            });
        }

        if let Some((center, radius)) = near_filter {
            rows.retain(|r| {
                let Some(eid) = EntityId::from_raw(r.entity) else {
                    return false;
                };
                let ent_pos = if is_live
                    && let Some(cached) = self.world_manager.hierarchy.get(eid)
                {
                    Some(cached.position)
                } else {
                    world
                        .get_component::<WorldTransform3d>(eid)
                        .map(|wt| WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, cs))
                };
                ent_pos.is_some_and(|p| center.delta_to(p, cs).length() <= radius)
            });
        }

        if rows.len() > limit {
            rows.truncate(limit);
        }

        Ok(ToolOutcome::json(&json!({
            "tick": world.tick(),
            "count": rows.len(),
            "entities": rows,
        })))
    }

    fn tool_inspect_entity(&self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let is_live = target.is_none() || target == Some("live");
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
        let cs = self.world_manager.chunk_size;

        let world_pose = if is_live
            && let Some(cached) = self.world_manager.hierarchy.get(eid)
        {
            let global = mycelium_director::compute_global_pos(cached.position, cs);
            json!({
                "chunk": [cached.position.chunk.x, cached.position.chunk.y, cached.position.chunk.z],
                "local_position": [cached.position.local.x, cached.position.local.y, cached.position.local.z],
                "global_pos": global,
                "rotation": [cached.rotation.x, cached.rotation.y, cached.rotation.z, cached.rotation.w],
                "scale": [cached.scale.x, cached.scale.y, cached.scale.z],
            })
        } else if let Some(mut wt) = world.get_component::<WorldTransform3d>(eid) {
            wt.normalize(cs);
            let pos = WorldPos3d::new(wt.chunk, wt.local_position);
            let global = mycelium_director::compute_global_pos(pos, cs);
            json!({
                "chunk": [wt.chunk.x, wt.chunk.y, wt.chunk.z],
                "local_position": [wt.local_position.x, wt.local_position.y, wt.local_position.z],
                "global_pos": global,
                "rotation": [wt.rotation.x, wt.rotation.y, wt.rotation.z, wt.rotation.w],
                "scale": [wt.scale.x, wt.scale.y, wt.scale.z],
            })
        } else {
            Json::Null
        };

        let velocity = world
            .get_component::<Mover3d>(eid)
            .map_or(Json::Null, |mv| {
                json!([mv.velocity.x, mv.velocity.y, mv.velocity.z])
            });

        let world_aabb = self
            .compute_entity_world_aabb(world, eid, is_live)
            .map_or(Json::Null, |(min, max)| json!({ "min": min, "max": max }));

        let recent_trace = world.trace().query(
            &TraceFilter {
                entity: Some(eid),
                limit: Some(16),
                ..TraceFilter::default()
            },
            world.arena(),
        );

        if let Some(obj) = inspected.as_object_mut() {
            let lin_id = obj
                .get("lineage")
                .and_then(Json::as_u64)
                .map_or(LineageId::DYNAMIC, |v| LineageId(v as u32));
            let lin_info = self.resolve_lineage_info(lin_id);
            if let Ok(val) = serde_json::to_value(lin_info) {
                obj.insert("lineage_info".into(), val);
            }
            obj.insert("world_pose".into(), world_pose);
            obj.insert("velocity".into(), velocity);
            obj.insert("world_aabb".into(), world_aabb);
            if let Ok(trace_val) = serde_json::to_value(recent_trace) {
                obj.insert("recent_trace".into(), trace_val);
            }
        }
        Ok(ToolOutcome::json(&inspected))
    }

    fn tool_spatial_query(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let is_live = target.is_none() || target == Some("live");

        {
            let target_world = match target {
                None | Some("live") => &self.world,
                Some(fork_id) => self
                    .forks
                    .get(fork_id)
                    .ok_or_else(|| format!("unknown fork `{fork_id}`"))?,
            };
            self.world_manager.physics.sync_from_world(target_world);
            self.world_manager.nav.sync_dynamic_blockers(target_world);
        }

        let res = if let Some(queries) = args.get("queries").and_then(Json::as_array) {
            let mut results = Vec::with_capacity(queries.len());
            for item in queries {
                let q_kind = item
                    .get("kind")
                    .and_then(Json::as_str)
                    .ok_or_else(|| "each batch spatial_query entry requires `kind`".to_string())?;
                let q_params = item.get("params").unwrap_or(item);
                results.push(self.execute_single_spatial_query(q_kind, q_params)?);
            }
            Ok(ToolOutcome::json(&json!({ "results": results })))
        } else {
            let kind = args
                .get("kind")
                .and_then(Json::as_str)
                .ok_or_else(|| "spatial_query requires `kind` or `queries`".to_string())?;
            let params = args
                .get("params")
                .ok_or_else(|| "spatial_query requires `params` object".to_string())?;
            let out = self.execute_single_spatial_query(kind, params)?;
            Ok(ToolOutcome::json(&out))
        };

        if !is_live {
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
        }
        res
    }

    fn execute_single_spatial_query(&self, kind: &str, params: &Json) -> Result<Json, String> {
        let cs = self.world_manager.chunk_size;
        let parse_chunk = |key: &str| -> ChunkCoord {
            parse_json_chunk(params.get(key)).unwrap_or(ChunkCoord::ZERO)
        };
        let parse_vec3 = |key: &str, default: Vec3| -> Vec3 {
            parse_json_vec3(params.get(key)).unwrap_or(default)
        };
        let parse_endpoint = |prefix: &str| -> Option<WorldPos3d> {
            let chunk_key = format!("{prefix}_chunk");
            let local_key = format!("{prefix}_local");
            if params.get(&local_key).is_some() || params.get(&chunk_key).is_some() {
                return Some(WorldPos3d::from_chunk_and_local_normalized(
                    parse_chunk(&chunk_key),
                    parse_vec3(&local_key, Vec3::ZERO),
                    cs,
                ));
            }
            let val = params.get(prefix)?;
            if let Some(pin_name) = val.as_str() {
                let pin = self.director_focus.pins.iter().find(|p| {
                    p.name == pin_name
                        || p.name.trim_start_matches('@') == pin_name.trim_start_matches('@')
                })?;
                return Some(WorldPos3d::new(pin.chunk, pin.local_pos));
            }
            if let Some(v) = parse_json_vec3(Some(val)) {
                return Some(WorldPos3d::from_chunk_and_local_normalized(
                    ChunkCoord::ZERO,
                    v,
                    cs,
                ));
            }
            if let Some(obj) = val.as_object() {
                if let Some(pin_name) = obj.get("pin").and_then(Json::as_str) {
                    let pin = self.director_focus.pins.iter().find(|p| {
                        p.name == pin_name
                            || p.name.trim_start_matches('@') == pin_name.trim_start_matches('@')
                    })?;
                    return Some(WorldPos3d::new(pin.chunk, pin.local_pos));
                }
                let c = parse_json_chunk(obj.get("chunk")).unwrap_or(ChunkCoord::ZERO);
                let l = parse_json_vec3(obj.get("local").or_else(|| obj.get("pos")))
                    .unwrap_or(Vec3::ZERO);
                return Some(WorldPos3d::from_chunk_and_local_normalized(c, l, cs));
            }
            None
        };

        let mask = params
            .get("mask")
            .and_then(Json::as_u64)
            .map_or(u32::MAX, |v| v as u32);

        match kind {
            "raycast3d" => {
                let origin = parse_endpoint("origin").unwrap_or_else(|| {
                    WorldPos3d::from_chunk_and_local_normalized(
                        parse_chunk("origin_chunk"),
                        parse_vec3("origin_local", Vec3::ZERO),
                        cs,
                    )
                });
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
                Ok(json!({ "hit": hit }))
            }
            "line_of_sight" => {
                let from = parse_endpoint("from")
                    .ok_or_else(|| "line_of_sight requires `from` or `from_local`".to_string())?;
                let to = parse_endpoint("to")
                    .ok_or_else(|| "line_of_sight requires `to` or `to_local`".to_string())?;
                let ignore_id = params
                    .get("ignore_entity")
                    .and_then(Json::as_u64)
                    .unwrap_or(0);
                let delta = from.delta_to(to, cs);
                let dist = delta.length();
                if dist <= 1e-5 {
                    return Ok(json!({
                        "clear": true,
                        "distance": 0.0,
                        "blocker": Json::Null,
                    }));
                }
                let dir = delta / dist;
                let raw_hit = if ignore_id != 0 {
                    self.world_manager
                        .pick_ray3d_ignoring(from, dir, dist, mask, ignore_id)
                } else {
                    self.world_manager.pick_ray3d(from, dir, dist, mask)
                };
                let blocker = raw_hit.filter(|h| h.distance < dist - 1e-4).map(|h| {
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
                Ok(json!({
                    "clear": blocker.is_none(),
                    "distance": dist,
                    "blocker": blocker,
                }))
            }
            "cast_sphere3d" | "sweep_capsule" | "cast_capsule" => {
                let origin = parse_endpoint("origin")
                    .or_else(|| parse_endpoint("from"))
                    .unwrap_or_else(|| {
                        WorldPos3d::from_chunk_and_local_normalized(
                            parse_chunk("origin_chunk"),
                            parse_vec3("origin_local", Vec3::ZERO),
                            cs,
                        )
                    });
                let default_radius = if kind == "cast_sphere3d" { 0.5 } else { 0.4 };
                let radius = params
                    .get("radius")
                    .and_then(Json::as_f64)
                    .unwrap_or(default_radius) as f32;
                let (dir, max_dist) = if let Some(to) = parse_endpoint("to") {
                    let delta = origin.delta_to(to, cs);
                    let len = delta.length();
                    (delta.normalize_or(Vec3::NEG_Z), len.max(1e-4))
                } else {
                    (
                        parse_vec3("dir", Vec3::NEG_Z),
                        params
                            .get("max_dist")
                            .and_then(Json::as_f64)
                            .unwrap_or(100.0) as f32,
                    )
                };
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
                Ok(json!({ "hit": hit }))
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
                Ok(json!({ "ground": hit }))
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
                Ok(json!({
                    "count": ids.len(),
                    "collider_ids": ids,
                }))
            }
            "nav_path" => {
                let start = parse_endpoint("start").unwrap_or_else(|| {
                    WorldPos3d::from_chunk_and_local_normalized(
                        parse_chunk("start_chunk"),
                        parse_vec3("start_local", Vec3::ZERO),
                        cs,
                    )
                });
                let goal = parse_endpoint("goal").unwrap_or_else(|| {
                    WorldPos3d::from_chunk_and_local_normalized(
                        parse_chunk("goal_chunk"),
                        parse_vec3("goal_local", Vec3::ZERO),
                        cs,
                    )
                });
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
                Ok(json!({
                    "complete": complete,
                    "waypoints": pts,
                }))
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
        let kind = match args.get("kind") {
            Some(v) if !v.is_null() => Some(
                serde_json::from_value::<TraceKind>(v.clone())
                    .map_err(|e| format!("invalid trace `kind`: {e}"))?,
            ),
            _ => None,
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
            kind,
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
            "set_time_scale" => {
                let raw = args
                    .get("time_scale")
                    .or_else(|| args.get("scale"))
                    .or_else(|| args.get("value"))
                    .and_then(Json::as_f64)
                    .ok_or_else(|| {
                        "set_time_scale requires numeric `time_scale` (`scale` or `value`)"
                            .to_string()
                    })? as f32;
                if !raw.is_finite() {
                    return Err("set_time_scale value must be finite".into());
                }
                self.time_scale = raw.clamp(0.05, 20.0);
                Ok(ToolOutcome::json(&json!({
                    "patched": true,
                    "time_scale": self.time_scale,
                })))
            }
            "spawn" => {
                if let Some(prefab_slug) = args.get("prefab").and_then(Json::as_str) {
                    let cs = self.world_manager.chunk_size;
                    let root_pos = parse_json_vec3(args.get("pos")).map(|p| {
                        let c = parse_json_chunk(args.get("chunk")).unwrap_or(ChunkCoord::ZERO);
                        WorldPos3d::from_chunk_and_local_normalized(c, p, cs)
                    });
                    let is_live = target.is_none() || target == Some("live");
                    let root_eid = if is_live {
                        self.world_manager
                            .prefabs
                            .spawn_prefab_at(
                                prefab_slug,
                                &mut self.world,
                                &mut self.world_manager.lineage,
                                root_pos,
                                None,
                            )
                            .map_err(|e| e.to_string())?
                    } else {
                        let fork_id = target.expect("checked not live");
                        let mut fork_prefabs = self.world_manager.prefabs.clone();
                        let fork_world = self
                            .forks
                            .get_mut(fork_id)
                            .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                        fork_prefabs
                            .spawn_prefab_at(
                                prefab_slug,
                                fork_world,
                                &mut self.world_manager.lineage,
                                root_pos,
                                None,
                            )
                            .map_err(|e| e.to_string())?
                    };
                    if let (Some(comp), Some(fields)) = (
                        args.get("component").and_then(Json::as_str),
                        args.get("fields"),
                    ) {
                        let world = self.resolve_world_mut(target)?;
                        world.patch_component_json(root_eid, comp, fields)?;
                    }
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
                    .unwrap_or(WorldTransform3d::SCHEMA.slug);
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

pub(crate) fn parse_json_vec3(val: Option<&Json>) -> Option<Vec3> {
    let arr = val?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    Some(Vec3::new(
        arr[0].as_f64()? as f32,
        arr[1].as_f64()? as f32,
        arr[2].as_f64()? as f32,
    ))
}

pub(crate) fn parse_json_chunk(val: Option<&Json>) -> Option<ChunkCoord> {
    let arr = val?.as_array()?;
    if arr.len() != 3 {
        return None;
    }
    Some(ChunkCoord::new(
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
    ))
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

/// Surgical `.ron` field update/insert fallback preserving all sibling fields in `world/tuning/<target>.ron`.
fn commit_unregistered_ron_field(
    project_root: &std::path::Path,
    target: &str,
    field: &str,
    value: &Json,
) -> Result<String, String> {
    let tuning_dir = project_root.join("world/tuning");
    std::fs::create_dir_all(&tuning_dir)
        .map_err(|e| format!("creating {}: {e}", tuning_dir.display()))?;
    let file_path = tuning_dir.join(format!("{target}.ron"));
    let formatted_val = format_ron_json_value(value);

    let updated = if file_path.is_file() {
        let existing = std::fs::read_to_string(&file_path)
            .map_err(|e| format!("reading {}: {e}", file_path.display()))?;
        if let Some(rewritten) = replace_top_level_ron_field(&existing, field, &formatted_val) {
            rewritten
        } else if let Some(close_idx) = existing.rfind(')') {
            let before = existing[..close_idx].trim_end();
            let comma = if !before.ends_with('(') && !before.ends_with(',') {
                ","
            } else {
                ""
            };
            format!(
                "{before}{comma}\n    {field}: {formatted_val},\n{}",
                &existing[close_idx..]
            )
        } else {
            format!("(\n    {field}: {formatted_val},\n)\n")
        }
    } else {
        format!("(\n    {field}: {formatted_val},\n)\n")
    };

    std::fs::write(&file_path, updated)
        .map_err(|e| format!("writing {}: {e}", file_path.display()))?;
    Ok(file_path.display().to_string())
}

fn format_ron_json_value(value: &Json) -> String {
    match value {
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                let mut s = if f == 0.0 {
                    "0.0".to_string()
                } else {
                    f.to_string()
                };
                if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                    s.push_str(".0");
                }
                s
            } else {
                n.to_string()
            }
        }
        Json::Array(arr) => {
            let elems: Vec<String> = arr.iter().map(format_ron_json_value).collect();
            format!("({})", elems.join(", "))
        }
        Json::String(s) => serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")),
        other => other.to_string(),
    }
}

fn replace_top_level_ron_field(src: &str, field: &str, formatted_val: &str) -> Option<String> {
    let needle = format!("{field}:");
    let mut search_from = 0usize;
    while let Some(rel_idx) = src[search_from..].find(&needle) {
        let idx = search_from + rel_idx;
        let prev_ok = idx == 0
            || !src.as_bytes()[idx - 1].is_ascii_alphanumeric()
                && src.as_bytes()[idx - 1] != b'_';
        if prev_ok {
            let mut val_start = idx + needle.len();
            let bytes = src.as_bytes();
            while val_start < bytes.len() && bytes[val_start].is_ascii_whitespace() {
                val_start += 1;
            }
            let mut val_end = val_start;
            let mut depth = 0i32;
            let mut in_str = false;
            while val_end < bytes.len() {
                let b = bytes[val_end];
                if in_str {
                    if b == b'\\' {
                        val_end = (val_end + 2).min(bytes.len());
                        continue;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                        }
                        b',' | b'\n' | b'\r' if depth == 0 => break,
                        _ => {}
                    }
                }
                val_end += 1;
            }
            if val_end > val_start {
                let mut out = String::with_capacity(src.len() + formatted_val.len());
                out.push_str(&src[..val_start]);
                out.push_str(formatted_val);
                out.push_str(&src[val_end..]);
                return Some(out);
            }
        }
        search_from = idx + needle.len();
    }
    None
}
