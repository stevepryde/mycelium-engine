//! Game-side MCP tool execution (`AGT-3`..`AGT-6`, `AGT-9`, `AGT-11`, `AGT-12`).

use std::path::PathBuf;

use mycelium_api::{ProbeOutcome, SimRole, SystemCtx};
use mycelium_ecs::{EntityQueryFilter, StepOutcome, TraceFilter, World};
use mycelium_protocol::{
    DigestCheckpoint, ReplayTape, TickInputEdge, ToolOutcome, WatchpointPredicate,
};
use mycelium_schema::{EntityFlags, EntityId, LineageId};
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
use crate::watchpoint::WatchpointTracker;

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
                self.presented_tuners = fields.clone();
                Ok(ToolOutcome::json(&json!({
                    "presented_tuners": fields,
                })))
            }
            "commit_tuners" => self.tool_commit_tuners(),
            "query_entities" => self.tool_query_entities(args),
            "inspect_entity" => self.tool_inspect_entity(args),
            "read_trace" => self.tool_read_trace(args),
            "patch_world" => self.tool_patch_world(args),
            "fork_world" => self.tool_fork_world(args),
            "step_sim" => self.tool_step_sim(args),
            "run_probe" => self.tool_run_probe(args),
            "sim_batch" => self.tool_sim_batch(args),
            "save_tape" => self.tool_save_tape(args),
            "replay_tape" => self.tool_replay_tape(args),
            "spatial_query" | "observe_view" | "pick_pixel" | "audit_region" | "capture_clip"
            | "run_sequence" => Ok(ToolOutcome::NotImplemented),
            other => Err(format!("unknown game tool `{other}`")),
        }
    }

    fn resolve_world(&self, target: Option<&str>) -> Result<&World, String> {
        match target {
            None | Some("live") => Ok(&self.world),
            Some(fork_id) => self
                .forks
                .get(fork_id)
                .ok_or_else(|| format!("unknown fork `{fork_id}`")),
        }
    }

    fn resolve_world_mut(&mut self, target: Option<&str>) -> Result<&mut World, String> {
        match target {
            None | Some("live") => Ok(&mut self.world),
            Some(fork_id) => self
                .forks
                .get_mut(fork_id)
                .ok_or_else(|| format!("unknown fork `{fork_id}`")),
        }
    }

    fn tool_commit_tuners(&mut self) -> Result<ToolOutcome, String> {
        let tuning_dir = self.project_root.join("world/tuning");
        std::fs::create_dir_all(&tuning_dir)
            .map_err(|e| format!("creating {}: {e}", tuning_dir.display()))?;
        let mut committed = Vec::new();
        for dirty in std::mem::take(&mut self.director_focus.dirty_tuners) {
            let file_path = tuning_dir.join(format!("{}.ron", dirty.target));
            let text = format!("(\n    {}: {},\n)\n", dirty.field, dirty.value);
            std::fs::write(&file_path, text)
                .map_err(|e| format!("writing {}: {e}", file_path.display()))?;
            committed.push(format!("{}.{}", dirty.target, dirty.field));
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
        let inspected = world
            .inspect_entity_json(eid)
            .ok_or_else(|| format!("entity {raw_id} is not alive"))?;
        Ok(ToolOutcome::json(&inspected))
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
            other => Err(format!("unsupported patch_world op `{other}`")),
        }
    }

    fn tool_fork_world(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let from = args.get("from").and_then(Json::as_str).unwrap_or("live");
        let vtable = self.logic.active_vtable();

        let forked = if from == "live" {
            self.world.fork()
        } else if let Some(ago_str) = from.strip_prefix("rewind:") {
            let ticks_ago: u64 = ago_str
                .parse()
                .map_err(|_| format!("invalid rewind offset `{ago_str}`"))?;
            let target_tick = self.world.tick().saturating_sub(ticks_ago);
            let mut copy = self.world.fork();
            self.rewind
                .reconstruct_tick(&mut copy, target_tick)
                .map_err(|e| e.to_string())?;
            copy
        } else if let Some(clip_name) = from.strip_prefix("clip:") {
            let clip = self
                .director_focus
                .clips
                .iter()
                .find(|c| {
                    c.name == clip_name
                        || c.name.trim_start_matches('@') == clip_name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @clip `{clip_name}`"))?;
            let mut copy = self.world.fork();
            self.rewind
                .reconstruct_tick(&mut copy, clip.start_tick)
                .map_err(|e| e.to_string())?;
            copy
        } else if let Some(seed_str) = from.strip_prefix("fresh_seed:") {
            let seed: u64 = seed_str
                .parse()
                .map_err(|_| format!("invalid seed `{seed_str}`"))?;
            let mut fresh = World::new(seed, self.world.tick_hz(), SimRole::Standalone);
            fresh.set_players(&[0]);
            fresh.trace_mut().set_enabled(true);
            fresh.apply_logic_module(vtable)?;
            fresh
        } else {
            return Err(format!(
                "invalid `from` source `{from}` (expected `live`, `rewind:<n>`, `clip:<name>`, or `fresh_seed:<u64>`)"
            ));
        };

        let fork_id = match args.get("name").and_then(Json::as_str) {
            Some(custom) if !custom.is_empty() => custom.to_string(),
            _ => {
                let id = format!("fork-{}", self.next_fork_id);
                self.next_fork_id += 1;
                id
            }
        };
        let tick = forked.tick();
        let digest = forked.state_digest().to_hex();
        self.forks.insert(fork_id.clone(), forked);

        Ok(ToolOutcome::json(&json!({
            "fork_id": fork_id,
            "tick": tick,
            "blake3_digest": digest,
        })))
    }

    fn tool_step_sim(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let ticks = args
            .get("ticks")
            .and_then(Json::as_u64)
            .unwrap_or(1)
            .clamp(1, 100_000);
        let predicates: Vec<WatchpointPredicate> = match args.get("watchpoints") {
            Some(val) if !val.is_null() => serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid watchpoints: {e}"))?,
            _ => Vec::new(),
        };

        let is_live = target.is_none() || target == Some("live");
        if is_live {
            let mut tracker = WatchpointTracker::new(&self.world, predicates);
            let mut steps_run = 0u64;
            for _ in 0..ticks {
                match self.step_once() {
                    StepOutcome::Ok { .. } => {
                        steps_run += 1;
                        if let Some(hit) = tracker.check(&self.world) {
                            return Ok(ToolOutcome::json(&json!({
                                "status": "watchpoint_triggered",
                                "ticks_run": steps_run,
                                "tick": self.world.tick(),
                                "watchpoint": hit.to_json(),
                                "blake3_digest": self.world.state_digest().to_hex(),
                            })));
                        }
                    }
                    StepOutcome::Panicked {
                        system_slug,
                        message,
                    } => {
                        return Ok(ToolOutcome::json(&json!({
                            "status": "panicked",
                            "ticks_run": steps_run,
                            "tick": self.world.tick(),
                            "system": system_slug,
                            "message": message,
                            "blake3_digest": self.world.state_digest().to_hex(),
                        })));
                    }
                }
            }
            return Ok(ToolOutcome::json(&json!({
                "status": "completed",
                "ticks_run": steps_run,
                "tick": self.world.tick(),
                "blake3_digest": self.world.state_digest().to_hex(),
            })));
        }

        let fork = self.resolve_world_mut(target)?;
        let mut tracker = WatchpointTracker::new(fork, predicates);
        let mut steps_run = 0u64;
        for _ in 0..ticks {
            match fork.step_transactional() {
                StepOutcome::Ok { .. } => {
                    steps_run += 1;
                    if let Some(hit) = tracker.check(fork) {
                        return Ok(ToolOutcome::json(&json!({
                            "status": "watchpoint_triggered",
                            "ticks_run": steps_run,
                            "tick": fork.tick(),
                            "watchpoint": hit.to_json(),
                            "blake3_digest": fork.state_digest().to_hex(),
                        })));
                    }
                }
                StepOutcome::Panicked {
                    system_slug,
                    message,
                } => {
                    return Ok(ToolOutcome::json(&json!({
                        "status": "panicked",
                        "ticks_run": steps_run,
                        "tick": fork.tick(),
                        "system": system_slug,
                        "message": message,
                        "blake3_digest": fork.state_digest().to_hex(),
                    })));
                }
            }
        }

        Ok(ToolOutcome::json(&json!({
            "status": "completed",
            "ticks_run": steps_run,
            "tick": fork.tick(),
            "blake3_digest": fork.state_digest().to_hex(),
        })))
    }

    fn tool_run_probe(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let probe_slug = args
            .get("probe")
            .and_then(Json::as_str)
            .ok_or_else(|| "run_probe requires `probe` slug".to_string())?;
        let max_ticks = args
            .get("max_ticks")
            .and_then(Json::as_u64)
            .unwrap_or(600)
            .clamp(1, 100_000);
        let target = args.get("target").and_then(Json::as_str);

        let vtable = self.logic.active_vtable();
        let probe = vtable
            .probes
            .iter()
            .find(|p| p.slug == probe_slug)
            .copied()
            .ok_or_else(|| format!("unknown probe `{probe_slug}`"))?;

        // Default to running on a fresh CoW fork of `live` unless an explicit fork_id was supplied.
        let outcome = match target {
            Some(fork_id) if fork_id != "live" => {
                let fork = self.resolve_world_mut(Some(fork_id))?;
                execute_probe_on_world(fork, probe.step_bot, max_ticks)
            }
            _ => {
                let mut ephemeral = self.world.fork();
                execute_probe_on_world(&mut ephemeral, probe.step_bot, max_ticks)
            }
        };

        Ok(ToolOutcome::json(
            &serde_json::to_value(&outcome).map_err(|e| e.to_string())?,
        ))
    }

    fn tool_sim_batch(&self, args: &Json) -> Result<ToolOutcome, String> {
        let probe_slug = args
            .get("probe")
            .and_then(Json::as_str)
            .ok_or_else(|| "sim_batch requires `probe` slug".to_string())?;
        let seeds: Vec<u64> = args
            .get("seeds")
            .and_then(Json::as_array)
            .ok_or_else(|| "sim_batch requires `seeds` array".to_string())?
            .iter()
            .filter_map(Json::as_u64)
            .collect();
        if seeds.is_empty() {
            return Err("sim_batch `seeds` must not be empty".into());
        }
        let max_ticks = args
            .get("max_ticks")
            .and_then(Json::as_u64)
            .unwrap_or(1_200)
            .clamp(1, 100_000);

        let vtable = self.logic.active_vtable();
        let probe = vtable
            .probes
            .iter()
            .find(|p| p.slug == probe_slug)
            .copied()
            .ok_or_else(|| format!("unknown probe `{probe_slug}`"))?;
        let tick_hz = self.world.tick_hz();

        let results: Vec<(u64, ProbeOutcome)> =
            run_batch_seeds(vtable, probe.step_bot, tick_hz, &seeds, max_ticks)?;
        let passed_count = results.iter().filter(|(_, r)| r.passed).count();
        let failed_seeds: Vec<u64> = results
            .iter()
            .filter(|(_, r)| !r.passed)
            .map(|(s, _)| *s)
            .collect();
        let runs: Vec<Json> = results
            .into_iter()
            .map(|(seed, out)| {
                json!({
                    "seed": seed,
                    "passed": out.passed,
                    "ticks_run": out.ticks_run,
                    "message": out.message,
                    "metrics": out.metrics,
                })
            })
            .collect();

        Ok(ToolOutcome::json(&json!({
            "probe": probe_slug,
            "total_runs": runs.len(),
            "passed": passed_count,
            "failed_seeds": failed_seeds,
            "runs": runs,
        })))
    }

    fn tool_save_tape(&self, args: &Json) -> Result<ToolOutcome, String> {
        let rel = args
            .get("path")
            .and_then(Json::as_str)
            .ok_or_else(|| "save_tape requires `path`".to_string())?;
        let from = args.get("from").and_then(Json::as_str).unwrap_or("live");
        let world = self.resolve_world(Some(from))?;

        let path = resolve_project_path(&self.project_root, rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }

        let inputs: Vec<TickInputEdge> = self
            .recorded_inputs
            .iter()
            .filter(|e| e.tick <= world.tick())
            .map(|e| TickInputEdge {
                tick: e.tick,
                player: e.player,
                action: e.action.clone(),
                held: e.held,
                value: e.value,
            })
            .collect();

        let tape = ReplayTape {
            name: path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("replay")
                .to_string(),
            world_seed: world.seed(),
            tick_hz: world.tick_hz(),
            start_tick: 0,
            total_ticks: world.tick(),
            inputs,
            checkpoints: vec![DigestCheckpoint {
                tick: world.tick(),
                blake3_hex: world.state_digest().to_hex(),
            }],
        };

        let ron_text = tape.to_ron_pretty()?;
        std::fs::write(&path, ron_text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        Ok(ToolOutcome::json(&json!({
            "saved": path.display().to_string(),
            "total_ticks": tape.total_ticks,
            "checkpoints": tape.checkpoints.len(),
        })))
    }

    fn tool_replay_tape(&self, args: &Json) -> Result<ToolOutcome, String> {
        let rel = args
            .get("path")
            .and_then(Json::as_str)
            .ok_or_else(|| "replay_tape requires `path`".to_string())?;
        let verify_digests = args
            .get("verify_digests")
            .and_then(Json::as_bool)
            .unwrap_or(true);
        let path = resolve_project_path(&self.project_root, rel);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        let tape = ReplayTape::from_ron_str(&text)?;

        let report = replay_tape_with_vtable(&tape, self.logic.active_vtable(), verify_digests)?;
        Ok(ToolOutcome::json(&report))
    }
}

/// Deterministically replay a [`ReplayTape`] against `vtable` in an isolated headless `World` (`AGT-12`).
pub fn replay_tape_with_vtable(
    tape: &ReplayTape,
    vtable: &'static mycelium_api::LogicVTable,
    verify_digests: bool,
) -> Result<Json, String> {
    let mut world = World::new(tape.world_seed, tape.tick_hz.max(1), SimRole::Standalone);
    world.set_players(&[0]);
    world.apply_logic_module(vtable)?;

    let mut input_cursor = 0usize;
    let mut checkpoint_cursor = 0usize;
    let mut verified = 0usize;

    // Check tick-0 checkpoint if present
    while checkpoint_cursor < tape.checkpoints.len()
        && tape.checkpoints[checkpoint_cursor].tick == 0
    {
        if verify_digests {
            let actual = world.state_digest().to_hex();
            let expected = &tape.checkpoints[checkpoint_cursor].blake3_hex;
            if &actual != expected {
                return Err(format!(
                    "tape `{}` digest mismatch at tick 0: expected {expected}, got {actual}",
                    tape.name
                ));
            }
            verified += 1;
        }
        checkpoint_cursor += 1;
    }

    for step_idx in 1..=tape.total_ticks {
        let target_tick = tape.start_tick + step_idx;
        while input_cursor < tape.inputs.len() && tape.inputs[input_cursor].tick <= target_tick {
            let edge = &tape.inputs[input_cursor];
            if edge.tick == target_tick {
                world.set_player_action(edge.player, &edge.action, edge.held, edge.value);
            }
            input_cursor += 1;
        }

        world.step();

        while checkpoint_cursor < tape.checkpoints.len()
            && tape.checkpoints[checkpoint_cursor].tick == world.tick()
        {
            if verify_digests {
                let actual = world.state_digest().to_hex();
                let expected = &tape.checkpoints[checkpoint_cursor].blake3_hex;
                if &actual != expected {
                    return Err(format!(
                        "tape `{}` digest mismatch at tick {}: expected {expected}, got {actual}",
                        tape.name,
                        world.tick()
                    ));
                }
                verified += 1;
            }
            checkpoint_cursor += 1;
        }
    }

    Ok(json!({
        "name": tape.name,
        "ticks_replayed": tape.total_ticks,
        "checkpoints_verified": verified,
        "final_blake3_digest": world.state_digest().to_hex(),
    }))
}

fn execute_probe_on_world(
    world: &mut World,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    max_ticks: u64,
) -> ProbeOutcome {
    for elapsed in 1..=max_ticks {
        match world.step_transactional() {
            StepOutcome::Ok { tick } => {
                let mut ctx = SystemCtx::new(world);
                if let Some(outcome) = step_bot(&mut ctx, tick) {
                    return outcome;
                }
            }
            StepOutcome::Panicked {
                system_slug,
                message,
            } => {
                return ProbeOutcome {
                    passed: false,
                    ticks_run: elapsed,
                    message: format!("system `{system_slug}` panicked: {message}"),
                    metrics: json!({ "panicked_system": system_slug }),
                };
            }
        }
    }
    ProbeOutcome {
        passed: false,
        ticks_run: max_ticks,
        message: format!("probe timed out after {max_ticks} ticks without returning ProbeOutcome"),
        metrics: json!({ "timed_out": true }),
    }
}

fn run_batch_seeds(
    vtable: &'static mycelium_api::LogicVTable,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    tick_hz: u32,
    seeds: &[u64],
    max_ticks: u64,
) -> Result<Vec<(u64, ProbeOutcome)>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut results = Vec::with_capacity(seeds.len());
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(seeds.len());
            for &seed in seeds {
                handles.push(scope.spawn(move || -> Result<(u64, ProbeOutcome), String> {
                    let mut w = World::new(seed, tick_hz, SimRole::Standalone);
                    w.set_players(&[0]);
                    w.apply_logic_module(vtable)?;
                    let out = execute_probe_on_world(&mut w, step_bot, max_ticks);
                    Ok((seed, out))
                }));
            }
            for h in handles {
                let item = h
                    .join()
                    .map_err(|_| "sim_batch worker panicked".to_string())??;
                results.push(item);
            }
            Ok::<(), String>(())
        })?;
        Ok(results)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut results = Vec::with_capacity(seeds.len());
        for &seed in seeds {
            let mut w = World::new(seed, tick_hz, SimRole::Standalone);
            w.set_players(&[0]);
            w.apply_logic_module(vtable)?;
            results.push((seed, execute_probe_on_world(&mut w, step_bot, max_ticks)));
        }
        Ok(results)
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

fn resolve_project_path(root: &std::path::Path, rel: &str) -> PathBuf {
    let p = PathBuf::from(rel);
    if p.is_absolute() { p } else { root.join(p) }
}
