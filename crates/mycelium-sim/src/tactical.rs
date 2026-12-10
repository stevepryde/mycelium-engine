//! Zero-compile 60 Hz closed-loop tactical action execution on [`SimRunner`] (`AGT-10`).

use glam::{Quat, Vec3};
use mycelium_api::{
    Mover3d, NavAgent3d, NavQueryBackend, SpatialQueryBackend, WorldHost, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::{StepOutcome, World};
use mycelium_schema::EntityId;
use serde::{Deserialize, Serialize};

use crate::runner::SimRunner;

/// Target location for tactical navigation, aiming, and interaction commands (`AGT-10`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum TacticalGoalPos {
    WorldPos(WorldPos3d),
    Entity(EntityId),
}

/// High-level 60 Hz tactical action executed by [`SimRunner::run_tactical_commands`] (`AGT-10`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TacticalCommand {
    Teleport {
        actor: EntityId,
        to: WorldPos3d,
    },
    MoveTo {
        actor: EntityId,
        goal: TacticalGoalPos,
        arrival_radius: f32,
        speed_override: Option<f32>,
        timeout_ticks: u64,
    },
    LookAt {
        actor: EntityId,
        target: TacticalGoalPos,
    },
    HoldAction {
        player: u32,
        action: String,
        ticks: u64,
        value: f32,
    },
    TapAction {
        player: u32,
        action: String,
    },
    Interact {
        player: u32,
        actor: EntityId,
        target: TacticalGoalPos,
        max_reach: f32,
    },
    WaitTicks {
        ticks: u64,
    },
}

/// Termination reason reported by [`SimRunner::run_tactical_commands`] (`AGT-10`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TacticalStopReason {
    Completed,
    StepFailed {
        step_index: usize,
        reason: String,
    },
    HaltedByCallback {
        step_index: usize,
        tick: u64,
        detail: String,
    },
    Panicked {
        system_slug: String,
        message: String,
    },
}

/// Summary of executing a [`TacticalCommand`] sequence (`AGT-10`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TacticalRunReport {
    pub completed: bool,
    pub steps_completed: usize,
    pub ticks_elapsed: u64,
    pub final_tick: u64,
    pub stop_reason: TacticalStopReason,
}

struct TacticalCtx<'a, F> {
    runner: &'a mut SimRunner,
    world: &'a mut World,
    spatial: &'a dyn SpatialQueryBackend,
    nav: &'a dyn NavQueryBackend,
    transactional: bool,
    ticks_elapsed: u64,
    per_tick_hook: F,
}

impl<F: FnMut(&World) -> Option<String>> TacticalCtx<'_, F> {
    fn step_and_check(&mut self, step_index: usize) -> Result<(), TacticalStopReason> {
        let outcome = self
            .runner
            .step_tick(self.world, self.spatial, self.nav, self.transactional);
        self.ticks_elapsed += 1;
        if let StepOutcome::Panicked {
            system_slug,
            message,
        } = outcome
        {
            return Err(TacticalStopReason::Panicked {
                system_slug,
                message,
            });
        }
        if let Some(detail) = (self.per_tick_hook)(self.world) {
            return Err(TacticalStopReason::HaltedByCallback {
                step_index,
                tick: self.world.tick(),
                detail,
            });
        }
        Ok(())
    }

    fn hold_action(
        &mut self,
        step_index: usize,
        player: u32,
        action: &str,
        ticks: u64,
        value: f32,
    ) -> Result<(), TacticalStopReason> {
        if ticks == 0 {
            return Ok(());
        }
        self.world.set_player_action(player, action, true, value);
        for _ in 0..ticks {
            if let Err(err) = self.step_and_check(step_index) {
                self.world.set_player_action(player, action, false, 0.0);
                return Err(err);
            }
        }
        self.world.set_player_action(player, action, false, 0.0);
        Ok(())
    }

    fn move_to(
        &mut self,
        step_index: usize,
        actor: EntityId,
        goal: TacticalGoalPos,
        arrival_radius: f32,
        speed_override: Option<f32>,
        timeout_ticks: u64,
    ) -> Result<(), TacticalStopReason> {
        let chunk_size = self.spatial.chunk_size();
        let wt = require_transform(self.world, actor, step_index)?;
        let mover = self
            .world
            .get_component::<Mover3d>(actor)
            .ok_or_else(|| step_err(step_index, format!("actor {actor} lacks Mover3d")))?;

        let goal_pos = resolve_goal_pos(self.world, goal, chunk_size, step_index)?;
        let arrival_r = arrival_radius.max(0.05);
        let vertical_tol = (mover.half_height + mover.radius)
            .mul_add(2.0, arrival_r)
            .max(2.0);
        let mut agent = self
            .world
            .get_component::<NavAgent3d>(actor)
            .unwrap_or_default();
        let saved_speed = agent.max_speed;

        if within_goal(wt, goal_pos, chunk_size, arrival_r, vertical_tol) {
            agent.has_goal = false;
            agent.reached_goal = true;
            agent.path_blocked = false;
            let _ = self.world.insert_component(actor, agent);
            return Ok(());
        }
        if timeout_ticks == 0 {
            return Err(step_err(step_index, "MoveTo timed out after 0 ticks"));
        }

        agent.goal_chunk = goal_pos.chunk;
        agent.goal_local = goal_pos.local;
        agent.arrival_radius = arrival_r;
        if let Some(speed) = speed_override {
            agent.max_speed = speed.max(0.0);
        }
        agent.has_goal = true;
        agent.reached_goal = false;
        agent.path_blocked = false;
        self.world
            .insert_component(actor, agent)
            .map_err(|r| step_err(step_index, r))?;

        let mut last_goal = goal_pos;
        for _ in 0..timeout_ticks {
            if let TacticalGoalPos::Entity(_) = goal {
                let updated = resolve_goal_pos(self.world, goal, chunk_size, step_index)?;
                if updated != last_goal {
                    last_goal = updated;
                    if let Some(mut cur_nav) = self.world.get_component::<NavAgent3d>(actor) {
                        cur_nav.goal_chunk = updated.chunk;
                        cur_nav.goal_local = updated.local;
                        let _ = self.world.insert_component(actor, cur_nav);
                    }
                }
            }

            self.step_and_check(step_index)?;

            let cur_wt = require_transform(self.world, actor, step_index)?;
            let cur_nav = self
                .world
                .get_component::<NavAgent3d>(actor)
                .ok_or_else(|| step_err(step_index, format!("actor {actor} lost NavAgent3d")))?;

            if cur_nav.path_blocked {
                finish_move_agent(self.world, actor, saved_speed, false);
                return Err(step_err(
                    step_index,
                    format!("navigation path blocked for actor {actor}"),
                ));
            }
            if cur_nav.reached_goal
                || within_goal(cur_wt, last_goal, chunk_size, arrival_r, vertical_tol)
            {
                finish_move_agent(self.world, actor, saved_speed, true);
                return Ok(());
            }
        }

        finish_move_agent(self.world, actor, saved_speed, false);
        Err(step_err(
            step_index,
            format!("MoveTo timed out after {timeout_ticks} ticks"),
        ))
    }
}

