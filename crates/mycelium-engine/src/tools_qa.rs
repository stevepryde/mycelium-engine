//! Phase 3 automated QA and autonomous tactical bot tools: `audit_region` and `run_sequence`
//! (`AGT-8`, `AGT-10`).

use mycelium_api::{Component, Mover3d, WorldHost, WorldPos3d};
use mycelium_ecs::{StepOutcome, World};
use mycelium_protocol::{TacticalStep, TargetRef, ToolOutcome, WatchpointPredicate};
use mycelium_schema::{ChunkCoord, EntityId};
use mycelium_sim::{TacticalCommand, TacticalGoalPos, TacticalStopReason};
use mycelium_world::AuditBounds;
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
use crate::watchpoint::{WatchpointTracker, evaluate_predicate_once};

impl EngineRuntime {
    /// Run deterministic spatial, NavMesh, and lighting QA lints (`AGT-8`).
    pub(crate) fn tool_audit_region(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let cs = self.world_manager.chunk_size;

        let bounds = if let Some(zone_name) = args.get("zone").and_then(Json::as_str) {
            let zone = self
                .director_focus
                .zones
                .iter()
                .find(|z| {
                    z.name == zone_name
                        || z.name.trim_start_matches('@') == zone_name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @zone `{zone_name}`"))?;
            let center = WorldPos3d::new(zone.center_chunk, zone.center_local);
            if zone.cylinder {
                AuditBounds::CylinderVolume {
                    center,
                    radius: zone.half_extents.x.max(zone.half_extents.z),
                    half_height: zone.half_extents.y,
                }
            } else {
                AuditBounds::BoxVolume {
                    center,
                    half_extents: zone.half_extents,
                }
            }
        } else {
            let center_chunk = args
                .get("center_chunk")
                .and_then(Json::as_array)
                .filter(|a| a.len() == 3)
                .map_or_else(
                    || self.primary_anchor_chunk(),
                    |a| {
                        ChunkCoord::new(
                            a[0].as_i64().unwrap_or(0) as i32,
                            a[1].as_i64().unwrap_or(0) as i32,
                            a[2].as_i64().unwrap_or(0) as i32,
                        )
                    },
                );
            let r = args
                .get("radius_chunks")
                .and_then(Json::as_i64)
                .unwrap_or(1)
                .max(0) as i32;
            AuditBounds::ChunkBox {
                min: ChunkCoord::new(center_chunk.x - r, center_chunk.y, center_chunk.z - r),
                max: ChunkCoord::new(center_chunk.x + r, center_chunk.y, center_chunk.z + r),
            }
        };

        let world_ref = match target {
            None | Some("live") => &self.world,
            Some(fork_id) => self
                .forks
                .get(fork_id)
                .ok_or_else(|| format!("unknown fork `{fork_id}`"))?,
        };
        self.world_manager.physics.sync_from_world(world_ref);
        self.world_manager.nav.sync_dynamic_blockers(world_ref);
        self.world_manager.hierarchy.update(world_ref, cs);

        let report = self.world_manager.audit_region(world_ref, &bounds, None);
        let findings: Vec<Json> = report
            .findings
            .iter()
            .map(|f| {
                json!({
                    "kind": f.kind,
                    "severity": f.severity,
                    "entity": f.entity,
                    "secondary_entity": f.secondary_entity,
                    "chunk": [f.chunk.x, f.chunk.y, f.chunk.z],
                    "local_pos": [f.local_pos.x, f.local_pos.y, f.local_pos.z],
                    "metric_metres": f.metric_metres,
                    "message": f.message,
                    "lineage": self.resolve_lineage_info(f.lineage),
                })
            })
            .collect();

        Ok(ToolOutcome::json(&json!({
            "passed": report.passed,
            "entities_checked": report.entities_checked,
            "chunks_checked": report.chunks_checked,
            "nav_islands": report.nav_islands,
            "finding_count": findings.len(),
            "findings": findings,
        })))
    }

    /// Execute a zero-compile 60 Hz closed-loop tactical action sequence (`AGT-10`).
    pub(crate) fn tool_run_sequence(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let target = args.get("target").and_then(Json::as_str);
        let steps_val = args
            .get("steps")
            .ok_or_else(|| "run_sequence requires `steps` array".to_string())?;
        let steps: Vec<TacticalStep> = serde_json::from_value(steps_val.clone())
            .map_err(|e| format!("invalid tactical `steps`: {e}"))?;
        let watchpoints: Vec<WatchpointPredicate> = match args.get("watchpoints") {
            Some(val) if !val.is_null() => serde_json::from_value(val.clone())
                .map_err(|e| format!("invalid watchpoints: {e}"))?,
            _ => Vec::new(),
        };

        let cs = self.world_manager.chunk_size;
        let pins = self.director_focus.pins.clone();
        let is_live = target.is_none() || target == Some("live");

        let default_actor = {
            let w = self.resolve_world(target)?;
            find_default_mover_actor(w)
        };

        let mut total_ticks = 0u64;
        let mut steps_completed = 0usize;

        for (step_idx, step) in steps.iter().enumerate() {
            match step {
                TacticalStep::Assert { predicate } => {
                    let w = self.resolve_world(target)?;
                    if !evaluate_predicate_once(w, predicate) {
                        return Ok(ToolOutcome::json(&json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": format!("assertion failed on {}.{}", predicate.component, predicate.field),
                        })));
                    }
                    steps_completed += 1;
                }
                TacticalStep::WaitUntil {
                    predicate,
                    timeout_ticks,
                } => {
                    let mut matched = false;
                    for _ in 0..(*timeout_ticks).max(1) {
                        let step_res = if is_live {
                            self.step_once()
                        } else {
                            let fork_id = target.expect("checked not live");
                            let fk = self
                                .forks
                                .get_mut(fork_id)
                                .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                            self.sim
                                .step_tick(fk, &self.world_manager, &self.world_manager, true)
                        };
                        total_ticks += 1;
                        if let StepOutcome::Panicked {
                            system_slug,
                            message,
                        } = step_res
                        {
                            return Ok(ToolOutcome::json(&json!({
                                "completed": false,
                                "steps_completed": steps_completed,
                                "ticks_elapsed": total_ticks,
                                "panicked_system": system_slug,
                                "message": message,
                            })));
                        }
                        let w = self.resolve_world(target)?;
                        if evaluate_predicate_once(w, predicate) {
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        return Ok(ToolOutcome::json(&json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": "WaitUntil timed out",
                        })));
                    }
                    steps_completed += 1;
                }
                other => {
                    let cmd = translate_tactical_step(other, default_actor, &pins, cs)?;
                    let report = if is_live {
                        self.world_manager.physics.sync_from_world(&self.world);
                        self.world_manager.nav.sync_dynamic_blockers(&self.world);
                        let mut wp = WatchpointTracker::new(&self.world, watchpoints.clone());
                        self.sim.run_tactical_commands(
                            &mut self.world,
                            &self.world_manager,
                            &self.world_manager,
                            &[cmd],
                            true,
                            |w| wp.check(w).map(|h| h.to_json().to_string()),
                        )
                    } else {
                        let fork_id = target.expect("checked not live");
                        let fk = self
                            .forks
                            .get_mut(fork_id)
                            .ok_or_else(|| format!("unknown fork `{fork_id}`"))?;
                        self.world_manager.physics.sync_from_world(fk);
                        self.world_manager.nav.sync_dynamic_blockers(fk);
                        let mut wp = WatchpointTracker::new(fk, watchpoints.clone());
                        self.sim.run_tactical_commands(
                            fk,
                            &self.world_manager,
                            &self.world_manager,
                            &[cmd],
                            true,
                            |w| wp.check(w).map(|h| h.to_json().to_string()),
                        )
                    };
                    total_ticks += report.ticks_elapsed;
                    if !report.completed {
                        let reason = match report.stop_reason {
                            TacticalStopReason::StepFailed { reason, .. } => reason,
                            TacticalStopReason::HaltedByCallback { detail, .. } => {
                                format!("watchpoint triggered: {detail}")
                            }
                            TacticalStopReason::Panicked {
                                system_slug,
                                message,
                            } => format!("system `{system_slug}` panicked: {message}"),
                            TacticalStopReason::Completed => String::new(),
                        };
                        return Ok(ToolOutcome::json(&json!({
                            "completed": false,
                            "steps_completed": steps_completed,
                            "ticks_elapsed": total_ticks,
                            "failed_step": step_idx,
                            "reason": reason,
                        })));
                    }
                    steps_completed += 1;
                }
            }
        }

