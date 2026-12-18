//! Multi-pool GPU particles with radial-orb/sprite shading, lifetime curves, and multi-burst steps.
use crate::{AssetSource, FloatingOriginTracker, RenderDevice, extract_fx::visit};
use glam::Vec3;
use mycelium_api::{ParticleBlend3d, ParticleBurst3d, ParticlePool3d, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ChunkCoord, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::{
    ParticleBlend, ParticleBurst, ParticlePool, ParticlePoolId, Scene, SceneError, SpriteImageId,
};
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
        && c.fade_in.is_finite()
        && (0.0..=1.0).contains(&c.fade_in)
        && c.fade_out.is_finite()
        && (0.0..=1.0).contains(&c.fade_out)
        && c.size_scale.is_finite()
        && c.size_scale.min_element() >= 0.
        && c.size_jitter.is_finite()
        && (0.0..=1.0).contains(&c.size_jitter)
        && c.brightness_jitter.is_finite()
        && (0.0..=1.0).contains(&c.brightness_jitter)
        && c.soft_distance.is_finite()
        && c.soft_distance >= 0.
        && c.color.is_finite()
        && c.color.min_element() >= 0.
        && c.color.w <= 1.
}

fn to_sgl_pool(
    c: ParticlePool3d,
    bounds: [Vec3; 2],
    image: Option<SpriteImageId>,
) -> ParticlePool {
    ParticlePool {
        capacity: c.capacity,
        bounds,
        lifetime: c.lifetime,
        seed: c.seed,
        gravity: c.gravity,
        drag: c.drag,
        velocity_field: None,
        size: c.size,
        image,
        blend: match ParticleBlend3d::from_u32(c.blend) {
            ParticleBlend3d::Additive => ParticleBlend::Additive,
            ParticleBlend3d::Blended => ParticleBlend::Blended,
        },
        fade_in: c.fade_in,
        fade_out: c.fade_out,
        size_scale: c.size_scale.to_array(),
        size_jitter: c.size_jitter,
        brightness_jitter: c.brightness_jitter,
        color: c.color.to_array(),
        soft_distance: c.soft_distance,
    }
}

struct ActivePool {
    owner: EntityId,
    id: ParticlePoolId,
    config: ParticlePool3d,
    chunk: ChunkCoord,
    local_position: Vec3,
    min: Vec3,
    extent: Vec3,
    image: Option<SpriteImageId>,
    pending: VecDeque<(WorldTransform3d, ParticleBurst3d)>,
    stepped_this_frame: bool,
}

impl ActivePool {
    fn key_matches(&self, c: ParticlePool3d, wt: WorldTransform3d) -> bool {
        self.config == c && self.chunk == wt.chunk && self.local_position == wt.local_position
    }

    fn burst_valid_in_bounds(
        &self,
        origin: &FloatingOriginTracker,
        wt: &WorldTransform3d,
        b: ParticleBurst3d,
    ) -> bool {
        if !b.active
            || b.count == 0
            || !b.velocity.is_finite()
            || !b.spread.is_finite()
            || b.spread < 0.
        {
            return false;
        }
        let position = origin.relative_transform(wt);
        let p = position - self.min;
        p.is_finite() && p.min_element() >= 0. && p.cmple(self.extent).all()
    }
}

#[derive(Default)]
pub(crate) struct Particles {
    pools: Vec<ActivePool>,
    wanted_pools: Vec<(EntityId, ParticlePool3d, WorldTransform3d, Vec3)>,
    sprite_images: FxHashMap<AssetId, SpriteImageId>,
    last_serial: FxHashMap<EntityId, u32>,
    failed_pools: Vec<(EntityId, ParticlePool3d)>,
    burst_scratch: Vec<ParticleBurst>,
}

impl Particles {
    pub fn shift(&mut self, delta: Vec3) {
        for pool in &mut self.pools {
            pool.min -= delta;
        }
    }

    pub fn finish(&mut self) {
        for pool in &mut self.pools {
            pool.stepped_this_frame = false;
        }
    }

