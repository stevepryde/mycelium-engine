//! One scene ocean, with independently culled, translation-only patches.
use crate::shaders::ShaderRegistry;
use glam::{Mat4, Vec3};
use mycelium_api::Ocean3d;
use mycelium_schema::{AssetId, EntityId};
use sgl_3d::{
    AlphaMode, InstanceId, InstanceState, MaterialId, Mobility, ModelId, Ocean, PreparedModel,
    PreparedModelOptions, Scene, SceneError, ShaderResourceId, settings::OceanQuality,
};

pub(crate) struct Sea {
    pub owner: EntityId,
    pub id: ShaderResourceId,
    sea: Ocean,
    surface: Option<(AssetId, MaterialId)>,
    patches: Vec<(ModelId, InstanceId)>,
    layout: Option<(OceanQuality, f32)>,
    pub position: Vec3,
}

fn spectrum(o: Ocean3d) -> Ocean {
    Ocean {
        height: o.height,
        wind: o.wind,
        extent: o.extent,
        seconds: o.seconds.into(),
        foam: o.foam,
    }
}

fn placement(model: ModelId, position: Vec3) -> InstanceState {
    InstanceState {
        pose: Mat4::from_translation(position),
        capture_visible: false,
        ..InstanceState::new(model)
    }
}

impl Sea {
    pub fn new(scene: &mut Scene, owner: EntityId, o: Ocean3d) -> Result<Self, SceneError> {
        let sea = spectrum(o);
        Ok(Self {
            owner,
            id: scene.add_ocean(sea)?,
            sea,
            surface: None,
            patches: Vec::new(),
            layout: None,
            position: Vec3::ZERO,
        })
    }
    fn clear_patches(&mut self, scene: &mut Scene) -> Result<(), SceneError> {
        self.layout = None;
        while let Some(&(model, instance)) = self.patches.last() {
            scene.remove_instance(instance)?;
            scene.remove_model(model)?;
            self.patches.pop();
        }
        Ok(())
    }
    pub fn requires_field(&self, shaders: &ShaderRegistry) -> bool {
        self.surface
            .is_some_and(|(asset, _)| shaders.uses_field(asset))
    }

    pub fn clear(
        &mut self,
        scene: &mut Scene,
        shaders: &mut ShaderRegistry,
    ) -> Result<(), SceneError> {
        self.clear_patches(scene)?;
        if let Some((asset, id)) = self.surface {
            scene.remove_material(id)?;
            shaders.unbind_material(asset, id);
            self.surface = None;
        }
        Ok(())
    }
    pub fn sync(
        &mut self,
        scene: &mut Scene,
        gpu: &crate::RenderDevice,
        shaders: &mut ShaderRegistry,
        o: Ocean3d,
        position: Vec3,
        quality: OceanQuality,
    ) -> Result<(), SceneError> {
        let sea = spectrum(o);
        if sea != self.sea {
            scene.set_ocean(self.id, sea)?;
            self.sea = sea;
        }
        let Some(mut shader) = shaders.ocean_shader(o.shader) else {
            return self.clear(scene, shaders);
        };
        shader.displacement_bound = shader.displacement_bound.max(sea.displacement_bound());
        if self.surface.is_some_and(|(asset, _)| asset != o.shader) {
            self.clear(scene, shaders)?;
        }
        let device = &gpu.device;
        let queue = &gpu.queue;
        let material = if let Some((_, id)) = self.surface {
            id
        } else {
            let id = scene.add_materials(
                device,
                queue,
                &[sgl_3d::asset::Material {
                    casts_directional_shadow: false,
                    ..Default::default()
                }],
                &[],
            )?[0];
            shaders.bind_material_shader(o.shader, id);
            self.surface = Some((o.shader, id));
            id
        };
        let mut v = scene.material(material)?;
        let old = v;
        v.base = o.base_color.to_array();
        v.roughness = o.roughness;
        v.ior = o.ior;
        v.transmission = o.transmission;
        v.alpha = AlphaMode::Blend {
            receives_screen_space_reflections: true,
            keeps_specular: true,
        };
        v.shader = Some(shader);
        if v != old {
            scene.set_material(queue, material, v)?;
        }
        if self.layout != Some((quality, sea.extent)) {
            self.clear_patches(scene)?;
            for patch in sea.patches(material, quality) {
                let prepared = PreparedModel::with_options(
                    vec![patch],
                    PreparedModelOptions {
                        ray_data: scene.ray_data(),
                    },
                )?;
                let model = scene.add_model(device, queue, prepared)?;
                match scene.add_instance(
                    device,
                    queue,
                    placement(model, position),
                    Mobility::Moving,
                ) {
                    Ok(instance) => self.patches.push((model, instance)),
                    Err(e) => {
                        scene.remove_model(model)?;
                        self.clear_patches(scene)?;
                        return Err(e);
                    }
                }
            }
            self.layout = Some((quality, sea.extent));
        } else if position != self.position {
            for &(model, instance) in &self.patches {
                scene.set_instance(queue, instance, placement(model, position))?;
            }
        }
        self.position = position;
        Ok(())
    }
}