        let final_tick = self.resolve_world(target)?.tick();
        Ok(ToolOutcome::json(&json!({
            "completed": true,
            "steps_completed": steps_completed,
            "ticks_elapsed": total_ticks,
            "final_tick": final_tick,
        })))
    }
}

fn find_default_mover_actor(world: &World) -> Option<EntityId> {
    let cid = world.components().id_by_slug(Mover3d::SCHEMA.slug)?;
    let mut found = None;
    world.for_each_read_pages(&[cid], &[], &mut |ids, _| {
        if found.is_none() && !ids.is_empty() {
            found = Some(ids[0]);
        }
    });
    found
}

fn resolve_target_goal(
    target: &TargetRef,
    pins: &[mycelium_protocol::SpatialPin],
    chunk_size: f32,
) -> Result<TacticalGoalPos, String> {
    match target {
        TargetRef::WorldPos { chunk, local } => Ok(TacticalGoalPos::WorldPos(
            WorldPos3d::from_chunk_and_local_normalized(*chunk, *local, chunk_size),
        )),
        TargetRef::Entity { id } => {
            let eid =
                EntityId::from_raw(*id).ok_or_else(|| format!("invalid target EntityId {id}"))?;
            Ok(TacticalGoalPos::Entity(eid))
        }
        TargetRef::Pin { name } => {
            let pin = pins
                .iter()
                .find(|p| {
                    p.name == *name
                        || p.name.trim_start_matches('@') == name.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown @pin `{name}`"))?;
            Ok(TacticalGoalPos::WorldPos(WorldPos3d::new(
                pin.chunk,
                pin.local_pos,
            )))
        }
    }
}

fn translate_tactical_step(
    step: &TacticalStep,
    default_actor: Option<EntityId>,
    pins: &[mycelium_protocol::SpatialPin],
    chunk_size: f32,
) -> Result<TacticalCommand, String> {
    let require_actor = |explicit: Option<u64>| -> Result<EntityId, String> {
        match explicit {
            Some(raw) => {
                EntityId::from_raw(raw).ok_or_else(|| format!("invalid actor EntityId {raw}"))
            }
            None => default_actor
                .ok_or_else(|| "no actor with `mover3d` found for tactical step".into()),
        }
    };

    match step {
        TacticalStep::Teleport { entity, to } => {
            let actor = require_actor(*entity)?;
            let pos = match resolve_target_goal(to, pins, chunk_size)? {
                TacticalGoalPos::WorldPos(p) => p,
                TacticalGoalPos::Entity(_) => {
                    return Err("Teleport requires a WorldPos or @pin target".into());
                }
            };
            Ok(TacticalCommand::Teleport { actor, to: pos })
        }
        TacticalStep::MoveTo {
            to,
            arrival_radius,
            timeout_ticks,
        } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(to, pins, chunk_size)?;
            Ok(TacticalCommand::MoveTo {
                actor,
                goal,
                arrival_radius: *arrival_radius,
                speed_override: None,
                timeout_ticks: *timeout_ticks,
            })
        }
        TacticalStep::LookAt { target } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(target, pins, chunk_size)?;
            Ok(TacticalCommand::LookAt {
                actor,
                target: goal,
            })
        }
        TacticalStep::HoldAction {
            action,
            ticks,
            value,
        } => Ok(TacticalCommand::HoldAction {
            player: 0,
            action: action.clone(),
            ticks: *ticks,
            value: *value,
        }),
        TacticalStep::TapAction { action } => Ok(TacticalCommand::TapAction {
            player: 0,
            action: action.clone(),
        }),
        TacticalStep::Interact { target } => {
            let actor = require_actor(None)?;
            let goal = resolve_target_goal(target, pins, chunk_size)?;
            Ok(TacticalCommand::Interact {
                player: 0,
                actor,
                target: goal,
                max_reach: 3.5,
            })
        }
        TacticalStep::WaitTicks { ticks } => Ok(TacticalCommand::WaitTicks { ticks: *ticks }),
        TacticalStep::WaitUntil { .. } | TacticalStep::Assert { .. } => {
            Err("WaitUntil/Assert handled inline".into())
        }
    }
}
