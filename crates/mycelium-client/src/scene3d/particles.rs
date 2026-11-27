//! Client-side 3D billboard particle simulation rendered through two shared SGL
//! sprite batches (one additive for glowing VFX, one alpha-blended for smoke/dust).

use std::collections::{HashMap, hash_map::Entry};

use sgl_2d::canvas::Gpu;
use sgl_3d::asset::Image;
use sgl_3d::glam::{Vec2, Vec3};
use sgl_3d::sprite::{Sprite, SpriteBatch, SpriteBlend};
use sgl_3d::{Scene, SceneError, SpriteBatchId};
use sgl_core::{SplitMix64, derive_stream_seed};

use super::ParticleEmitter3d;

const MAX_PARTICLES_PER_EMITTER: usize = 512;
const MAX_TOTAL_PARTICLES: usize = 8192;
const MAX_FRAME_DT: f32 = 0.1;
const PARTICLE_SEED_BASE: u64 = 0x5041_5254_4943_4c45; // "PARTICLE"
const PARTICLE_SEED_DOMAIN: u64 = 1;

pub(super) struct ParticleSystem3d {
    additive_batch: SpriteBatchId,
    blended_batch: SpriteBatchId,
    emitters: HashMap<u64, EmitterState>,
    additive_sprites: Vec<Sprite>,
    blended_sprites: Vec<Sprite>,
}

struct EmitterState {
    last_burst: u32,
    was_active: bool,
    accumulator: f32,
    rng: SplitMix64,
    particles: Vec<Particle>,
    visible: bool,
    seen_this_frame: bool,
}

struct Particle {
    position: Vec3,
    velocity: Vec3,
    gravity: Vec3,
    age: f32,
    lifetime: f32,
    size_start: f32,
    size_end: f32,
    color_start: [f32; 4],
    color_end: [f32; 4],
    emissive: f32,
    additive: bool,
}

impl ParticleSystem3d {
    pub(super) fn new(gpu: &Gpu, scene: &mut Scene) -> Result<Self, SceneError> {
        let image = scene.add_sprite_image(&gpu.device, &gpu.queue, &soft_disc_image())?;
        let additive_batch = scene.add_sprite_batch(&SpriteBatch {
            blend: SpriteBlend::Additive,
            ..SpriteBatch::new(image)
        })?;
        let blended_batch = scene.add_sprite_batch(&SpriteBatch {
            blend: SpriteBlend::Blended,
            ..SpriteBatch::new(image)
        })?;
        Ok(Self {
            additive_batch,
            blended_batch,
            emitters: HashMap::new(),
            additive_sprites: Vec::new(),
            blended_sprites: Vec::new(),
        })
    }

