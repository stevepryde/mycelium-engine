//! Fixed-step simulation runner orchestrating pose capture, steering, kinematic movers,
//! and ECS phase execution (`ARCH-4`, `ARCH-5`, `ECS-10`).

use std::time::Duration;

use glam::{Quat, Vec2, Vec3};
use mycelium_api::{NavQueryBackend, SpatialQueryBackend, Transform2d, WorldTransform3d};
use mycelium_ecs::{StepOutcome, World};
use mycelium_schema::{ChunkCoord, EntityId};
use sgl_core::time::FixedClock;

use crate::interpolation::PrevTransformCache;
use crate::movers::{MoverScratch, step_movers_2d, step_movers_3d};
use crate::nav_steering::{NavSteeringCache, step_nav_agents_3d};

/// Result of driving one rendered frame through [`SimRunner::advance_frame`].
#[derive(Clone, Debug, PartialEq)]
pub struct FrameStepOutcome {
    pub steps_run: u32,
    pub alpha: f32,
    pub last_outcome: Option<StepOutcome>,
}

/// Fixed-timestep authoritative/predicted simulation driver (`ARCH-4`, `ARCH-5`, `ECS-10`).
///
/// Owns [`FixedClock`], [`PrevTransformCache`], [`MoverScratch`], and [`NavSteeringCache`]
/// so steady-state simulation ticks allocate zero heap bytes.
#[derive(Clone, Debug)]
pub struct SimRunner {
    pub clock: FixedClock,
    pub prev_transforms: PrevTransformCache,
    pub mover_scratch: MoverScratch,
    pub nav_cache: NavSteeringCache,
}

impl Default for SimRunner {
    fn default() -> Self {
        Self::new(60.0)
    }
}

impl SimRunner {
    /// Construct a simulation runner paced at `tick_hz` (default 60 Hz).
    #[must_use]
    pub fn new(tick_hz: f32) -> Self {
        Self::with_clock(FixedClock::with_hz(tick_hz))
    }

    /// Construct a simulation runner with an explicit [`FixedClock`] policy.
    #[must_use]
    pub fn with_clock(clock: FixedClock) -> Self {
        Self {
            clock,
            prev_transforms: PrevTransformCache::default(),
            mover_scratch: MoverScratch::default(),
            nav_cache: NavSteeringCache::default(),
        }
    }

    /// Pre-allocate runner buffers for up to `entity_capacity` entities to eliminate warmup allocations.
    pub fn reserve(&mut self, entity_capacity: usize, nav_waypoint_capacity: usize) {
        self.prev_transforms.reserve_slots(entity_capacity);
        self.mover_scratch.reserve(entity_capacity, entity_capacity);
        self.nav_cache
            .reserve_slots(entity_capacity, nav_waypoint_capacity);
    }

    /// Execute one deterministic fixed simulation tick:
    /// 1. Capture pre-tick poses (`!EntityFlags::STATIC`) into [`PrevTransformCache`].
    /// 2. Steer `NavAgent3d` desired velocities via `nav`.
    /// 3. Step 3D and 2D kinematic movers via `spatial`, emitting `CollisionEvent3d` records.
    /// 4. Step `world` (`PreSim -> Gameplay -> Physics -> PostSim`), where `Gameplay` and `PostSim`
    ///    systems can read emitted `CollisionEvent3d` records via `ctx.read_events::<CollisionEvent3d>`.
    ///
    /// When `transactional` is `true`, a pre-tick CoW `WorldSnapshot` covers the entire tick and
    /// restores cleanly if any `Gameplay`/`PostSim` system panics.
    pub fn step_tick(
        &mut self,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
        transactional: bool,
    ) -> StepOutcome {
        let pre_tick = transactional.then(|| world.snapshot());

        self.prev_transforms.capture_pre_tick(world);
        if !world.gameplay_paused() {
            step_nav_agents_3d(world, nav, spatial.chunk_size(), &mut self.nav_cache);
            step_movers_3d(world, spatial, &mut self.mover_scratch);
            step_movers_2d(world, spatial, &mut self.mover_scratch);
        }

        if transactional {
            let outcome = world.step_transactional_with_backends(spatial, nav);
            if matches!(outcome, StepOutcome::Panicked { .. })
                && let Some(snap) = pre_tick
            {
                world.restore_snapshot(&snap);
            }
            outcome
        } else {
            world.step_with_backends(spatial, nav);
            StepOutcome::Ok { tick: world.tick() }
        }
    }

    /// Advance the fixed-step accumulator by `elapsed`, running as many fixed ticks as the
    /// [`FixedClock`] permits and computing the presentation `alpha` (`REN-3`).
    pub fn advance_frame(
        &mut self,
        elapsed: Duration,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
        transactional: bool,
    ) -> FrameStepOutcome {
        self.clock.begin_frame(elapsed);
        let mut steps_run = 0u32;
        let mut last_outcome = None;
        while self.clock.step() {
            let outcome = self.step_tick(world, spatial, nav, transactional);
            steps_run += 1;
            let panicked = matches!(outcome, StepOutcome::Panicked { .. });
            last_outcome = Some(outcome);
            if panicked {
                break;
            }
        }
        self.clock.finish();
        FrameStepOutcome {
            steps_run,
            alpha: self.clock.alpha,
            last_outcome,
        }
    }

    #[inline]
    #[must_use]
    pub fn alpha(&self) -> f32 {
        self.clock.alpha
    }

    #[inline]
    #[must_use]
    pub fn interpolated_world_transform3d(
        &self,
        entity: EntityId,
        current: &WorldTransform3d,
        chunk_size: f32,
    ) -> (ChunkCoord, Vec3, Quat, Vec3) {
        self.prev_transforms.interpolated_world_transform3d(
            entity,
            current,
            chunk_size,
            self.clock.alpha,
        )
    }

    #[inline]
    #[must_use]
    pub fn interpolated_transform2d(
        &self,
        entity: EntityId,
        current: &Transform2d,
    ) -> (Vec2, f32, Vec2) {
        self.prev_transforms
            .interpolated_transform2d(entity, current, self.clock.alpha)
    }
}
