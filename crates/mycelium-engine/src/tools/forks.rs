//! Temporary agent-owned simulations. Resolve targets before executing any tool.

use crate::runtime::EngineRuntime;
use mycelium_api::SimRole;
use mycelium_ecs::World;
use mycelium_protocol::ToolOutcome;
use mycelium_sim::SimRunner;
use mycelium_world::WorldManager;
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
        self.forks
            .retain(|_, fork| now.saturating_duration_since(fork.last_used) < FORK_IDLE_LIMIT);
    }

    pub(crate) fn fork_runtime(
        &self,
        (world, manager, sim): (World, WorldManager, SimRunner),
    ) -> Self {
        let mut fork = Self::from_prepared_world(
            self.logic.active_vtable(),
            self.project_root.clone(),
            self.manifest.clone(),
            self.bundle_reader.clone(),
            self.virtual_files.clone(),
            self.content_manifest_hash,
            self.streaming_enabled,
            world,
            manager,
            sim,
        );
        fork.history.skip_recording = true;
        let end = fork.world.tick();
        fork.history.presentation = self.history.presentation_through(end);
        fork.recorded_inputs.extend(
            self.recorded_inputs
                .iter()
                .take_while(|e| e.tick <= end)
                .cloned(),
        );
        fork.recorded_aims.extend(
            self.recorded_aims
                .iter()
                .take_while(|e| e.tick <= end)
                .copied(),
        );
        fork
    }

    pub(crate) fn tool_fork_world(&mut self, args: &Json) -> Result<ToolOutcome, String> {
        let from = match args.get("from") {
            None => "live",
            Some(src) => src.as_str().ok_or("fork source must be a string")?,
        };
        let fork_id = match args.get("name") {
            Some(val) => {
                let name = val.as_str().ok_or("fork name must be a string")?;
                if name.trim().is_empty()
                    || name == "live"
                    || name.starts_with('@')
                    || name.starts_with("clip:")
                    || self.forks.contains_key(name)
                {
                    return Err(format!("reserved, empty or duplicate fork name `{name}`"));
                }
                name.to_string()
            }
            None => loop {
                let id = format!("fork-{}", self.next_fork_id);
                self.next_fork_id += 1;
                if !self.forks.contains_key(&id) {
                    break id;
                }
            },
        };
        let fork = if let Some(seed_str) = from.strip_prefix("fresh_seed:") {
            let mut manifest = self.manifest.clone();
            manifest.world_seed = seed_str
                .parse()
                .map_err(|_| format!("invalid seed `{seed_str}`"))?;
            manifest.tick_hz = self.world.tick_hz();
            let mut fresh = Self::with_manifest_and_bundle_and_virtual(
                self.logic.active_vtable(),
                SimRole::Standalone,
                self.project_root.clone(),
                manifest,
                self.bundle_reader.clone(),
                self.virtual_files.clone(),
            )?;
            fresh.history.skip_recording = true;
            fresh.deterministic_sync_streaming = true;
            if fresh.streaming_enabled {
                fresh.flush_deterministic_streaming_anchors();
            }
            fresh
        } else if from == "director" {
            self.viewed_runtime().fork_runtime(self.fork_view())
        } else {
            let tick = if from == "live" {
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
            self.fork_runtime(self.fork_at(tick)?)
        };
        let tick = fork.world.tick();
        let digest = fork.world.state_digest().to_hex();
        self.forks.insert(
            fork_id.clone(),
            AgentFork {
                runtime: Box::new(fork),
                last_used: web_time::Instant::now(),
            },
        );
        Ok(ToolOutcome::json(&json!({
            "fork_id": fork_id,
            "tick": tick,
            "blake3_digest": digest,
            "idle_timeout_seconds": FORK_IDLE_LIMIT.as_secs(),
        })))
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
            if self.forks.contains_key(from) {
                target = from;
            }
        }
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
                None,
                #[cfg(feature = "client")]
                live_bridge,
            );
        }

        // Take ownership through dispatch. A request error or unwind drops the
        // detached runtime instead of putting a half-mutated fork back in use.
        let (id, mut fork) = self
            .forks
            .remove_entry(target)
            .ok_or_else(|| format!("unknown or expired fork `{target}`"))?;
        match tool {
            "dispose_fork" => return Ok(ToolOutcome::json(&json!({"disposed": id}))),
            "query_entities" | "inspect_entity" | "read_trace" | "spatial_query"
            | "patch_world" | "observe_view" | "pick_pixel" | "audit_region" | "capture_clip"
            | "step_sim" | "run_sequence" | "run_probe" | "save_tape" => {}
            _ => return Err(format!("`{tool}` cannot target a fork")),
        }
        fork.runtime.director_focus.clone_from(&self.director_focus);
        let result = fork.runtime.dispatch_tool(
            tool,
            args,
            Some(self),
            #[cfg(feature = "client")]
            None,
        )?;
        fork.last_used = web_time::Instant::now();
        self.forks.insert(id, fork);
        Ok(result)
    }
}
