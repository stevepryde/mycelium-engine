//! Director inspection and replay. All reconstruction, spatial queries and simulation
//! run on detached state. Leaving a preview only drops that state.

use std::collections::BTreeMap;

use mycelium_api::SimRole;
use mycelium_ecs::{RewindRing, StepOutcome, World};
use mycelium_protocol::ReplayTape;
use mycelium_schema::input::PresentationInput;
use mycelium_sim::{NavSteeringCache, SimRunner};
use mycelium_world::WorldManager;

use crate::EngineRuntime;

#[derive(Default)]
pub(crate) struct DirectorHistory {
    // The ECS ring owns the matching WorldSnapshots. Keep kinematic velocities,
    // path caches and admitted geometry in sync with the keyframes, including
    // chunk transitions which aren't represented in player input.
    frames: BTreeMap<u64, (WorldManager, NavSteeringCache)>,
    preview: Option<Preview>,
    #[cfg(feature = "render-3d")]
    pub(crate) invalidate_chunks: bool,
    pub(crate) skip_recording: bool,
    pub(crate) presentation: Vec<(u64, PresentationInput)>,
}

enum Preview {
    Recording(Box<Recording>),
    Tape(Box<TapeReview>),
}

struct Recording {
    world: World,
    manager: WorldManager,
    sim: SimRunner,
}

impl DirectorHistory {
    #[cfg(all(feature = "client", feature = "render-3d"))]
    pub(crate) fn manager(&self) -> Option<&WorldManager> {
        self.preview.as_ref().map(|p| p.parts().1)
    }

    pub(crate) fn presentation_through(&self, tick: u64) -> Vec<(u64, PresentationInput)> {
        let end = self.presentation.partition_point(|(t, _)| *t <= tick);
        self.presentation[..end].to_vec()
    }

    pub(crate) fn clear(&mut self) {
        self.close();
        self.frames.clear();
    }

    pub(crate) fn close(&mut self) {
        #[cfg(feature = "render-3d")]
        if matches!(self.preview, Some(Preview::Tape(_))) {
            self.invalidate_chunks = true;
        }
        self.preview = None;
    }
}

impl Preview {
    fn parts(&self) -> (&World, &WorldManager, &SimRunner) {
        match self {
            Self::Recording(r) => (&r.world, &r.manager, &r.sim),
            Self::Tape(review) => {
                let rt = &review.runtime;
                (&rt.world, &rt.world_manager, &rt.sim)
            }
        }
    }
}

fn sync(manager: &mut WorldManager, world: &World) {
    manager.physics.sync_from_world(world);
    manager.nav.sync_dynamic_blockers(world);
    // Physics updates transforms before the simulation increments its tick, so
    // a cached pose can still have the previous tick's dirty-page timestamp.
    manager.hierarchy.invalidate_all();
    manager.hierarchy.update(world, manager.chunk_size);
}

fn replay(
    ring: &RewindRing,
    tick: u64,
    world: &mut World,
    manager: &mut WorldManager,
    sim: &mut SimRunner,
    continuing: bool,
) -> Result<(), String> {
    let mut error = None;
    let mut restored = !continuing;
    let step = |world: &mut World| {
        if error.is_none() {
            if restored {
                // A compact checkpoint omits derived spatial data.
                sync(manager, world);
                restored = false;
            } else {
                manager.physics.sync_from_world(world);
                manager.nav.sync_dynamic_blockers(world);
            }
            if let StepOutcome::Panicked {
                system_slug,
                message,
            } = sim.step_tick(world, manager, manager, true)
            {
                error = Some(format!(
                    "history playback failed in {system_slug}: {message}"
                ));
            }
        }
    };
    if continuing {
        ring.replay_inputs_with(world, tick, step)
    } else {
        ring.reconstruct_tick_with(world, tick, step)
    }
    .map_err(|e| e.to_string())?;
    if let Some(error) = error {
        return Err(error);
    }
    sync(manager, world);
    Ok(())
}

pub(crate) struct AgentSnapshot {
    world: World,
    manager: WorldManager,
    sim: SimRunner,
    replay: Option<(RewindRing, u64)>,
}

impl AgentSnapshot {
    pub(crate) fn materialise(mut self) -> Result<(World, WorldManager, SimRunner), String> {
        if let Some((ring, tick)) = self.replay {
            replay(
                &ring,
                tick,
                &mut self.world,
                &mut self.manager,
                &mut self.sim,
                false,
            )?;
        } else {
            sync(&mut self.manager, &self.world);
        }
        Ok((self.world, self.manager, self.sim))
    }
}

impl EngineRuntime {
    pub(crate) fn reset_history(&mut self) {
        self.history.clear();
        self.rewind.clear();
        self.rewind.record_keyframe(self.world.snapshot());
    }

