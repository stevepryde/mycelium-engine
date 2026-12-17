//! Five local fog textures, pooled across visibility and level changes.
use crate::{
    FloatingOriginTracker, RenderDevice,
    extract_fx::{FieldTexture, phase_tick, visit},
    origin::normalize_quat_or_identity,
};
use glam::Vec3;
use mycelium_api::{FogField3d, FogFieldPattern3d as Pattern, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_schema::EntityId;
use sgl_3d::{FogField, FogVolume, Scene, SceneError};

const MAX_FIELDS: usize = 5;
const SIDE: u32 = 32;
type Key = (u32, u32, i32);

#[derive(Default)]
pub(crate) struct FogFields {
    wanted: Vec<(EntityId, FogField3d, WorldTransform3d)>,
    slots: Vec<(FieldTexture, Option<Key>)>,
    bytes: Vec<u8>,
    fields: Vec<FogField>,
    submitted: Vec<FogField>,
}

fn valid_fog_field(c: FogField3d, wt: WorldTransform3d, origin: &FloatingOriginTracker) -> Option<(Vec3, Vec3)> {
    if !c.visible {
        return None;
    }
    let center = origin.relative_transform(&wt);
    let size = c.size * wt.scale.abs();
    if !center.is_finite()
        || !size.is_finite()
        || size.min_element() <= 0.
        || !c.density.is_finite()
        || c.density < 0.
        || !c.albedo.is_finite()
        || c.albedo.min_element() < 0.
        || !c.edge_fade.is_finite()
        || c.edge_fade < 0.
        || !c.emission.is_finite()
        || c.emission.min_element() < 0.
    {
        return None;
    }
    Some((center, size))
}

impl FogFields {
    pub fn shift(&mut self, delta: Vec3) {
        for field in &mut self.submitted {
            field.volume.center -= delta;
        }
    }

    pub fn sync(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        scene: &mut Scene,
        gpu: &RenderDevice,
    ) -> Result<(), SceneError> {
        self.wanted.clear();
        visit(world, true, |id, c: FogField3d, wt, _| {
            if valid_fog_field(c, wt, origin).is_none() {
                return;
            }
            let index = self.wanted.partition_point(|w| w.0 < id);
            if index < MAX_FIELDS {
                if self.wanted.len() == MAX_FIELDS {
                    self.wanted.pop();
                }
                self.wanted.insert(index, (id, c, wt));
            }
        });
        self.fields.clear();
        for (i, &(_, c, wt)) in self.wanted.iter().enumerate() {
            if i == self.slots.len() {
                self.slots
                    .push((FieldTexture::new(scene, gpu, SIDE, true)?, None));
            }
            let (texture, previous) = &mut self.slots[i];
            let key = (c.pattern, c.seed, phase_tick(c.phase));
            if *previous != Some(key) {
                self.bytes.resize((SIDE.pow(3) * 4) as usize, 0);
                synthesize(&mut self.bytes, key);
                texture.upload(scene, gpu, &self.bytes)?;
                *previous = Some(key);
            }
            self.fields.push(FogField {
                volume: FogVolume {
                    center: origin.relative_transform(&wt),
                    rotation: normalize_quat_or_identity(wt.rotation),
                    size: c.size * wt.scale.abs(),
                    density: c.density,
                    albedo: c.albedo.to_array(),
                    edge_fade: c.edge_fade,
                },
                texture: texture.id,
                emission: c.emission.to_array(),
            });
        }
        if self.fields != self.submitted {
            scene.update_fog_fields(&self.fields)?;
            self.submitted.clone_from(&self.fields);
        }
        Ok(())
    }
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

fn synthesize(bytes: &mut [u8], (pattern, seed, tick): Key) {
    let t = tick as f32 / 30.;
    let offset = seed.wrapping_mul(0x9e3779b9) as f32 * (std::f32::consts::TAU / u32::MAX as f32);
    let coord = |i: u32| (i as f32 + 0.5) * (2. / SIDE as f32) - 1.;
    for (i, pixel) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let i = i as u32;
        let (x, y, z) = (
            coord(i % SIDE),
            coord(i / SIDE % SIDE),
            coord(i / (SIDE * SIDE)),
        );
        let wave = (6. * x + 3. * z + t + offset).sin() * (5. * z - 4. * y + t).cos();
        let eddy = (9. * y - 5. * t + offset + 2. * wave).sin();
        let (rgb, density) = match pattern {
            p if p == Pattern::Fireball as u32 => {
                let r = Vec3::new(x, y, z).length() + 0.1 * wave + 0.08 * eddy;
                let core = smooth((0.8 - r) * 2.);
                (
                    Vec3::new(core, core * core, core.powi(4)),
                    smooth((1. - r) * 6.) * (1. - 0.7 * core),
                )
            }
            p if p == Pattern::DriftingMist as u32 => {
                let layer = (17. * y + 2. * wave + (x * 4. - t).sin()).cos();
                let w = smooth(1. - y.abs()) * smooth(0.45 + 0.5 * layer + 0.3 * wave);
                (Vec3::splat(w), w)
            }
            p if p == Pattern::ThresholdHaze as u32 => {
                let w = smooth(1. - (x + 0.04 * eddy).abs() * 5.)
                    * smooth(1. - z.abs())
                    * (0.8 + 0.2 * wave);
                (Vec3::splat(w * w), w)
            }
            _ => {
                let h = (y + 1.) * 0.5;
                let r = ((x + 0.16 * h * wave).powi(2) + (z + 0.12 * h * eddy).powi(2)).sqrt();
                let w = smooth(1. - r / (0.22 + 0.6 * h + 0.1 * eddy))
                    * smooth((1. - h) * 3.)
                    * (0.8 + 0.2 * wave);
                (Vec3::splat(w), w)
            }
        };
        pixel[0] = (rgb.x * 255.) as u8;
        pixel[1] = (rgb.y * 255.) as u8;
        pixel[2] = (rgb.z * 255.) as u8;
        pixel[3] = (density * 255.) as u8;
    }
}
