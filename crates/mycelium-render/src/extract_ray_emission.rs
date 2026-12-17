//! Scene-linear procedural emission for reflection and GI hits.
use crate::{
    GlbModelRegistry, PbrMaterialRegistry, RenderDevice,
    extract_fx::{FieldTexture, entity_flags, matches, phase_tick},
    glb_loader::GlbKey,
};
use glam::Vec3;
use half::f16;
use mycelium_api::{Component, RayEmission3d, RayEmissionPattern3d as Pattern, WorldHost};
use mycelium_ecs::World;
use mycelium_schema::{EntityFlags, EntityId};
use sgl_3d::{MaterialId, Scene, SceneError, ShaderResourceId};

const SIDE: u32 = 64;

#[derive(PartialEq)]
struct Image {
    a: Vec3,
    b: Vec3,
    intensity: f32,
    pattern: u32,
    tick: i32,
}

impl Image {
    fn write(&self, bytes: &mut [u8]) {
        let t = self.tick as f32 / 30.;
        let pulse = 0.5 + 0.5 * (t * 4.).cos();
        for (i, pixel) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            let x = ((i as u32 % SIDE) as f32 + 0.5) / SIDE as f32;
            let y = ((i as u32 / SIDE) as f32 + 0.5) / SIDE as f32;
            let blend = match self.pattern {
                p if p == Pattern::ScanlineProjection as u32 => {
                    let band = (y - t * 0.4).rem_euclid(1.) - 0.5;
                    (-90. * band * band).exp() * (0.75 + 0.25 * (y * 100.).sin())
                }
                p if p == Pattern::PortalSlit as u32 => {
                    let d = x - 0.5 + 0.016 * (10. * y + 3. * t).sin();
                    (-d.abs() * 28.).exp() * (0.75 + 0.25 * pulse)
                }
                p if p == Pattern::AlertBoard as u32 => {
                    if ((x + y) * 5. + t).fract() < 0.5 {
                        pulse
                    } else {
                        1. - pulse
                    }
                }
                _ => pulse,
            };
            let rgb = self.b.lerp(self.a, blend) * self.intensity;
            for (dst, v) in pixel
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(rgb.extend(1.).to_array())
            {
                dst.copy_from_slice(
                    &f16::from_f32(if v.is_nan() { 0. } else { v.clamp(0., 65504.) }).to_le_bytes(),
                );
            }
        }
    }
}

struct Slot {
    owner: EntityId,
    texture: FieldTexture,
    image: Option<Image>,
}

impl Slot {
    fn sync(
        slots: &mut Vec<Self>,
        bytes: &mut Vec<u8>,
        scene: &mut Scene,
        gpu: &RenderDevice,
        owner: EntityId,
        c: RayEmission3d,
    ) -> Result<ShaderResourceId, SceneError> {
        let slot = if let Some(i) = slots.iter().position(|s| s.owner == owner) {
            &mut slots[i]
        } else {
            slots.push(Slot {
                owner,
                texture: FieldTexture::new(scene, gpu, SIDE, false)?,
                image: None,
            });
            slots.last_mut().unwrap()
        };
        let image = Image {
            a: c.color_a,
            b: c.color_b,
            intensity: c.intensity,
            pattern: c.pattern,
            tick: phase_tick(c.phase),
        };
        if slot.image.as_ref() != Some(&image) {
            bytes.resize((SIDE * SIDE * 8) as usize, 0);
            image.write(bytes);
            slot.texture.upload(scene, gpu, bytes)?;
            slot.image = Some(image);
        }
        Ok(slot.texture.id)
    }
}

#[derive(Default)]
pub(crate) struct RayEmission {
    wanted: Vec<(EntityId, RayEmission3d)>,
    keys: Vec<GlbKey>,
    kit_ids: Vec<MaterialId>,
    slots: Vec<Slot>,
    bytes: Vec<u8>,
    bound: Vec<(MaterialId, ShaderResourceId)>,
    next: Vec<(MaterialId, ShaderResourceId)>,
    retired: Vec<ShaderResourceId>,
}

impl RayEmission {
    pub fn retiring_material(&mut self, scene: &mut Scene, queue: &wgpu::Queue, id: MaterialId) {
        if let Some(i) = self.bound.iter().position(|pair| pair.0 == id) {
            if scene.material(id).is_ok() {
                let _ = scene.set_ray_emission(queue, id, None);
            }
            self.bound.swap_remove(i);
        }
    }

