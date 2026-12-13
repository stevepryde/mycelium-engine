//! Temporary agent-owned simulations. Resolve targets before executing any tool.

use super::Target;
use crate::runtime::EngineRuntime;
use mycelium_api::SimRole;
use mycelium_protocol::{DirectorFocusState, ToolOutcome};
use serde_json::{Value as Json, json};

/// Every fork owns its simulation, spatial indices, input recording and renderer.
/// Dropping the lease releases them together. There is deliberately no merge path.
pub(crate) struct AgentFork {
    runtime: Box<EngineRuntime>,
    last_used: web_time::Instant,
}

const FORK_IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

impl EngineRuntime {
    pub(crate) fn expire_forks(&mut self, now: web_time::Instant) {
        self.forks.retain(|_, fork| !fork.expired(now));
    }

    pub(crate) fn tool_fork_world(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let id = self.fork_name(args)?;
        let fork = AgentFork::new(self.prepare_fork(args, true)?()?);
        let response = fork.description(&id);
        self.forks.insert(id, fork);
        Ok(response)
    }

    pub(crate) fn invalidate_forks(&mut self) {
        self.forks.clear();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pool) = &mut self.workers {
            pool.invalidate();
        }
    }

    fn has_fork(&self, id: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.workers.as_ref().is_some_and(|pool| pool.owns(id)) {
            return true;
        }
        self.forks.contains_key(id)
    }

    pub(super) fn fork_name(&mut self, args: &Json) -> Result<String, String> {
        let fork_id = match args.get("name") {
            Some(val) => {
                let name = val.as_str().ok_or("fork name must be a string")?;
                if name.trim().is_empty()
                    || name == "live"
                    || name.starts_with('@')
                    || name.starts_with("clip:")
                    || self.has_fork(name)
                {
                    return Err(format!("reserved, empty or duplicate fork name `{name}`"));
                }
                name.to_string()
            }
            None => loop {
                let id = format!("fork-{}", self.next_fork_id);
                self.next_fork_id += 1;
                if !self.has_fork(&id) {
                    break id;
                }
            },
        };
        Ok(fork_id)
    }

    /// A plan owns its CoW pages, input interval and game module. No renderer,
    /// live socket or borrowed simulation state crosses a thread boundary.
    pub(crate) fn prepare_fork(
        &self,
        args: &Json,
        record: bool,
    ) -> Result<impl FnOnce() -> Result<Self, String> + use<>, String> {
        let from = match args.get("from") {
            None => "live",
            Some(src) => src.as_str().ok_or("fork source must be a string")?,
        };
        let director = from == "director";
        let src = if director {
            self.viewed_runtime()
        } else {
            self
        };
        let logic = self.logic.snapshot();
        let mut manifest = src.manifest.clone();
        let project = src.project_root.clone();
        let bundle = src.bundle_reader.clone();
        let files = src.virtual_files.clone();
        let hash = src.content_manifest_hash;
        let streaming = src.streaming_enabled;
        let (snapshot, end) = if let Some(seed) = from.strip_prefix("fresh_seed:") {
            manifest.world_seed = seed.parse().map_err(|_| format!("invalid seed `{seed}`"))?;
            manifest.tick_hz = self.world.tick_hz();
            (None, None)
        } else {
            let tick = if director || from == "live" {
                None
            } else if let Some(tick) = from.strip_prefix("tick:") {
                Some(tick.parse().map_err(|_| format!("invalid tick `{tick}`"))?)
            } else if let Some(ago) = from.strip_prefix("rewind:") {
                let ago = ago
                    .parse()
                    .map_err(|_| format!("invalid rewind offset `{ago}`"))?;
                Some(
                    self.world
                        .tick()
                        .checked_sub(ago)
                        .ok_or("rewind before tick zero")?,
                )
            } else if let Some(name) = from
                .strip_prefix("clip:")
                .or_else(|| from.starts_with('@').then_some(from))
            {
                Some(
                    self.director_focus
                        .clips
                        .iter()
                        .find(|c| c.name.trim_start_matches('@') == name.trim_start_matches('@'))
                        .ok_or_else(|| format!("unknown @clip `{name}`"))?
                        .start_tick,
                )
            } else {
                return Err(format!("invalid fork source `{from}`"));
            };
            let end = tick.unwrap_or_else(|| {
                if director {
                    self.viewed_world().tick()
                } else {
                    self.world.tick()
                }
            });
            (Some(self.snapshot_for_agent(director, tick)?), Some(end))
        };
        let recording = end.filter(|_| record).map(|end| {
            let inputs = src.recorded_inputs.partition_point(|e| e.tick <= end);
            let aims = src.recorded_aims.partition_point(|e| e.tick <= end);
            (
                src.history.presentation_through(end),
                src.recorded_inputs[..inputs].to_vec(),
                src.recorded_aims[..aims].to_vec(),
            )
        });
        Ok(move || {
            let mut rt = if let Some(snapshot) = snapshot {
                let (world, manager, sim) = snapshot.materialise()?;
                Self::from_prepared_world(
                    logic.active_vtable(),
                    project,
                    manifest,
                    bundle,
                    files,
                    hash,
                    streaming,
                    world,
                    manager,
                    sim,
                )
            } else {
                let mut fresh = Self::with_manifest_and_bundle_and_virtual(
                    logic.active_vtable(),
                    SimRole::Standalone,
                    project,
                    manifest,
                    bundle,
                    files,
                )?;
                fresh.deterministic_sync_streaming = true;
                fresh.history.skip_recording = true;
                if fresh.streaming_enabled {
                    fresh.flush_deterministic_streaming_anchors();
                }
                fresh
            };
            rt.logic = logic;
            rt.history.skip_recording = true;
            if let Some((presentation, inputs, aims)) = recording {
                rt.history.presentation = presentation;
                rt.recorded_inputs = inputs;
                rt.recorded_aims = aims;
            }
            Ok(rt)
        })
    }

    pub(super) fn resolve_target<'a>(&self, tool: &str, args: &'a Json) -> Result<&'a str, String> {
        let mut target = match args.get("target") {
            Some(val) => val.as_str().ok_or("target must be a fork id or 'live'")?,
            None => "live",
        };
        if tool == "save_tape"
            && let Some(from) = args.get("from")
        {
            let from = from.as_str().ok_or("tape source must be a string")?;
            if args.get("target").is_some() && target != from {
                return Err("conflicting tape source and target".into());
            }
            if self.has_fork(from) {
                target = from;
            }
        }
        Ok(target)
    }

    /// Resolve the target once, before any operation (including loading chunks,
    /// changing pause state or touching physics). No fork borrows a live mutable
    /// backend, network connection, renderer, or tuner drawer.
    pub(super) fn route_tool(
        &mut self,
        tool: &str,
        args: &Json,
        #[cfg(feature = "client")] live_bridge: Option<&mut mycelium_render::RenderBridge>,
    ) -> Result<ToolOutcome, String> {
        self.expire_forks(web_time::Instant::now());
        let target = self.resolve_target(tool, args)?;
        if target == "live" {
            if tool == "dispose_fork" {
                return Err("dispose_fork requires an active fork id".into());
            }
            let preview = self.is_inspecting_history();
            let mutating = matches!(tool, "step_sim" | "run_sequence" | "capture_clip");
            if (preview && matches!(tool, "patch_world" | "commit_tuners" | "present_tuners"))
                || (mutating && (preview || self.director_focus.director_active && self.paused))
            {
                return Err("Director inspection is read-only. Use fork_world and target the temporary fork.".into());
            }
            return self.dispatch_tool(
                tool,
                args,
                Target::Live,
                #[cfg(feature = "client")]
                live_bridge,
            );
        }

        // Take ownership through dispatch. A request error or unwind drops the
        // detached runtime instead of putting a half-mutated fork back in use.
        let (id, fork) = self
            .forks
            .remove_entry(target)
            .ok_or_else(|| format!("unknown or expired fork `{target}`"))?;
        let (fork, result) = fork.run(&id, tool, args, &self.director_focus, Some(self))?;
        if let Some(fork) = fork {
            self.forks.insert(id, fork);
        }
        Ok(result)
    }
}