    pub(super) fn step(
        &mut self,
        gpu: &Gpu,
        scene: &mut Scene,
        frame_dt: f32,
        emitters: &[ParticleEmitter3d],
    ) -> Result<(), SceneError> {
        let dt = if frame_dt.is_finite() {
            frame_dt.clamp(0.0, MAX_FRAME_DT)
        } else {
            0.0
        };

        // Advance all existing particles and drop expired ones first.
        let mut total_particles = 0usize;
        for state in self.emitters.values_mut() {
            if dt > 0.0 {
                let mut i = 0;
                while i < state.particles.len() {
                    let p = &mut state.particles[i];
                    p.age += dt;
                    if p.age >= p.lifetime {
                        state.particles.swap_remove(i);
                    } else {
                        p.velocity += p.gravity * dt;
                        p.position += p.velocity * dt;
                        i += 1;
                    }
                }
            }
            state.seen_this_frame = false;
            total_particles += state.particles.len();
        }

        // Update emitters present this frame and spawn burst + continuous particles.
        for emitter in emitters {
            let (state, trigger_burst) = match self.emitters.entry(emitter.entity) {
                Entry::Vacant(entry) => {
                    let seed =
                        derive_stream_seed(PARTICLE_SEED_BASE, PARTICLE_SEED_DOMAIN, 0, emitter.entity);
                    let state = entry.insert(EmitterState {
                        last_burst: emitter.burst,
                        was_active: emitter.active,
                        accumulator: 0.0,
                        rng: SplitMix64::new(seed),
                        particles: Vec::new(),
                        visible: emitter.visible,
                        seen_this_frame: true,
                    });
                    (state, emitter.active && emitter.burst > 0)
                }
                Entry::Occupied(entry) => {
                    let state = entry.into_mut();
                    let burst_retriggered = emitter.active
                        && emitter.burst > 0
                        && (emitter.burst != state.last_burst
                            || (!state.was_active && emitter.active));
                    state.last_burst = emitter.burst;
                    state.was_active = emitter.active;
                    state.visible = emitter.visible;
                    state.seen_this_frame = true;
                    (state, burst_retriggered)
                }
            };

            if trigger_burst {
                spawn_particles(
                    state,
                    emitter,
                    emitter.burst as usize,
                    0.0,
                    &mut total_particles,
                );
            }

            if emitter.active && emitter.rate > 0.0 && emitter.lifetime > 0.0 && dt > 0.0 {
                state.accumulator += emitter.rate * dt;
                let count = state.accumulator.floor() as usize;
                if count > 0 {
                    state.accumulator -= count as f32;
                    let capped = count.min(MAX_PARTICLES_PER_EMITTER);
                    if capped < count {
                        state.accumulator = state.accumulator.fract();
                    }
                    spawn_particles(state, emitter, capped, dt, &mut total_particles);
                }
            } else if !emitter.active {
                state.accumulator = 0.0;
            }
        }

        // Retire disappeared emitters once all their particles have finished.
        self.emitters.retain(|_, state| {
            if !state.seen_this_frame {
                state.was_active = false;
                state.accumulator = 0.0;
            }
            state.seen_this_frame || !state.particles.is_empty()
        });

        // Build batched sprite lists for additive and blended passes.
        self.additive_sprites.clear();
        self.blended_sprites.clear();
        for state in self.emitters.values() {
            if !state.visible {
                continue;
            }
            for p in &state.particles {
                let Some(sprite) = particle_sprite(p) else {
                    continue;
                };
                if p.additive {
                    self.additive_sprites.push(sprite);
                } else {
                    self.blended_sprites.push(sprite);
                }
            }
        }

        scene.set_sprites(
            &gpu.device,
            &gpu.queue,
            self.additive_batch,
            &self.additive_sprites,
        )?;
        scene.set_sprites(
            &gpu.device,
            &gpu.queue,
            self.blended_batch,
            &self.blended_sprites,
        )?;
        Ok(())
    }
}

