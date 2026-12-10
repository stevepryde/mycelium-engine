//! Forked hyper-time simulation, watchpoints, probes, Monte Carlo `sim_batch`,
//! and deterministic `.tape.ron` replay tools (`AGT-9`, `AGT-11`, `AGT-12`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};

use mycelium_api::{LogicVTable, ProbeOutcome, SimRole, SystemCtx};
use mycelium_ecs::{HostWithBackends, StepOutcome, World};
use mycelium_protocol::{
    DigestCheckpoint, ReplayTape, TickAimSample, TickInputEdge, ToolOutcome, WatchpointPredicate,
};
use mycelium_sim::SimRunner;
use mycelium_world::WorldManager;
use serde_json::{Value as Json, json};

use crate::runtime::{EngineRuntime, RuntimeManifest};
use crate::watchpoint::WatchpointTracker;

impl EngineRuntime {
    pub(crate) fn tool_fork_world(&mut self, args: &Json) -> Result<ToolOutcome, String> {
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
            let cs = self.world_manager.chunk_size;
            let saved_kinematic = self.world_manager.physics.snapshot_kinematic_state();
            let mut fork_sim = SimRunner::new(copy.tick_hz() as f32);
            let wm = &mut self.world_manager;
            let res = self
                .rewind
                .reconstruct_tick_with(&mut copy, target_tick, |w| {
                    wm.physics.sync_from_world(w);
                    wm.nav.sync_dynamic_blockers(w);
                    wm.hierarchy.update(w, cs);
                    let _ = fork_sim.step_tick(w, wm, wm, false);
                })
                .map_err(|e| e.to_string());
            wm.physics.restore_kinematic_state(saved_kinematic);
            wm.physics.sync_from_world(&self.world);
            wm.nav.sync_dynamic_blockers(&self.world);
            wm.hierarchy.update(&self.world, cs);
            res?;
            copy
        } else if let Some(clip_name) = from
            .strip_prefix("clip:")
            .or_else(|| from.starts_with('@').then_some(from))
        {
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
            let cs = self.world_manager.chunk_size;
            let saved_kinematic = self.world_manager.physics.snapshot_kinematic_state();
            let mut fork_sim = SimRunner::new(copy.tick_hz() as f32);
            let wm = &mut self.world_manager;
            let res = self
                .rewind
                .reconstruct_tick_with(&mut copy, clip.start_tick, |w| {
                    wm.physics.sync_from_world(w);
                    wm.nav.sync_dynamic_blockers(w);
                    wm.hierarchy.update(w, cs);
                    let _ = fork_sim.step_tick(w, wm, wm, false);
                })
                .map_err(|e| e.to_string());
            wm.physics.restore_kinematic_state(saved_kinematic);
            wm.physics.sync_from_world(&self.world);
            wm.nav.sync_dynamic_blockers(&self.world);
            wm.hierarchy.update(&self.world, cs);
            res?;
            copy
        } else if let Some(seed_str) = from.strip_prefix("fresh_seed:") {
            let seed: u64 = seed_str
                .parse()
                .map_err(|_| format!("invalid seed `{seed_str}`"))?;
            if self.streaming_enabled && self.world_manager.resident_chunks().is_empty() {
                self.flush_deterministic_streaming_anchors();
            }
            let mut fresh_manifest = self.manifest.clone();
            fresh_manifest.world_seed = seed;
            fresh_manifest.tick_hz = self.world.tick_hz();
            let mut fresh_rt = EngineRuntime::with_manifest_and_bundle_and_virtual(
                vtable,
                SimRole::Standalone,
                self.project_root.clone(),
                fresh_manifest,
                self.bundle_reader.clone(),
                self.virtual_files.clone(),
            )?;
            fresh_rt.deterministic_sync_streaming = true;
            if fresh_rt.streaming_enabled {
                fresh_rt.flush_deterministic_streaming_anchors();
            }
            fresh_rt.world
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

    pub(crate) fn tool_step_sim(&mut self, args: &Json) -> Result<ToolOutcome, String> {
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

        let fork_id = target.ok_or_else(|| "step_sim requires target fork id".to_string())?;
        if self.streaming_enabled && self.world_manager.resident_chunks().is_empty() {
            self.flush_deterministic_streaming_anchors();
        }
        let fork = self
            .forks
            .get_mut(fork_id)
            .ok_or_else(|| format!("unknown fork target `{fork_id}`"))?;
        let mut tracker = WatchpointTracker::new(fork, predicates);
        let mut fork_sim = SimRunner::new(fork.tick_hz() as f32);
        let saved_kinematic = self.world_manager.physics.snapshot_kinematic_state();
        let mut steps_run = 0u64;
        let mut outcome_json: Option<Json> = None;
        for _ in 0..ticks {
            self.world_manager.physics.sync_from_world(fork);
            self.world_manager.nav.sync_dynamic_blockers(fork);
            match fork_sim.step_tick(fork, &self.world_manager, &self.world_manager, true) {
                StepOutcome::Ok { .. } => {
                    steps_run += 1;
                    if let Some(hit) = tracker.check(fork) {
                        outcome_json = Some(json!({
                            "status": "watchpoint_triggered",
                            "ticks_run": steps_run,
                            "tick": fork.tick(),
                            "watchpoint": hit.to_json(),
                            "blake3_digest": fork.state_digest().to_hex(),
                        }));
                        break;
                    }
                }
                StepOutcome::Panicked {
                    system_slug,
                    message,
                } => {
                    outcome_json = Some(json!({
                        "status": "panicked",
                        "ticks_run": steps_run,
                        "tick": fork.tick(),
                        "system": system_slug,
                        "message": message,
                        "blake3_digest": fork.state_digest().to_hex(),
                    }));
                    break;
                }
            }
        }
        let result = outcome_json.unwrap_or_else(|| {
            json!({
                "status": "completed",
                "ticks_run": steps_run,
                "tick": fork.tick(),
                "blake3_digest": fork.state_digest().to_hex(),
            })
        });
        self.world_manager
            .physics
            .restore_kinematic_state(saved_kinematic);
        self.world_manager.physics.sync_from_world(&self.world);
        self.world_manager.nav.sync_dynamic_blockers(&self.world);
        Ok(ToolOutcome::json(&result))
    }

    pub(crate) fn tool_run_probe(&mut self, args: &Json) -> Result<ToolOutcome, String> {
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

        if self.streaming_enabled && self.world_manager.resident_chunks().is_empty() {
            self.flush_deterministic_streaming_anchors();
        }
        let saved_kinematic = self.world_manager.physics.snapshot_kinematic_state();
        let outcome = match target {
            Some(fork_id) if fork_id != "live" => {
                let fork = self
                    .forks
                    .get_mut(fork_id)
                    .ok_or_else(|| format!("unknown fork target `{fork_id}`"))?;
                let mut fork_sim = SimRunner::new(fork.tick_hz() as f32);
                execute_probe_with_backends(
                    fork,
                    &mut fork_sim,
                    &mut self.world_manager,
                    probe.step_bot,
                    max_ticks,
                )
            }
            _ => {
                let mut ephemeral = self.world.fork();
                let mut fork_sim = SimRunner::new(ephemeral.tick_hz() as f32);
                execute_probe_with_backends(
                    &mut ephemeral,
                    &mut fork_sim,
                    &mut self.world_manager,
                    probe.step_bot,
                    max_ticks,
                )
            }
        };
        self.world_manager
            .physics
            .restore_kinematic_state(saved_kinematic);
        self.world_manager.physics.sync_from_world(&self.world);
        self.world_manager.nav.sync_dynamic_blockers(&self.world);

        Ok(ToolOutcome::json(
            &serde_json::to_value(&outcome).map_err(|e| e.to_string())?,
        ))
    }

    pub(crate) fn tool_sim_batch(&self, args: &Json) -> Result<ToolOutcome, String> {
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

        let mut base_manifest = self.manifest.clone();
        base_manifest.tick_hz = self.world.tick_hz().max(1);

        let results = run_batch_seeds_full_runtime(
            vtable,
            probe_slug,
            probe.step_bot,
            &self.project_root,
            &base_manifest,
            self.bundle_reader.as_ref(),
            &self.virtual_files,
            &seeds,
            max_ticks,
        )?;

        let passed_count = results.iter().filter(|r| r.outcome.passed).count();
        let failed_seeds: Vec<u64> = results
            .iter()
            .filter(|r| !r.outcome.passed)
            .map(|r| r.seed)
            .collect();

        let mut repro_tapes = Vec::new();
        let mut runs = Vec::with_capacity(results.len());
        let repro_dir = self.project_root.join(".mycelium/repros");
        if !failed_seeds.is_empty() {
            std::fs::create_dir_all(&repro_dir)
                .map_err(|e| format!("creating {}: {e}", repro_dir.display()))?;
        }

        for item in results {
            let mut repro_path_str: Option<String> = None;
            if !item.outcome.passed
                && let Some(tape) = item.repro_tape
            {
                let tape_path =
                    repro_dir.join(format!("{probe_slug}_seed_{}.tape.ron", item.seed));
                let ron_text = tape.to_ron_pretty()?;
                std::fs::write(&tape_path, ron_text)
                    .map_err(|e| format!("writing {}: {e}", tape_path.display()))?;
                let s = tape_path.display().to_string();
                repro_tapes.push(s.clone());
                repro_path_str = Some(s);
            }
            let mut row = json!({
                "seed": item.seed,
                "passed": item.outcome.passed,
                "ticks_run": item.outcome.ticks_run,
                "message": item.outcome.message,
                "metrics": item.outcome.metrics,
            });
            if let Some(p) = repro_path_str
                && let Some(obj) = row.as_object_mut()
            {
                obj.insert("repro_tape".into(), Json::String(p));
            }
            runs.push(row);
        }

        Ok(ToolOutcome::json(&json!({
            "probe": probe_slug,
            "total_runs": runs.len(),
            "passed": passed_count,
            "failed_seeds": failed_seeds,
            "repro_tapes": repro_tapes,
            "runs": runs,
        })))
    }

    pub(crate) fn tool_save_tape(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let rel = args
            .get("path")
            .and_then(Json::as_str)
            .ok_or_else(|| "save_tape requires `path`".to_string())?;
        let from = args.get("from").and_then(Json::as_str).unwrap_or("live");

        let path = resolve_project_path(&self.project_root, rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }

        let tape_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("replay")
            .trim_end_matches(".tape")
            .to_string();

        let (world_seed, tick_hz, end_tick, checkpoints) = if from == "live" {
            let t = self.world.tick();
            (
                self.world.seed(),
                self.world.tick_hz(),
                t,
                vec![DigestCheckpoint {
                    tick: t,
                    blake3_hex: self.world.state_digest().to_hex(),
                }],
            )
        } else if let Some(fork_world) = self.forks.get(from) {
            let t = fork_world.tick();
            (
                fork_world.seed(),
                fork_world.tick_hz(),
                t,
                vec![DigestCheckpoint {
                    tick: t,
                    blake3_hex: fork_world.state_digest().to_hex(),
                }],
            )
        } else {
            let clip_key = from.strip_prefix("clip:").unwrap_or(from);
            let clip = self
                .director_focus
                .clips
                .iter()
                .find(|c| {
                    c.name == clip_key
                        || c.name.trim_start_matches('@') == clip_key.trim_start_matches('@')
                })
                .cloned()
                .ok_or_else(|| format!("unknown fork or @clip `{from}`"))?;

            let start_t = clip.start_tick.min(clip.end_tick);
            let end_t = clip.end_tick.max(clip.start_tick);
            let cs = self.world_manager.chunk_size;
            let saved_kinematic = self.world_manager.physics.snapshot_kinematic_state();

            let reconstruct_digest = |rt: &mut Self, target_tick: u64| -> Result<String, String> {
                let mut copy = rt.world.fork();
                let mut fork_sim = SimRunner::new(copy.tick_hz() as f32);
                let wm = &mut rt.world_manager;
                rt.rewind
                    .reconstruct_tick_with(&mut copy, target_tick, |w| {
                        wm.physics.sync_from_world(w);
                        wm.nav.sync_dynamic_blockers(w);
                        wm.hierarchy.update(w, cs);
                        let _ = fork_sim.step_tick(w, wm, wm, false);
                    })
                    .map_err(|e| e.to_string())?;
                Ok(copy.state_digest().to_hex())
            };

            let start_res = reconstruct_digest(self, start_t);
            let end_res = if start_t == end_t {
                start_res.clone()
            } else {
                reconstruct_digest(self, end_t)
            };

            self.world_manager
                .physics
                .restore_kinematic_state(saved_kinematic);
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
            self.world_manager.hierarchy.update(&self.world, cs);

            let start_hex = start_res?;
            let end_hex = end_res?;
            let mut cps = vec![DigestCheckpoint {
                tick: start_t,
                blake3_hex: start_hex,
            }];
            if end_t != start_t {
                cps.push(DigestCheckpoint {
                    tick: end_t,
                    blake3_hex: end_hex,
                });
            }
            (self.world.seed(), self.world.tick_hz(), end_t, cps)
        };

        let inputs: Vec<TickInputEdge> = self
            .recorded_inputs
            .iter()
            .filter(|e| e.tick <= end_tick)
            .map(|e| TickInputEdge {
                tick: e.tick,
                player: e.player,
                action: e.action.clone(),
                held: e.held,
                value: e.value,
            })
            .collect();

        let aims: Vec<TickAimSample> = self
            .recorded_aims
            .iter()
            .filter(|a| a.tick <= end_tick)
            .map(|a| TickAimSample {
                tick: a.tick,
                player: a.player,
                yaw: a.yaw,
                pitch: a.pitch,
            })
            .collect();

        let tape = ReplayTape {
            name: tape_name,
            world_seed,
            tick_hz,
            start_tick: 0,
            total_ticks: end_tick,
            inputs,
            aims,
            checkpoints,
        };

        let ron_text = tape.to_ron_pretty()?;
        std::fs::write(&path, ron_text).map_err(|e| format!("writing {}: {e}", path.display()))?;
        Ok(ToolOutcome::json(&json!({
            "saved": path.display().to_string(),
            "total_ticks": tape.total_ticks,
            "checkpoints": tape.checkpoints.len(),
        })))
    }

    pub(crate) fn tool_replay_tape(&self, args: &Json) -> Result<ToolOutcome, String> {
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

        let report = replay_tape_in_project(
            &tape,
            self.logic.active_vtable(),
            &self.project_root,
            verify_digests,
        )?;
        Ok(ToolOutcome::json(&report))
    }
}

/// Deterministically replay a [`ReplayTape`] using a full headless [`EngineRuntime`] rooted at `project_root`
/// (including `ProcGenStage`, `.prefab.ron`, `.region.ron`, `sgl-physics` `Mover3d`, and `NavMesh`, `AGT-12`).
pub fn replay_tape_in_project(
    tape: &ReplayTape,
    vtable: &'static LogicVTable,
    project_root: &Path,
    verify_digests: bool,
) -> Result<Json, String> {
    let bundle_reader = crate::net_bundle::discover_bundle_bytes(project_root)
        .map(|bytes| {
            let reader = mycelium_schema::BundleReader::from_bytes(bytes)?;
            reader.verify_hashes()?;
            Ok::<_, String>(reader)
        })
        .transpose()?;
    let mut manifest = crate::net_bundle::load_manifest_from_disk_or_bundle_reader(
        project_root,
        bundle_reader.as_ref(),
    )?;
    manifest.world_seed = tape.world_seed;
    manifest.tick_hz = tape.tick_hz.max(1);

    let mut rt = EngineRuntime::with_manifest_and_bundle_and_virtual(
        vtable,
        SimRole::Standalone,
        project_root.to_path_buf(),
        manifest,
        bundle_reader,
        BTreeMap::new(),
    )?;
    rt.deterministic_sync_streaming = true;
    if rt.streaming_enabled {
        rt.flush_deterministic_streaming_anchors();
    }
    replay_tape_on_runtime(&mut rt, tape, verify_digests)
}

/// Deterministically replay a [`ReplayTape`] against `vtable` in an isolated in-memory headless [`EngineRuntime`] (`AGT-12`).
pub fn replay_tape_with_vtable(
    tape: &ReplayTape,
    vtable: &'static LogicVTable,
    verify_digests: bool,
) -> Result<Json, String> {
    let manifest = RuntimeManifest {
        world_seed: tape.world_seed,
        tick_hz: tape.tick_hz.max(1),
        ..RuntimeManifest::default()
    };
    let mut rt = EngineRuntime::with_manifest_and_bundle_and_virtual(
        vtable,
        SimRole::Standalone,
        PathBuf::new(),
        manifest,
        None,
        BTreeMap::new(),
    )?;
    rt.deterministic_sync_streaming = true;
    if rt.streaming_enabled {
        rt.flush_deterministic_streaming_anchors();
    }
    replay_tape_on_runtime(&mut rt, tape, verify_digests)
}

fn replay_tape_on_runtime(
    rt: &mut EngineRuntime,
    tape: &ReplayTape,
    verify_digests: bool,
) -> Result<Json, String> {
    let mut sorted_checkpoints = tape.checkpoints.clone();
    sorted_checkpoints.sort_by_key(|c| c.tick);

    let mut input_cursor = 0usize;
    let mut aim_cursor = 0usize;
    let mut checkpoint_cursor = 0usize;
    let mut verified = 0usize;

    while checkpoint_cursor < sorted_checkpoints.len()
        && sorted_checkpoints[checkpoint_cursor].tick == 0
    {
        if verify_digests {
            let actual = rt.world.state_digest().to_hex();
            let expected = &sorted_checkpoints[checkpoint_cursor].blake3_hex;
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

    let end_tick = tape.start_tick + tape.total_ticks;
    for target_tick in 1..=end_tick {
        while input_cursor < tape.inputs.len() && tape.inputs[input_cursor].tick <= target_tick {
            let edge = &tape.inputs[input_cursor];
            if edge.tick == target_tick {
                rt.world
                    .set_player_action(edge.player, &edge.action, edge.held, edge.value);
            }
            input_cursor += 1;
        }
        while aim_cursor < tape.aims.len() && tape.aims[aim_cursor].tick <= target_tick {
            let sample = &tape.aims[aim_cursor];
            if sample.tick == target_tick {
                rt.world
                    .set_player_aim(sample.player, sample.yaw, sample.pitch);
            }
            aim_cursor += 1;
        }

        if let StepOutcome::Panicked {
            system_slug,
            message,
        } = rt.step_once()
        {
            return Err(format!(
                "tape `{}` panicked in system `{system_slug}` at tick {}: {message}",
                tape.name, target_tick
            ));
        }

        while checkpoint_cursor < sorted_checkpoints.len()
            && sorted_checkpoints[checkpoint_cursor].tick == rt.world.tick()
        {
            if verify_digests {
                let actual = rt.world.state_digest().to_hex();
                let expected = &sorted_checkpoints[checkpoint_cursor].blake3_hex;
                if &actual != expected {
                    return Err(format!(
                        "tape `{}` digest mismatch at tick {}: expected {expected}, got {actual}",
                        tape.name,
                        rt.world.tick()
                    ));
                }
                verified += 1;
            }
            checkpoint_cursor += 1;
        }
    }

    Ok(json!({
        "name": tape.name,
        "ticks_replayed": end_tick,
        "checkpoints_verified": verified,
        "final_blake3_digest": rt.world.state_digest().to_hex(),
    }))
}

fn execute_probe_with_backends(
    world: &mut World,
    sim: &mut SimRunner,
    world_manager: &mut WorldManager,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    max_ticks: u64,
) -> ProbeOutcome {
    for elapsed in 1..=max_ticks {
        world_manager.physics.sync_from_world(world);
        world_manager.nav.sync_dynamic_blockers(world);
        match sim.step_tick(world, world_manager, world_manager, true) {
            StepOutcome::Ok { tick } => {
                world_manager.physics.sync_from_world(world);
                world_manager.nav.sync_dynamic_blockers(world);
                let mut host = HostWithBackends::new(world, world_manager, world_manager);
                let mut ctx = SystemCtx::new(&mut host);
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

struct BatchSeedResult {
    seed: u64,
    outcome: ProbeOutcome,
    repro_tape: Option<ReplayTape>,
}

#[allow(clippy::too_many_arguments)]
fn execute_single_batch_seed(
    vtable: &'static LogicVTable,
    probe_slug: &str,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    project_root: &Path,
    base_manifest: &RuntimeManifest,
    bundle_reader: Option<&mycelium_schema::BundleReader>,
    virtual_files: &BTreeMap<String, std::sync::Arc<[u8]>>,
    seed: u64,
    max_ticks: u64,
) -> Result<BatchSeedResult, String> {
    let mut seed_manifest = base_manifest.clone();
    seed_manifest.world_seed = seed;
    let mut rt = EngineRuntime::with_manifest_and_bundle_and_virtual(
        vtable,
        SimRole::Standalone,
        project_root.to_path_buf(),
        seed_manifest,
        bundle_reader.cloned(),
        virtual_files.clone(),
    )?;
    rt.deterministic_sync_streaming = true;
    if rt.streaming_enabled {
        rt.flush_deterministic_streaming_anchors();
    }

    let mut outcome: Option<ProbeOutcome> = None;
    for elapsed in 1..=max_ticks {
        match rt.step_once() {
            StepOutcome::Ok { tick } => {
                rt.world_manager.physics.sync_from_world(&rt.world);
                rt.world_manager.nav.sync_dynamic_blockers(&rt.world);
                let mut host =
                    HostWithBackends::new(&mut rt.world, &rt.world_manager, &rt.world_manager);
                let mut ctx = SystemCtx::new(&mut host);
                if let Some(out) = step_bot(&mut ctx, tick) {
                    outcome = Some(out);
                    break;
                }
            }
            StepOutcome::Panicked {
                system_slug,
                message,
            } => {
                outcome = Some(ProbeOutcome {
                    passed: false,
                    ticks_run: elapsed,
                    message: format!("system `{system_slug}` panicked: {message}"),
                    metrics: json!({ "panicked_system": system_slug }),
                });
                break;
            }
        }
    }

    let final_outcome = outcome.unwrap_or_else(|| ProbeOutcome {
        passed: false,
        ticks_run: max_ticks,
        message: format!("probe timed out after {max_ticks} ticks without returning ProbeOutcome"),
        metrics: json!({ "timed_out": true }),
    });

    let repro_tape = (!final_outcome.passed).then(|| {
        let total_ticks = rt.world.tick();
        let inputs = rt
            .recorded_inputs
            .iter()
            .filter(|e| e.tick <= total_ticks)
            .map(|e| TickInputEdge {
                tick: e.tick,
                player: e.player,
                action: e.action.clone(),
                held: e.held,
                value: e.value,
            })
            .collect();
        let aims = rt
            .recorded_aims
            .iter()
            .filter(|a| a.tick <= total_ticks)
            .map(|a| TickAimSample {
                tick: a.tick,
                player: a.player,
                yaw: a.yaw,
                pitch: a.pitch,
            })
            .collect();
        ReplayTape {
            name: format!("{probe_slug}_seed_{seed}"),
            world_seed: seed,
            tick_hz: rt.world.tick_hz(),
            start_tick: 0,
            total_ticks,
            inputs,
            aims,
            checkpoints: vec![DigestCheckpoint {
                tick: total_ticks,
                blake3_hex: rt.world.state_digest().to_hex(),
            }],
        }
    });

    Ok(BatchSeedResult {
        seed,
        outcome: final_outcome,
        repro_tape,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_batch_seeds_full_runtime(
    vtable: &'static LogicVTable,
    probe_slug: &str,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    project_root: &Path,
    base_manifest: &RuntimeManifest,
    bundle_reader: Option<&mycelium_schema::BundleReader>,
    virtual_files: &BTreeMap<String, std::sync::Arc<[u8]>>,
    seeds: &[u64],
    max_ticks: u64,
) -> Result<Vec<BatchSeedResult>, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let worker_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .max(1)
            .min(seeds.len());
        let next_idx = AtomicUsize::new(0);
        let slots: Mutex<Vec<Option<Result<BatchSeedResult, String>>>> =
            Mutex::new((0..seeds.len()).map(|_| None).collect());

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                handles.push(scope.spawn(|| {
                    loop {
                        let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= seeds.len() {
                            break;
                        }
                        let res = execute_single_batch_seed(
                            vtable,
                            probe_slug,
                            step_bot,
                            project_root,
                            base_manifest,
                            bundle_reader,
                            virtual_files,
                            seeds[idx],
                            max_ticks,
                        );
                        if let Ok(mut guard) = slots.lock() {
                            guard[idx] = Some(res);
                        }
                    }
                }));
            }
            for h in handles {
                h.join()
                    .map_err(|_| "sim_batch worker panicked".to_string())?;
            }
            Ok::<(), String>(())
        })?;

        let collected = slots.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut results = Vec::with_capacity(seeds.len());
        for item in collected {
            results.push(item.ok_or_else(|| "missing sim_batch worker slot".to_string())??);
        }
        Ok(results)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut results = Vec::with_capacity(seeds.len());
        for &seed in seeds {
            results.push(execute_single_batch_seed(
                vtable,
                probe_slug,
                step_bot,
                project_root,
                base_manifest,
                bundle_reader,
                virtual_files,
                seed,
                max_ticks,
            )?);
        }
        Ok(results)
    }
}

pub(crate) fn resolve_project_path(root: &Path, rel: &str) -> PathBuf {
    let p = PathBuf::from(rel);
    if p.is_absolute() { p } else { root.join(p) }
}
