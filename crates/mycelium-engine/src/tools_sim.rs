//! Forked hyper-time simulation, watchpoints, probes, Monte Carlo `sim_batch`,
//! and deterministic `.tape.ron` replay tools (`AGT-9`, `AGT-11`, `AGT-12`).

use std::path::{Path, PathBuf};

use mycelium_api::{ProbeOutcome, SimRole, SystemCtx};
use mycelium_ecs::{HostWithBackends, StepOutcome, World};
use mycelium_protocol::{
    DigestCheckpoint, ReplayTape, TickAimSample, TickInputEdge, ToolOutcome, WatchpointPredicate,
};
use mycelium_sim::SimRunner;
use mycelium_world::WorldManager;
use serde_json::{Value as Json, json};

use crate::runtime::EngineRuntime;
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
            let mut fork_sim = SimRunner::new(copy.tick_hz() as f32);
            let wm = &mut self.world_manager;
            self.rewind
                .reconstruct_tick_with(&mut copy, target_tick, |w| {
                    wm.physics.sync_from_world(w);
                    wm.nav.sync_dynamic_blockers(w);
                    wm.hierarchy.update(w, cs);
                    let _ = fork_sim.step_tick(w, wm, wm, false);
                })
                .map_err(|e| e.to_string())?;
            wm.physics.sync_from_world(&self.world);
            wm.nav.sync_dynamic_blockers(&self.world);
            wm.hierarchy.update(&self.world, cs);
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
            let cs = self.world_manager.chunk_size;
            let mut fork_sim = SimRunner::new(copy.tick_hz() as f32);
            let wm = &mut self.world_manager;
            self.rewind
                .reconstruct_tick_with(&mut copy, clip.start_tick, |w| {
                    wm.physics.sync_from_world(w);
                    wm.nav.sync_dynamic_blockers(w);
                    wm.hierarchy.update(w, cs);
                    let _ = fork_sim.step_tick(w, wm, wm, false);
                })
                .map_err(|e| e.to_string())?;
            wm.physics.sync_from_world(&self.world);
            wm.nav.sync_dynamic_blockers(&self.world);
            wm.hierarchy.update(&self.world, cs);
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

    pub(crate) fn tool_save_tape(&self, args: &Json) -> Result<ToolOutcome, String> {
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

        let aims: Vec<TickAimSample> = self
            .recorded_aims
            .iter()
            .filter(|a| a.tick <= world.tick())
            .map(|a| TickAimSample {
                tick: a.tick,
                player: a.player,
                yaw: a.yaw,
                pitch: a.pitch,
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
            aims,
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
    let mut aim_cursor = 0usize;
    let mut checkpoint_cursor = 0usize;
    let mut verified = 0usize;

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
        while aim_cursor < tape.aims.len() && tape.aims[aim_cursor].tick <= target_tick {
            let sample = &tape.aims[aim_cursor];
            if sample.tick == target_tick {
                world.set_player_aim(sample.player, sample.yaw, sample.pitch);
            }
            aim_cursor += 1;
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

pub(crate) fn resolve_project_path(root: &Path, rel: &str) -> PathBuf {
    let p = PathBuf::from(rel);
    if p.is_absolute() { p } else { root.join(p) }
}
