//! Forked hyper-time simulation, watchpoints, probes, Monte Carlo `sim_batch`,
//! and deterministic `.tape.ron` replay tools (`AGT-9`, `AGT-11`, `AGT-12`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Mutex;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};

use mycelium_api::{LogicVTable, ProbeOutcome, SimRole, SystemCtx};
use mycelium_ecs::{HostWithBackends, StepOutcome};
use mycelium_protocol::{
    DigestCheckpoint, ReplayTape, TickAimSample, TickInputEdge, ToolOutcome, WatchpointPredicate,
};
use serde_json::{Value as Json, json};

use crate::runtime::{EngineRuntime, RuntimeManifest};
use crate::watchpoint::WatchpointTracker;

impl EngineRuntime {
    pub(crate) fn tool_step_sim(&mut self, args: &Json) -> Result<ToolOutcome, String> {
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
        Ok(ToolOutcome::json(&json!({
            "status": "completed",
            "ticks_run": steps_run,
            "tick": self.world.tick(),
            "blake3_digest": self.world.state_digest().to_hex(),
        })))
    }

    pub(crate) fn tool_run_probe(
        &mut self,
        args: &Json,
        is_fork: bool,
    ) -> Result<ToolOutcome, String> {
        let probe_slug = args
            .get("probe")
            .and_then(Json::as_str)
            .ok_or_else(|| "run_probe requires `probe` slug".to_string())?;
        let max_ticks = args
            .get("max_ticks")
            .and_then(Json::as_u64)
            .unwrap_or(600)
            .clamp(1, 100_000);

        let vtable = self.logic.active_vtable();
        let probe = vtable
            .probes
            .iter()
            .find(|p| p.slug == probe_slug)
            .copied()
            .ok_or_else(|| format!("unknown probe `{probe_slug}`"))?;

        // Running a probe without a named fork is a one-shot operation. Even
        // materialising a missing chunk must happen on the detached copy.
        let mut scratch;
        let rt = if is_fork {
            self
        } else {
            scratch = self.prepare_fork(&Json::Null, false)?()?;
            &mut scratch
        };
        if rt.streaming_enabled && rt.world_manager.resident_chunks().is_empty() {
            rt.flush_deterministic_streaming_anchors();
        }
        let outcome = execute_probe_with_backends(rt, probe.step_bot, max_ticks);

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
                let tape_path = repro_dir.join(format!("{probe_slug}_seed_{}.tape.ron", item.seed));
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

    pub(crate) fn tool_save_tape(&self, args: &Json, is_fork: bool) -> Result<ToolOutcome, String> {
        let rel = args
            .get("path")
            .and_then(Json::as_str)
            .ok_or_else(|| "save_tape requires `path`".to_string())?;
        let from = if is_fork {
            "live"
        } else {
            args.get("from").and_then(Json::as_str).unwrap_or("live")
        };

        if from != "live" {
            let clip_key = from.strip_prefix("clip:").unwrap_or(from);
            let clip = self
                .director_focus
                .clips
                .iter()
                .find(|c| {
                    c.name == clip_key
                        || c.name.trim_start_matches('@') == clip_key.trim_start_matches('@')
                })
                .ok_or_else(|| format!("unknown fork or @clip `{from}`"))?;

            return self.save_clip_tape(clip, rel);
        }
        let tick = self.world.tick();
        self.write_tape(
            rel,
            tick,
            vec![DigestCheckpoint {
                tick,
                blake3_hex: self.world.state_digest().to_hex(),
            }],
        )
    }

    pub(crate) fn save_clip_tape(
        &self,
        clip: &mycelium_protocol::RewindClipBookmark,
        rel_path: &str,
    ) -> Result<ToolOutcome, String> {
        let start_t = clip.start_tick.min(clip.end_tick);
        let end_t = clip.end_tick.max(clip.start_tick);
        let digest = |tick| -> Result<String, String> {
            let (world, _, _) = self.fork_at(tick)?;
            Ok(world.state_digest().to_hex())
        };
        let start_hex = digest(start_t)?;
        let mut cps = vec![DigestCheckpoint {
            tick: start_t,
            blake3_hex: start_hex,
        }];
        if end_t != start_t {
            cps.push(DigestCheckpoint {
                tick: end_t,
                blake3_hex: digest(end_t)?,
            });
        }
        self.write_tape(rel_path, end_t, cps)
    }

    fn write_tape(
        &self,
        rel: &str,
        end_tick: u64,
        checkpoints: Vec<DigestCheckpoint>,
    ) -> Result<ToolOutcome, String> {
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
            world_seed: self.world.seed(),
            tick_hz: self.world.tick_hz(),
            start_tick: 0,
            total_ticks: end_tick,
            inputs,
            aims,
            presentation: self.history.presentation_through(end_tick),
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
    rt.history.skip_recording = true;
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
    rt.history.skip_recording = true;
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

    let mut cursor = crate::history::TapeCursor::default();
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
    for _ in 0..end_tick {
        cursor.step(rt, tape)?;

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
    rt: &mut EngineRuntime,
    step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
    max_ticks: u64,
) -> ProbeOutcome {
    for elapsed in 1..=max_ticks {
        match rt.step_once() {
            StepOutcome::Ok { tick } => {
                rt.world_manager.physics.sync_from_world(&rt.world);
                rt.world_manager.nav.sync_dynamic_blockers(&rt.world);
                let mut host =
                    HostWithBackends::new(&mut rt.world, &rt.world_manager, &rt.world_manager);
                let mut ctx = SystemCtx::new(&mut host);
                if let Some(out) = step_bot(&mut ctx, tick) {
                    return out;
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
    rt.history.skip_recording = true;
    rt.deterministic_sync_streaming = true;
    if rt.streaming_enabled {
        rt.flush_deterministic_streaming_anchors();
    }

    let final_outcome = execute_probe_with_backends(&mut rt, step_bot, max_ticks);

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
            presentation: rt.history.presentation_through(total_ticks),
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
            .map(|n| n.get().saturating_sub(2))
            .unwrap_or(2)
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
