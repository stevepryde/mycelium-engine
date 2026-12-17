//! One GPU pool, one pending step, and independent serials for burst producers.
use crate::{FloatingOriginTracker, extract_fx::visit};
use glam::Vec3;
use mycelium_api::{ParticleBurst3d, ParticlePool3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::{ParticleBurst, ParticlePool, Scene, SceneError};
use std::collections::VecDeque;

const MAX_BURSTS: usize = 32;

fn valid_pool(c: ParticlePool3d, center: Vec3) -> bool {
    c.active
        && c.capacity > 0
        && center.is_finite()
        && c.half_extents.is_finite()
        && c.half_extents.min_element() > 0.
        && (center - c.half_extents).is_finite()
        && (center + c.half_extents).is_finite()
        && c.lifetime.is_finite()
        && c.lifetime > 0.
        && c.gravity.is_finite()
        && c.drag.is_finite()
        && c.drag >= 0.
        && c.size.is_finite()
        && c.size > 0.
        && c.soft_distance.is_finite()
        && c.soft_distance >= 0.
        && c.color.is_finite()
        && c.color.min_element() >= 0.
        && c.color.w <= 1.
}

#[derive(Default)]
pub(crate) struct Particles {
    // Compare authored coordinates, since subtracting a shift can round differently.
    pool: Option<(EntityId, ParticlePool3d, ChunkCoord, Vec3)>,
    min: Vec3,
    extent: Vec3,
    last_serial: FxHashMap<EntityId, u32>,
    pending: VecDeque<(WorldTransform3d, ParticleBurst3d)>,
    stepped_this_frame: bool,
    failed_pool: Option<(EntityId, ParticlePool3d)>,
}

impl Particles {
    pub fn shift(&mut self, delta: Vec3) {
        self.min -= delta;
    }

    pub fn finish(&mut self) {
        self.stepped_this_frame = false;
    }

    /// Emit a single warmup particle inside the active pool's bounds during `LoadingGate` planning
    /// so SGL compiles the particle compute, cull, and render pipelines before gameplay starts.
    /// Returns `true` if a warmup burst was injected and should be cleared before live rendering.
    pub fn warmup_idle_pool(&self, scene: &mut Scene) -> bool {
        let Some((_, _, _, _)) = self.pool else {
            return false;
        };
        if self.stepped_this_frame || !self.pending.is_empty() {
            return false;
        }
        let center = self.min + self.extent * 0.5;
        if !center.is_finite() {
            return false;
        }
        scene
            .step_particles(
                0.01,
                Some(ParticleBurst {
                    position: center,
                    velocity: Vec3::ZERO,
                    spread: 0.0,
                    count: 1,
                }),
            )
            .is_ok()
    }

    /// Recreate the active particle pool cleanly after `LoadingGate` warmup so no warmup particle
    /// is ever rendered to the screen.
    pub fn reset_after_warmup(&mut self, scene: &mut Scene) {
        let Some((_, c, _, _)) = self.pool else {
            return;
        };
        let bounds = [self.min, self.min + self.extent];
        let _ = scene.set_particle_pool(Some(ParticlePool {
            capacity: c.capacity,
            bounds,
            lifetime: c.lifetime,
            seed: c.seed,
            gravity: c.gravity,
            drag: c.drag,
            velocity_field: None,
            size: c.size,
            color: c.color.to_array(),
            soft_distance: c.soft_distance,
        }));
    }

    fn burst_valid_in_bounds(&self, origin: &FloatingOriginTracker, wt: &WorldTransform3d, b: ParticleBurst3d) -> bool {
        if !b.active || b.count == 0 || !b.velocity.is_finite() || !b.spread.is_finite() || b.spread < 0. {
            return false;
        }
        let position = origin.relative_transform(wt);
        let p = position - self.min;
        p.is_finite() && p.min_element() >= 0. && p.cmple(self.extent).all()
    }

    pub fn sync(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        scene: &mut Scene,
        dt: f32,
        in_history_preview: bool,
    ) -> Result<(), SceneError> {
        // Never mutate or tear down the live GPU particle simulation while scrubbing Director history.
        if in_history_preview {
            return Ok(());
        }
        self.last_serial
            .retain(|id, _| world.entities().is_alive(*id));
        let mut chosen: Option<(EntityId, ParticlePool3d, WorldTransform3d, Vec3)> = None;
        visit(world, false, |id, c: ParticlePool3d, wt, _| {
            let center = origin.relative_transform(&wt);
            if valid_pool(c, center) && chosen.is_none_or(|(old, _, _, _)| id < old) {
                chosen = Some((id, c, wt, center));
            }
        });
        let Some((owner, c, wt, center)) = chosen else {
            if self.pool.is_some() {
                scene.set_particle_pool(None)?;
                self.pool = None;
                self.pending.clear();
                self.stepped_this_frame = false;
            }
            self.failed_pool = None;
            return Ok(());
        };
        let key = (owner, c, wt.chunk, wt.local_position);
        if self.pool != Some(key) {
            if self.failed_pool == Some((owner, c)) {
                return Ok(());
            }
            let bounds = [center - c.half_extents, center + c.half_extents];
            match scene.set_particle_pool(Some(ParticlePool {
                capacity: c.capacity,
                bounds,
                lifetime: c.lifetime,
                seed: c.seed,
                gravity: c.gravity,
                drag: c.drag,
                velocity_field: None,
                size: c.size,
                color: c.color.to_array(),
                soft_distance: c.soft_distance,
            })) {
                Ok(()) => {
                    self.min = bounds[0];
                    self.extent = bounds[1] - bounds[0];
                    self.pool = Some(key);
                    self.failed_pool = None;
                    self.pending.clear();
                    self.pending.reserve(MAX_BURSTS);
                    self.stepped_this_frame = false;
                }
                Err(SceneError::ParticleCapacity | SceneError::InvalidParticle) => {
                    self.failed_pool = Some((owner, c));
                    return Ok(());
                }
                Err(err) => return Err(err),
            }
        }
        if !dt.is_finite() || dt <= 0. {
            return Ok(());
        }
        visit(world, false, |id, b: ParticleBurst3d, t, _| {
            if !b.active || b.count == 0 || self.last_serial.insert(id, b.serial) == Some(b.serial)
            {
                return;
            }
            // Validate before queue admission so malformed bursts cannot displace valid queued bursts.
            if !self.burst_valid_in_bounds(origin, &t, b) {
                return;
            }
            if self.pending.len() == MAX_BURSTS {
                self.pending.pop_front();
            }
            self.pending.push_back((t, b));
        });
        // A retry may contain newer serials, but SGL still owns the previous request.
        if self.stepped_this_frame {
            return Ok(());
        }
        let mut burst = None;
        while let Some((wt, b)) = self.pending.pop_front() {
            if self.burst_valid_in_bounds(origin, &wt, b) {
                burst = Some(ParticleBurst {
                    position: origin.relative_transform(&wt),
                    velocity: b.velocity,
                    count: b.count,
                    spread: b.spread,
                });
                break;
            }
        }
        scene.step_particles(dt, burst)?;
        self.stepped_this_frame = true;
        Ok(())
    }
}