    /// Return the active SGL `ParticlePoolId` owned by `entity`, if any.
    #[allow(dead_code)]
    pub fn pool_id_for_entity(&self, entity: EntityId) -> Option<ParticlePoolId> {
        self.pools
            .iter()
            .find(|p| p.owner == entity)
            .map(|p| p.id)
    }

    /// Return the first active SGL `ParticlePoolId`, if any.
    #[allow(dead_code)]
    pub fn first_pool_id(&self) -> Option<ParticlePoolId> {
        self.pools.first().map(|p| p.id)
    }

    /// Emit a single warmup particle inside each idle pool's bounds during `LoadingGate` planning
    /// so SGL compiles the particle compute, cull, and render pipelines before gameplay starts.
    /// Returns `true` if any warmup burst was injected and should be cleared before live rendering.
    pub fn warmup_idle_pool(&self, scene: &mut Scene) -> bool {
        let mut warmed = false;
        for pool in &self.pools {
            if pool.stepped_this_frame || !pool.pending.is_empty() {
                continue;
            }
            let center = pool.min + pool.extent * 0.5;
            if !center.is_finite() {
                continue;
            }
            let burst = ParticleBurst {
                position: center,
                velocity: Vec3::ZERO,
                spread: 0.0,
                count: 1,
            };
            if scene.step_particle_pool(pool.id, 0.01, &[burst]).is_ok() {
                warmed = true;
            }
        }
        warmed
    }

    /// Recreate all active particle pools cleanly after `LoadingGate` warmup so no warmup particle
    /// is ever rendered to the screen.
    pub fn reset_after_warmup(&mut self, scene: &mut Scene) {
        for pool in &mut self.pools {
            let bounds = [pool.min, pool.min + pool.extent];
            let desc = to_sgl_pool(pool.config, bounds, pool.image);
            let _ = scene.remove_particle_pool(pool.id);
            if let Ok(new_id) = scene.add_particle_pool(desc) {
                pool.id = new_id;
                pool.stepped_this_frame = false;
            }
        }
    }

    fn resolve_sprite_image(
        sprite_images: &mut FxHashMap<AssetId, SpriteImageId>,
        scene: &mut Scene,
        gpu: &RenderDevice,
        assets: &mut AssetSource,
        asset: AssetId,
    ) -> Result<Option<SpriteImageId>, SceneError> {
        if asset.is_none() {
            return Ok(None);
        }
        if let Some(&id) = sprite_images.get(&asset) {
            return Ok(Some(id));
        }
        let Ok((image, _, _)) = assets.load_sgl3d_image_with_origin(asset) else {
            return Ok(None);
        };
        let id = scene.add_sprite_image(&gpu.device, &gpu.queue, &image)?;
        sprite_images.insert(asset, id);
        Ok(Some(id))
    }