impl SimRunner {
    /// Execute `commands` sequentially at fixed simulation rate, checking `per_tick_hook` after each tick (`AGT-10`).
    pub fn run_tactical_commands(
        &mut self,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
        commands: &[TacticalCommand],
        transactional: bool,
        per_tick_hook: impl FnMut(&World) -> Option<String>,
    ) -> TacticalRunReport {
        let mut ctx = TacticalCtx {
            runner: self,
            world,
            spatial,
            nav,
            transactional,
            ticks_elapsed: 0,
            per_tick_hook,
        };
        let mut steps_completed = 0usize;

        for (step_index, cmd) in commands.iter().enumerate() {
            let chunk_size = ctx.spatial.chunk_size();
            let outcome = match cmd {
                TacticalCommand::Teleport { actor, to } => {
                    exec_teleport(ctx.world, chunk_size, step_index, *actor, *to)
                }
                TacticalCommand::MoveTo {
                    actor,
                    goal,
                    arrival_radius,
                    speed_override,
                    timeout_ticks,
                } => ctx.move_to(
                    step_index,
                    *actor,
                    *goal,
                    *arrival_radius,
                    *speed_override,
                    *timeout_ticks,
                ),
                TacticalCommand::LookAt { actor, target } => {
                    exec_look_at(ctx.world, chunk_size, step_index, *actor, *target)
                }
                TacticalCommand::HoldAction {
                    player,
                    action,
                    ticks,
                    value,
                } => ctx.hold_action(step_index, *player, action, *ticks, *value),
                TacticalCommand::TapAction { player, action } => {
                    ctx.hold_action(step_index, *player, action, 1, 1.0)
                }
                TacticalCommand::Interact {
                    player,
                    actor,
                    target,
                    max_reach,
                } => check_interact_reach(
                    ctx.world, chunk_size, step_index, *actor, *target, *max_reach,
                )
                .and_then(|()| ctx.hold_action(step_index, *player, "interact", 1, 1.0)),
                TacticalCommand::WaitTicks { ticks } => {
                    (0..*ticks).try_for_each(|_| ctx.step_and_check(step_index))
                }
            };

            match outcome {
                Ok(()) => steps_completed += 1,
                Err(stop_reason) => {
                    return TacticalRunReport {
                        completed: false,
                        steps_completed,
                        ticks_elapsed: ctx.ticks_elapsed,
                        final_tick: ctx.world.tick(),
                        stop_reason,
                    };
                }
            }
        }

        TacticalRunReport {
            completed: true,
            steps_completed,
            ticks_elapsed: ctx.ticks_elapsed,
            final_tick: ctx.world.tick(),
            stop_reason: TacticalStopReason::Completed,
        }
    }
}