impl AgentFork {
    pub(super) fn new(runtime: EngineRuntime) -> Self {
        Self {
            runtime: Box::new(runtime),
            last_used: web_time::Instant::now(),
        }
    }

    pub(super) fn description(&self, id: &str) -> ToolOutcome {
        ToolOutcome::json(&json!({
            "fork_id": id, "tick": self.runtime.world.tick(),
            "blake3_digest": self.runtime.world.state_digest().to_hex(),
            "idle_timeout_seconds": FORK_IDLE_LIMIT.as_secs(),
        }))
    }

    pub(super) fn expired(&self, now: web_time::Instant) -> bool {
        now.saturating_duration_since(self.last_used) >= FORK_IDLE_LIMIT
    }

    pub(super) fn run(
        mut self,
        id: &str,
        tool: &str,
        args: &Json,
        focus: &DirectorFocusState,
        baseline: Option<&EngineRuntime>,
    ) -> Result<(Option<Self>, ToolOutcome), String> {
        match tool {
            "dispose_fork" => return Ok((None, ToolOutcome::json(&json!({"disposed": id})))),
            "query_entities" | "inspect_entity" | "read_trace" | "spatial_query"
            | "patch_world" | "observe_view" | "pick_pixel" | "audit_region" | "capture_clip"
            | "step_sim" | "run_sequence" | "run_probe" | "save_tape" => {}
            _ => return Err(format!("`{tool}` cannot target a fork")),
        }
        self.runtime.director_focus.clone_from(focus);
        let result = self.runtime.dispatch_tool(
            tool,
            args,
            Target::Fork { baseline },
            #[cfg(feature = "client")]
            None,
        )?;
        self.last_used = web_time::Instant::now();
        Ok((Some(self), result))
    }
}