fn spawn_particles(
    state: &mut EmitterState,
    emitter: &ParticleEmitter3d,
    count: usize,
    stagger_dt: f32,
    total_particles: &mut usize,
) {
    if count == 0 || !emitter.lifetime.is_finite() || emitter.lifetime <= 0.0 {
        return;
    }
    let origin = emitter.world.transform_point3(Vec3::ZERO);
    if !origin.is_finite() {
        return;
    }
    let axis = emitter
        .world
        .transform_vector3(Vec3::Y)
        .try_normalize()
        .unwrap_or(Vec3::Y);
    let helper = if axis.y.abs() < 0.99 { Vec3::Y } else { Vec3::X };
    let tangent = axis.cross(helper).normalize();
    let bitangent = axis.cross(tangent);
    let spread_rad = emitter.spread.clamp(0.0, 180.0).to_radians();
    let cos_max = spread_rad.cos();
    let speed = if emitter.speed.is_finite() {
        emitter.speed
    } else {
        0.0
    };
    let gravity = if emitter.gravity.is_finite() {
        emitter.gravity
    } else {
        Vec3::ZERO
    };
    let additive = emitter.emissive > 1.0;

    for i in 0..count {
        if state.particles.len() >= MAX_PARTICLES_PER_EMITTER
            || *total_particles >= MAX_TOTAL_PARTICLES
        {
            break;
        }
        let dir = if spread_rad <= 1e-5 {
            axis
        } else {
            let u1 = next_unit_f32(&mut state.rng);
            let u2 = next_unit_f32(&mut state.rng);
            let cos_theta = 1.0 - u1 * (1.0 - cos_max);
            let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
            let phi = u2 * std::f32::consts::TAU;
            (axis * cos_theta + (tangent * phi.cos() + bitangent * phi.sin()) * sin_theta)
                .try_normalize()
                .unwrap_or(axis)
        };
        let age = if stagger_dt > 0.0 && count > 1 {
            (stagger_dt * (i as f32 / count as f32)).min(emitter.lifetime * 0.99)
        } else {
            0.0
        };
        let velocity = dir * speed + gravity * age;
        let position = origin + dir * (speed * age) + gravity * (0.5 * age * age);
        state.particles.push(Particle {
            position,
            velocity,
            gravity,
            age,
            lifetime: emitter.lifetime,
            size_start: emitter.size_start.max(0.0),
            size_end: emitter.size_end.max(0.0),
            color_start: emitter.color_start,
            color_end: emitter.color_end,
            emissive: emitter.emissive.max(0.0),
            additive,
        });
        *total_particles += 1;
    }
}

fn particle_sprite(p: &Particle) -> Option<Sprite> {
    if !p.position.is_finite() || p.lifetime <= 0.0 {
        return None;
    }
    let t = (p.age / p.lifetime).clamp(0.0, 1.0);
    let size = p.size_start + (p.size_end - p.size_start) * t;
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let r = p.color_start[0] + (p.color_end[0] - p.color_start[0]) * t;
    let g = p.color_start[1] + (p.color_end[1] - p.color_start[1]) * t;
    let b = p.color_start[2] + (p.color_end[2] - p.color_start[2]) * t;
    let base_alpha = p.color_start[3] + (p.color_end[3] - p.color_start[3]) * t;
    // Hold vivid alpha for most of the lifetime and smoothly dissolve at the tail.
    let fade_t = ((t - 0.65) / 0.35).clamp(0.0, 1.0);
    let fade = 1.0 - fade_t * fade_t * (3.0 - 2.0 * fade_t);
    let alpha = (base_alpha * fade).clamp(0.0, 1.0);
    if alpha <= 0.0 || !alpha.is_finite() {
        return None;
    }
    let scale = if p.additive { p.emissive } else { 1.0 };
    let tint = [
        (r * scale).max(0.0),
        (g * scale).max(0.0),
        (b * scale).max(0.0),
        alpha,
    ];
    if !tint.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Sprite {
        position: p.position,
        size: Vec2::splat(size),
        tint,
        ..Sprite::default()
    })
}

fn next_unit_f32(rng: &mut SplitMix64) -> f32 {
    // 24 bits of uniform mantissa in [0, 1).
    ((rng.next_u64() >> 40) as u32) as f32 / (1u32 << 24) as f32
}

/// 32x32 soft radial glow disc with zero alpha at the borders to prevent quad edges.
fn soft_disc_image() -> Image {
    const SIDE: u32 = 32;
    let half = SIDE as f32 * 0.5;
    let mut img = image::RgbaImage::new(SIDE, SIDE);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let u = (x as f32 + 0.5) / half - 1.0;
            let v = (y as f32 + 0.5) / half - 1.0;
            let dist = (u * u + v * v).sqrt();
            let falloff = (1.0 - dist).clamp(0.0, 1.0);
            let alpha = (falloff * falloff * 255.0).round() as u8;
            img.put_pixel(x, y, image::Rgba([255, 255, 255, alpha]));
        }
    }
    Image::Rgba8(img)
}