    pub(crate) fn record_director_keyframe(&mut self) {
        let tick = self.world.tick();
        let interval = self.rewind.keyframe_interval();
        if !tick.is_multiple_of(interval)
            && self
                .history
                .frames
                .last_key_value()
                .is_some_and(|(_, (wm, _))| {
                    wm.residency_generation() == self.world_manager.residency_generation()
                })
        {
            return;
        }
        self.checkpoint_director_edit();
    }

    /// Capture a mutation made outside a recorded simulation tick. A tactical runner
    /// can also advance the world directly, bypassing input recording. Do not offer
    /// targets across that gap; begin a new continuous recording at its final state.
    pub fn checkpoint_director_edit(&mut self) {
        if self.history.skip_recording || self.net_client.is_some() || self.net_server.is_some() {
            return;
        }
        let tick = self.world.tick();
        if self.rewind.latest_tick() != Some(tick) {
            self.history.clear();
            self.rewind.clear();
        }
        self.rewind.record_keyframe(self.world.snapshot());
        let retained_span = (self.rewind.max_keyframes() - 1) as u64;
        self.rewind.trim_before(tick.saturating_sub(retained_span));
        self.history.frames.insert(
            tick,
            (
                self.world_manager.history_snapshot(),
                self.sim.nav_cache.clone(),
            ),
        );
        let first = self.rewind.earliest_tick().unwrap_or(tick);
        while self
            .history
            .frames
            .first_key_value()
            .is_some_and(|(&t, _)| t < first)
        {
            self.history.frames.pop_first();
        }
    }

    pub(crate) fn fork_at(&self, tick: u64) -> Result<(World, WorldManager, SimRunner), String> {
        self.snapshot_for_agent(false, Some(tick))?.materialise()
    }

    /// Take only owned state on the game thread. Spatial rebuilds and any
    /// input replay run wherever the detached world is materialised.
    pub(crate) fn snapshot_for_agent(
        &self,
        director: bool,
        tick: Option<u64>,
    ) -> Result<AgentSnapshot, String> {
        let (world, manager, sim) = if director && let Some(preview) = &self.history.preview {
            preview.parts()
        } else {
            (&self.world, &self.world_manager, &self.sim)
        };
        let (manager, sim, replay) = if let Some(tick) = tick {
            let ring = self.rewind.replay_window(tick).map_err(|e| e.to_string())?;
            let (manager, nav) = self
                .history
                .frames
                .range(..=tick)
                .next_back()
                .map_or((manager, &sim.nav_cache), |(_, (wm, nav))| (wm, nav));
            let mut runner = SimRunner::new(world.tick_hz() as f32);
            runner.nav_cache.clone_from(nav);
            (manager, runner, Some((ring, tick)))
        } else {
            (manager, sim.clone(), None)
        };
        Ok(AgentSnapshot {
            world: world.fork(),
            manager: manager.history_snapshot(),
            sim,
            replay,
        })
    }

    pub(crate) fn viewed_runtime(&self) -> &Self {
        match self.history.preview.as_ref() {
            Some(Preview::Tape(review)) => &review.runtime,
            _ => self,
        }
    }

    /// Select a recorded tick. `None` returns to the unchanged present.
    pub fn inspect_history(&mut self, tick: Option<u64>) -> Result<(), String> {
        let Some(tick) = tick.filter(|&t| t != self.world.tick()) else {
            self.history.close();
            return Ok(());
        };
        if let Some(Preview::Recording(r)) = self.history.preview.as_mut() {
            let Recording {
                world,
                manager,
                sim,
            } = r.as_mut();
            let shown = world.tick();
            if shown == tick {
                return Ok(());
            }
            // During playback, stay on the existing detached copy until the next checkpoint.
            if shown < tick
                && self
                    .rewind
                    .latest_tick()
                    .is_some_and(|latest| tick <= latest)
                && self
                    .history
                    .frames
                    .range((shown + 1)..=tick)
                    .next()
                    .is_none()
            {
                let result = replay(&self.rewind, tick, world, manager, sim, true);
                if result.is_err() {
                    self.history.close();
                }
                return result;
            }
        }
        let (world, manager, sim) = self.fork_at(tick)?;
        self.history.close();
        self.history.preview = Some(Preview::Recording(Box::new(Recording {
            world,
            manager,
            sim,
        })));
        Ok(())
    }

    #[must_use]
    pub fn history_tick(&self) -> Option<u64> {
        self.history.preview.as_ref().map(|p| p.parts().0.tick())
    }

    #[must_use]
    pub fn is_inspecting_history(&self) -> bool {
        self.history.preview.is_some()
    }

    #[must_use]
    pub fn viewed_parts(&self) -> (&World, &WorldManager) {
        if let Some(view) = self.history.preview.as_ref() {
            let (world, manager, _) = view.parts();
            (world, manager)
        } else {
            (&self.world, &self.world_manager)
        }
    }

    #[must_use]
    pub fn viewed_world(&self) -> &World {
        self.viewed_parts().0
    }

    #[must_use]
    pub fn viewed_manager(&self) -> &WorldManager {
        self.viewed_parts().1
    }
}