    pub fn retire_unused(&mut self, scene: &mut Scene) -> Result<(), SceneError> {
        for i in (0..self.retired.len()).rev() {
            match scene.remove_shader_resource(self.retired[i]) {
                Ok(()) | Err(SceneError::UnknownShaderResource) => {
                    self.retired.swap_remove(i);
                }
                Err(SceneError::ShaderResourceInUse) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn collect(&mut self, world: &World) {
        self.wanted.clear();
        let Some(id) = world.component_id_by_slug(RayEmission3d::SCHEMA.slug) else {
            return;
        };
        world.for_each_read_pages(&[id], &[], &mut |entities, cols| {
            for (&entity, row) in entities
                .iter()
                .zip(cols[0].as_chunks::<{ RayEmission3d::SCHEMA.size }>().0)
            {
                let flags = entity_flags(world, entity);
                if !flags.contains(EntityFlags::ENABLED) || !flags.contains(EntityFlags::VISIBLE) {
                    continue;
                }
                let c = RayEmission3d::read_component_bytes(row);
                if c.active && (!c.target_asset.is_none() || !c.target_shader.is_none()) {
                    self.wanted.push((entity, c));
                }
            }
        });
        self.wanted.sort_unstable_by_key(|w| w.0);
    }

    pub fn sync(
        &mut self,
        world: &World,
        scene: &mut Scene,
        gpu: &RenderDevice,
        glbs: &GlbModelRegistry,
        materials: &mut PbrMaterialRegistry,
    ) -> Result<(), SceneError> {
        self.collect(world);
        self.next.clear();
        materials.emission_receivers.clear();
        for &(owner, c) in &self.wanted {
            self.keys.clear();
            self.keys.extend(
                glbs.variants()
                    .filter_map(|(k, _)| matches(k, c.target_asset, c.target_shader).then_some(k)),
            );
            self.keys.sort_unstable_by_key(|k| (k.asset.0, k.shader.0));
            self.kit_ids.clear();
            if c.target_shader.is_none() {
                materials.receivers_into(c.target_asset, |_| true, &mut self.kit_ids);
            }
            let targets = self
                .keys
                .iter()
                .flat_map(|&k| glbs.get_variant(k).unwrap().materials.iter().copied())
                .chain(self.kit_ids.iter().copied());
            let mut selected = None;
            for id in targets {
                if self.next.iter().any(|pair| pair.0 == id) {
                    continue;
                }
                let resource = if let Some(res) = selected {
                    res
                } else {
                    let res = Slot::sync(&mut self.slots, &mut self.bytes, scene, gpu, owner, c)?;
                    selected = Some(res);
                    res
                };
                if self.kit_ids.contains(&id) {
                    materials.emission_receivers.push(id);
                }
                self.next.push((id, resource));
            }
        }
        for &(id, _) in &self.bound {
            if !self.next.iter().any(|pair| pair.0 == id) {
                scene.set_ray_emission(&gpu.queue, id, None)?;
            }
        }
        for &(id, res) in &self.next {
            if !self.bound.contains(&(id, res)) {
                scene.set_ray_emission(&gpu.queue, id, Some(res))?;
            }
        }
        std::mem::swap(&mut self.bound, &mut self.next);
        self.slots.retain(|slot| {
            if self.bound.iter().any(|pair| pair.1 == slot.texture.id) {
                return true;
            }
            self.retired.push(slot.texture.id);
            false
        });
        Ok(())
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::{PbrMaterialDef, RenderBridge};
    use mycelium_api::{ChunkVisualMesh, GraphicsSettings3d, LineageId, SimRole};

    #[test]
    fn kit_emission_updates_and_releases_registered_texture_and_receiver() {
        let mut b = RenderBridge::new_headless(32, 32, 32.).unwrap();
        let mut w = World::new(1, 60, SimRole::Standalone);
        w.set_tuner(GraphicsSettings3d::low());
        let id = w
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let key = b.assets.register_path("materials/alert.ron");
        b.materials.register_def(key, PbrMaterialDef::default());
        let mat = b
            .materials
            .resolve_for_chunk_mesh(
                &mut b.assets,
                &mut b.scene,
                &b.device.device,
                &b.device.queue,
                &ChunkVisualMesh {
                    material_key: key,
                    ..Default::default()
                },
                b.chunks.default_material(),
            )
            .unwrap();
        let mut c = RayEmission3d {
            target_asset: key,
            color_a: Vec3::X * 9.,
            ..Default::default()
        };
        w.insert_component(id, c).unwrap();
        b.render_offscreen_rgba8(&w, 32, 32, 1.).unwrap();
        let res = b.extractor.emission.bound[0].1;
        assert!(matches!(
            b.scene.remove_shader_resource(res),
            Err(SceneError::ShaderResourceInUse)
        ));
        let initial = b.extractor.emission.bytes.clone();
        c.phase = 0.5;
        w.insert_component(id, c).unwrap();
        b.render_offscreen_rgba8(&w, 32, 32, 1.).unwrap();
        assert_ne!(initial, b.extractor.emission.bytes);
        assert!(matches!(
            b.scene.remove_shader_resource(res),
            Err(SceneError::ShaderResourceInUse)
        ));
        w.set_entity_flags(id, EntityFlags::ENABLED);
        b.render_offscreen_rgba8(&w, 32, 32, 1.).unwrap();
        assert!(matches!(
            b.scene.shader_resource_written(res),
            Err(SceneError::UnknownShaderResource)
        ));
        w.set_entity_flags(id, EntityFlags::DEFAULT_ACTOR);
        b.render_offscreen_rgba8(&w, 32, 32, 1.).unwrap();
        let res = b.extractor.emission.bound[0].1;
        b.materials.register_def(key, PbrMaterialDef::default());
        b.render_offscreen_rgba8(&w, 32, 32, 1.).unwrap();
        assert!(b.scene.material(mat).is_err());
        assert!(matches!(
            b.scene.shader_resource_written(res),
            Err(SceneError::UnknownShaderResource)
        ));
    }
}