    fn prune_unused_sprite_images(&mut self, scene: &mut Scene) {
        if self.sprite_images.is_empty() {
            return;
        }
        self.sprite_images.retain(|_, &mut img_id| {
            let in_use = self.pools.iter().any(|p| p.image == Some(img_id));
            if in_use {
                true
            } else {
                !matches!(
                    scene.remove_sprite_image(img_id),
                    Ok(()) | Err(SceneError::UnknownSpriteImage)
                )
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        scene: &mut Scene,
        gpu: &RenderDevice,
        assets: &mut AssetSource,
        dt: f32,
        in_history_preview: bool,
    ) -> Result<(), SceneError> {
        // Never mutate or tear down the live GPU particle simulation while scrubbing Director history.
        if in_history_preview {
            return Ok(());
        }
        if !self.last_serial.is_empty() {
            self.last_serial
                .retain(|id, _| world.entities().is_alive(*id));
        }
        self.wanted_pools.clear();
        visit(world, false, |id, c: ParticlePool3d, wt, _| {
            let center = origin.relative_transform(&wt);
            if valid_pool(c, center) {
                self.wanted_pools.push((id, c, wt, center));
            }
        });
        if self.wanted_pools.len() > 1 {
            self.wanted_pools.sort_unstable_by_key(|p| p.0);
        }

        // Remove pools whose owner disappeared or whose config/position changed.
        let mut removed_any = false;
        let mut idx = self.pools.len();
        while idx > 0 {
            idx -= 1;
            let keep = self
                .wanted_pools
                .iter()
                .any(|&(owner, c, wt, _)| {
                    self.pools[idx].owner == owner && self.pools[idx].key_matches(c, wt)
                });
            if !keep {
                let old = self.pools.remove(idx);
                let _ = scene.remove_particle_pool(old.id);
                removed_any = true;
            }
        }
        if !self.failed_pools.is_empty() {
            self.failed_pools.retain(|(owner, c)| {
                self.wanted_pools
                    .iter()
                    .any(|(w_owner, w_c, _, _)| w_owner == owner && w_c == c)
            });
        }

        // Add newly wanted or recreated pools.
        for &(owner, c, wt, center) in &self.wanted_pools {
            if self.pools.iter().any(|p| p.owner == owner) {
                continue;
            }
            if self.failed_pools.iter().any(|(fo, fc)| *fo == owner && *fc == c) {
                continue;
            }
            let image = Self::resolve_sprite_image(
                &mut self.sprite_images,
                scene,
                gpu,
                assets,
                c.image,
            )?;
            let bounds = [center - c.half_extents, center + c.half_extents];
            match scene.add_particle_pool(to_sgl_pool(c, bounds, image)) {
                Ok(id) => {
                    let mut pending = VecDeque::new();
                    pending.reserve(MAX_BURSTS);
                    self.pools.push(ActivePool {
                        owner,
                        id,
                        config: c,
                        chunk: wt.chunk,
                        local_position: wt.local_position,
                        min: bounds[0],
                        extent: bounds[1] - bounds[0],
                        image,
                        pending,
                        stepped_this_frame: false,
                    });
                }
                Err(SceneError::ParticleCapacity | SceneError::InvalidParticle) => {
                    self.failed_pools.push((owner, c));
                }
                Err(err) => return Err(err),
            }
        }
        if self.pools.len() > 1 {
            self.pools.sort_unstable_by_key(|p| p.owner);
        }
        if removed_any {
            self.prune_unused_sprite_images(scene);
        }

        if self.pools.is_empty() || !dt.is_finite() || dt <= 0. {
            return Ok(());
        }

        // Route new burst serials to the first active pool matching `pool_tag`.
        visit(world, false, |id, b: ParticleBurst3d, t, _| {
            if !b.active
                || b.count == 0
                || self.last_serial.insert(id, b.serial) == Some(b.serial)
            {
                return;
            }
            let Some(pool) = self
                .pools
                .iter_mut()
                .find(|p| p.config.pool_tag == b.pool_tag)
            else {
                return;
            };
            // Validate before queue admission so malformed bursts cannot displace valid queued bursts.
            if !pool.burst_valid_in_bounds(origin, &t, b) {
                return;
            }
            if pool.pending.len() == MAX_BURSTS {
                pool.pending.pop_front();
            }
            pool.pending.push_back((t, b));
        });

        // Step every unstepped pool once with all queued valid bursts for this frame.
        for pool in &mut self.pools {
            if pool.stepped_this_frame {
                continue;
            }
            self.burst_scratch.clear();
            while let Some((wt, b)) = pool.pending.pop_front() {
                if pool.burst_valid_in_bounds(origin, &wt, b) {
                    self.burst_scratch.push(ParticleBurst {
                        position: origin.relative_transform(&wt),
                        velocity: b.velocity,
                        count: b.count,
                        spread: b.spread,
                    });
                }
            }
            scene.step_particle_pool(pool.id, dt, &self.burst_scratch)?;
            pool.stepped_this_frame = true;
        }
        Ok(())
    }
}