#[derive(Default)]
pub(crate) struct TapeCursor {
    input: usize,
    aim: usize,
    presentation: usize,
}

impl TapeCursor {
    pub(crate) fn step(&mut self, rt: &mut EngineRuntime, tape: &ReplayTape) -> Result<(), String> {
        let tick = rt.world.tick() + 1;
        while let Some(&(t, sample)) = tape
            .presentation
            .get(self.presentation)
            .filter(|(t, _)| *t <= tick)
        {
            rt.world.set_viewport_size(sample.viewport_size);
            rt.world.set_cursor_position(sample.cursor_position);
            rt.world.set_frame_time_ms(sample.frame_time_ms);
            rt.history.presentation.push((t, sample));
            self.presentation += 1;
        }
        while let Some(edge) = tape.inputs.get(self.input).filter(|e| e.tick <= tick) {
            if edge.tick == tick {
                rt.set_player_action(edge.player, &edge.action, edge.held, edge.value);
            }
            self.input += 1;
        }
        while let Some(sample) = tape.aims.get(self.aim).filter(|s| s.tick <= tick) {
            if sample.tick == tick {
                rt.set_player_aim(sample.player, sample.yaw, sample.pitch);
            }
            self.aim += 1;
        }
        if let StepOutcome::Panicked {
            system_slug,
            message,
        } = rt.step_once()
        {
            return Err(format!(
                "tape `{}` panicked in system `{system_slug}` at tick {tick}: {message}",
                tape.name
            ));
        }
        Ok(())
    }
}

struct TapeReview {
    runtime: EngineRuntime,
    tape: ReplayTape,
    cursor: TapeCursor,
    start: u64,
    end: u64,
    fraction: f64,
}

impl EngineRuntime {
    #[must_use]
    pub fn reviewing_tape(&self) -> bool {
        matches!(self.history.preview.as_ref(), Some(Preview::Tape(_)))
    }

    /// Play saved inputs against current logic and content in a private runtime.
    /// Old digests deliberately aren't enforced, as a fix may change the result.
    pub fn review_tape(&mut self, path: &str, start: u64, end: u64) -> Result<(), String> {
        let path = std::path::Path::new(path);
        let path = path.strip_prefix(&self.project_root).unwrap_or(path);
        if path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("review tape must be a project file".into());
        }
        let path = path.to_str().ok_or("invalid tape path")?;
        let text = self
            .read_project_text(path)
            .ok_or_else(|| format!("cannot read tape {path}"))?;
        let tape = ReplayTape::from_ron_str(&text)?;
        if start > end
            || end > tape.start_tick.saturating_add(tape.total_ticks)
            || tape.tick_hz == 0
        {
            return Err("clip is outside the recorded tape".into());
        }
        let mut manifest = self.manifest.clone();
        manifest.world_seed = tape.world_seed;
        manifest.tick_hz = tape.tick_hz;
        let mut runtime = Self::with_manifest_and_bundle_and_virtual(
            self.logic.active_vtable(),
            SimRole::Standalone,
            self.project_root.clone(),
            manifest,
            self.bundle_reader.clone(),
            self.virtual_files.clone(),
        )?;
        runtime.history.skip_recording = true;
        runtime.deterministic_sync_streaming = true;
        runtime.flush_deterministic_streaming_anchors();
        let mut review = Box::new(TapeReview {
            runtime,
            tape,
            cursor: TapeCursor::default(),
            start,
            end,
            fraction: 0.0,
        });
        review.advance(0.0)?;
        // A freshly generated tape world can reuse the live world's chunk generation
        // numbers even when its seed or authored geometry differs.
        #[cfg(feature = "render-3d")]
        {
            self.history.invalidate_chunks = true;
        }
        self.history.preview = Some(Preview::Tape(review));
        Ok(())
    }

    /// Stop on the final recorded frame. Discarding a review never touches live simulation.
    pub fn advance_review(&mut self, dt: f32) -> Result<(), String> {
        if let Some(Preview::Tape(review)) = self.history.preview.as_mut() {
            review.advance(dt)?;
        }
        Ok(())
    }
}

impl TapeReview {
    fn advance(&mut self, dt: f32) -> Result<(), String> {
        let rt = &mut self.runtime;
        let current = rt.world.tick();
        if current == self.end {
            return Ok(());
        }
        // A clip may start minutes into the original recording. Fast-forward in
        // bounded batches so the user can still leave the review while it loads.
        let steps = if current < self.start {
            (self.start - current).min(64)
        } else {
            self.fraction += f64::from(dt.clamp(0.0, 0.25)) * f64::from(self.tape.tick_hz);
            let steps = (self.fraction.floor() as u64).min(64);
            self.fraction -= steps as f64;
            steps.min(self.end - current)
        };
        for _ in 0..steps {
            self.cursor.step(rt, &self.tape)?;
        }
        if steps != 0 {
            sync(&mut rt.world_manager, &rt.world);
        }
        Ok(())
    }
}