fn step_err(step_index: usize, reason: impl Into<String>) -> TacticalStopReason {
    TacticalStopReason::StepFailed {
        step_index,
        reason: reason.into(),
    }
}

fn check_interact_reach(
    world: &mut World,
    chunk_size: f32,
    step_index: usize,
    actor: EntityId,
    target: TacticalGoalPos,
    max_reach: f32,
) -> Result<(), TacticalStopReason> {
    let wt = require_transform(world, actor, step_index)?;
    let target_pos = resolve_goal_pos(world, target, chunk_size, step_index)?;
    let actor_pos =
        WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, chunk_size);
    let dist = actor_pos.delta_to(target_pos, chunk_size).length();
    if dist > max_reach {
        return Err(step_err(
            step_index,
            format!("target is {dist:.2} m away, exceeding max_reach {max_reach:.2} m"),
        ));
    }
    exec_look_at(world, chunk_size, step_index, actor, target)
}

fn exec_teleport(
    world: &mut World,
    chunk_size: f32,
    step_index: usize,
    actor: EntityId,
    mut to: WorldPos3d,
) -> Result<(), TacticalStopReason> {
    let mut wt = require_transform(world, actor, step_index)?;
    to.normalize(chunk_size);
    wt.chunk = to.chunk;
    wt.local_position = to.local;
    world
        .insert_component(actor, wt)
        .map_err(|r| step_err(step_index, r))?;
    if let Some(mut mv) = world.get_component::<Mover3d>(actor) {
        mv.velocity = Vec3::ZERO;
        let _ = world.insert_component(actor, mv);
    }
    if let Some(mut nav) = world.get_component::<NavAgent3d>(actor) {
        nav.has_goal = false;
        nav.reached_goal = false;
        nav.path_blocked = false;
        let _ = world.insert_component(actor, nav);
    }
    Ok(())
}

fn exec_look_at(
    world: &mut World,
    chunk_size: f32,
    step_index: usize,
    actor: EntityId,
    target: TacticalGoalPos,
) -> Result<(), TacticalStopReason> {
    let mut wt = require_transform(world, actor, step_index)?;
    let target_pos = resolve_goal_pos(world, target, chunk_size, step_index)?;
    let actor_pos =
        WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, chunk_size);
    let delta = actor_pos.delta_to(target_pos, chunk_size);
    let horiz = Vec3::new(delta.x, 0.0, delta.z);
    if horiz.length_squared() > 1e-8 {
        let dir = horiz.normalize();
        let yaw = (-dir.x).atan2(-dir.z);
        let pitch = delta.y.atan2(horiz.length());
        wt.rotation = Quat::from_rotation_y(yaw);
        world
            .insert_component(actor, wt)
            .map_err(|r| step_err(step_index, r))?;
        if let Some(&p) = world.players().first() {
            world.set_player_aim(p, yaw, pitch);
        }
    }
    Ok(())
}

fn require_transform(
    world: &World,
    entity: EntityId,
    step_index: usize,
) -> Result<WorldTransform3d, TacticalStopReason> {
    if !world.is_alive(entity) {
        return Err(step_err(
            step_index,
            format!("entity {entity} is not alive"),
        ));
    }
    world
        .get_component::<WorldTransform3d>(entity)
        .ok_or_else(|| {
            step_err(
                step_index,
                format!("entity {entity} lacks WorldTransform3d"),
            )
        })
}

fn resolve_goal_pos(
    world: &World,
    goal: TacticalGoalPos,
    chunk_size: f32,
    step_index: usize,
) -> Result<WorldPos3d, TacticalStopReason> {
    match goal {
        TacticalGoalPos::WorldPos(mut pos) => {
            pos.normalize(chunk_size);
            Ok(pos)
        }
        TacticalGoalPos::Entity(entity) => {
            let wt = require_transform(world, entity, step_index)?;
            Ok(WorldPos3d::from_chunk_and_local_normalized(
                wt.chunk,
                wt.local_position,
                chunk_size,
            ))
        }
    }
}

fn within_goal(
    wt: WorldTransform3d,
    goal: WorldPos3d,
    chunk_size: f32,
    arrival_r: f32,
    vertical_tol: f32,
) -> bool {
    let cur = WorldPos3d::from_chunk_and_local_normalized(wt.chunk, wt.local_position, chunk_size);
    let delta = cur.delta_to(goal, chunk_size);
    (delta.x * delta.x + delta.z * delta.z) <= arrival_r * arrival_r
        && delta.y.abs() <= vertical_tol
}

fn finish_move_agent(world: &mut World, actor: EntityId, saved_speed: f32, reached: bool) {
    if let Some(mut nav) = world.get_component::<NavAgent3d>(actor) {
        nav.has_goal = false;
        nav.reached_goal = reached;
        nav.max_speed = saved_speed;
        let _ = world.insert_component(actor, nav);
    }
    if let Some(mut mover) = world.get_component::<Mover3d>(actor) {
        mover.velocity.x = 0.0;
        mover.velocity.z = 0.0;
        let _ = world.insert_component(actor, mover);
    }
}
