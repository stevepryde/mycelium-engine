//! Ordered water inputs and material bindings survive level switches and shader edits.
use super::{ShaderCompileDiagnostic, ShaderRegistry};
use mycelium_schema::{AssetId, SurfaceOptions};
use sgl_3d::{
    AlphaMode, MaterialId, MaterialShader, Scene, SceneError, ShaderId, ShaderResourceId,
    ShaderSource,
};

#[derive(Default, Clone, Copy, PartialEq)]
pub(crate) struct WaterInputs {
    pub field: Option<ShaderResourceId>,
    pub shore: Option<ShaderResourceId>,
    pub ocean: Option<ShaderResourceId>,
}

impl WaterInputs {
    fn get(self, slot: &str) -> Option<ShaderResourceId> {
        match slot {
            "water_field" => self.field,
            "water_shore" => self.shore,
            "ocean" => self.ocean,
            _ => None,
        }
    }
}

fn parse(wgsl: &str, label: &str) -> Result<Option<SurfaceOptions>, ShaderCompileDiagnostic> {
    let Some(header) = wgsl
        .lines()
        .next()
        .and_then(|s| s.strip_prefix(SurfaceOptions::PREFIX))
    else {
        return Ok(None);
    };
    let options: SurfaceOptions = ron::from_str(header).map_err(|err| ShaderCompileDiagnostic {
        label: label.into(),
        kind: "SurfaceOptions".into(),
        message: err.code.to_string(),
        line: Some(1),
        column: Some((SurfaceOptions::PREFIX.len() + err.span.start.col) as u32),
    })?;
    options
        .validate()
        .map_err(|e| ShaderCompileDiagnostic::simple(label.into(), "SurfaceOptions", e.into()))?;
    Ok(Some(options))
}

// GLB material edits must be reversible when an override is removed or
// when an input vanishes while the model is still resident.
pub(super) struct BoundMaterial {
    id: MaterialId,
    authored: Option<(AlphaMode, f32, f32, Option<f32>)>,
}

impl BoundMaterial {
    fn restore(&self, v: &mut sgl_3d::SurfaceMaterial) {
        if let Some((alpha, transmission, ior, ray_alpha_cutoff)) = self.authored {
            v.alpha = alpha;
            v.transmission = transmission;
            v.ior = ior;
            v.ray_alpha_cutoff = ray_alpha_cutoff;
        }
    }
}

pub(super) struct SurfaceShader {
    source: ShaderSource,
    options: Option<SurfaceOptions>,
    id: Option<ShaderId>,
    // Validation-only programs are never assigned to a material. Release them
    // on the next extraction, when the scene's actual inputs are known.
    temporary: Vec<ShaderResourceId>,
}

impl SurfaceShader {
    pub(super) fn active(&self) -> Option<ShaderId> {
        self.id.filter(|_| self.temporary.is_empty())
    }
    fn slots(&self) -> &[String] {
        self.options.as_ref().map_or(&[], |o| &o.resources)
    }
    fn register(&mut self, scene: &mut Scene, inputs: WaterInputs) -> Result<ShaderId, SceneError> {
        let mut ids = Vec::new();
        let mut temp_masked_field: Option<ShaderResourceId> = None;
        for slot in self.options.iter().flat_map(|o| &o.resources) {
            let id = if let Some(id) = inputs.get(slot) {
                id
            } else if slot == "ocean" {
                let id = scene.add_ocean(Default::default())?;
                self.temporary.push(id);
                id
            } else if slot == "water_shore" {
                let field_id = if let Some(existing) = temp_masked_field {
                    existing
                } else {
                    let fid = scene.add_water_field(
                        sgl_3d::WaterField {
                            resolution: 2,
                            ..Default::default()
                        },
                        &[true, false, false, false],
                    )?;
                    self.temporary.push(fid);
                    temp_masked_field = Some(fid);
                    fid
                };
                scene
                    .water_shore(field_id)?
                    .expect("masked water field exposes shore distance")
            } else {
                let id = scene.add_water_field(
                    sgl_3d::WaterField {
                        resolution: 2,
                        ..Default::default()
                    },
                    &[],
                )?;
                self.temporary.push(id);
                id
            };
            ids.push(id);
        }
        let id = scene.add_shader(self.source.clone().with_resources(ids))?;
        self.id = Some(id);
        Ok(id)
    }
    fn remove(&mut self, scene: &mut Scene) -> Result<(), SceneError> {
        if let Some(id) = self.id {
            scene.remove_shader(id)?;
            self.id = None;
        }
        for id in self.temporary.drain(..) {
            scene.remove_shader_resource(id)?;
        }
        Ok(())
    }
    fn apply(
        &self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        binding: &BoundMaterial,
        reset: bool,
    ) -> Result<(), SceneError> {
        let id = binding.id;
        let mut v = scene.material(id)?;
        binding.restore(&mut v);
        let Some(shader) = self.active() else {
            if v.shader.take().is_some() {
                if !crate::extract_water::eligible_planar(&v) {
                    v.planar_reflector = None;
                }
                if !crate::extract_water::transmitting_top(&v)
                    && scene.water_medium().is_some_and(|m| m.surface == id)
                {
                    scene.set_water_medium(None)?;
                }
                scene.set_material(queue, id, v)?;
            }
            return Ok(());
        };
        let default = SurfaceOptions::default();
        let options = self.options.as_ref().or(reset.then_some(&default));
        let mut bound = v.shader.map_or(0., |s| s.displacement_bound);
        if let Some(o) = options {
            bound = o.displacement_bound;
            if o.transmission > 0. {
                v.transmission = o.transmission.clamp(0., 1.);
            }
            if o.ior > 0. {
                v.ior = o.ior;
            }
            if let Some(cutoff) = o.ray_alpha_cutoff {
                v.ray_alpha_cutoff = Some(cutoff.clamp(0., 1.));
            }
            if matches!(v.alpha, AlphaMode::Blend { .. })
                || (o.reflective_blend && o.transmission > 0.)
            {
                v.alpha = AlphaMode::Blend {
                    receives_screen_space_reflections: o.reflective_blend,
                    keeps_specular: o.reflective_blend,
                };
            }
        }
        if !crate::extract_water::eligible_planar(&v) {
            v.planar_reflector = None;
        }
        if !crate::extract_water::transmitting_top(&v)
            && scene.water_medium().is_some_and(|m| m.surface == id)
        {
            scene.set_water_medium(None)?;
        }
        v.shader = Some(MaterialShader {
            shader,
            displacement_bound: bound,
        });
        scene.set_material(queue, id, v)
    }
}

impl ShaderRegistry {
    pub(crate) fn bind_glb_materials(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        asset: AssetId,
        materials: &[MaterialId],
    ) -> Result<(), String> {
        if let Some(bound) = self.bound_materials.get_mut(&asset) {
            bound.retain(|m| scene.material(m.id).is_ok());
        }
        let bound = self.bound_materials.entry(asset).or_default();
        for &id in materials {
            let binding = if let Some(m) = bound.iter().find(|m| m.id == id) {
                m
            } else {
                let v = scene.material(id).map_err(|e| e.to_string())?;
                bound.push(BoundMaterial {
                    id,
                    authored: Some((v.alpha, v.transmission, v.ior, v.ray_alpha_cutoff)),
                });
                bound.last().unwrap()
            };
            if let Some(shader) = self.surface_shaders.get(&asset) {
                shader
                    .apply(scene, queue, binding, false)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    pub fn bind_material_shader(&mut self, asset: AssetId, material: MaterialId) {
        let list = self.bound_materials.entry(asset).or_default();
        if !list.iter().any(|m| m.id == material) {
            list.push(BoundMaterial {
                id: material,
                authored: None,
            });
        }
    }

    pub(crate) fn unbind_material(&mut self, asset: AssetId, id: MaterialId) {
        if let Some(ids) = self.bound_materials.get_mut(&asset) {
            ids.retain(|m| m.id != id);
        }
    }
    pub(crate) fn uses_field(&self, asset: AssetId) -> bool {
        self.surface_shaders.get(&asset).is_some_and(|s| {
            s.slots()
                .iter()
                .any(|slot| slot == "water_field" || slot == "water_shore")
        })
    }

    pub(crate) fn ocean_shader(&self, asset: AssetId) -> Option<MaterialShader> {
        let s = self.surface_shaders.get(&asset)?;
        let o = s.options.as_ref()?;
        if o.resources.first()?.as_str() != "ocean" {
            return None;
        }
        Some(MaterialShader {
            shader: s.active()?,
            displacement_bound: o.displacement_bound,
        })
    }

    /// A resource shader can be validated before its inputs spawn. Use
    /// surface_shader_id for the live handle after extraction.
    pub fn register_or_reload_surface_shader(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        asset: AssetId,
        label: impl Into<String>,
        wgsl: &str,
    ) -> Result<ShaderId, ShaderCompileDiagnostic> {
        let label = label.into();
        let mut shader = SurfaceShader {
            source: ShaderSource {
                wgsl: wgsl.into(),
                label: label.clone(),
            },
            options: parse(wgsl, &label)?,
            id: None,
            temporary: Vec::new(),
        };
        let diag = |e| ShaderCompileDiagnostic::from_scene_error(label.clone(), e);
        let reset = self
            .surface_shaders
            .get(&asset)
            .is_some_and(|s| s.options.is_some());
        let mut changed = Vec::new();
        let prev_medium = scene.water_medium();
        let result = (|| {
            let id = shader.register(scene, self.inputs)?;
            if let Some(bound) = self.bound_materials.get_mut(&asset) {
                bound.retain(|m| scene.material(m.id).is_ok());
                for m in bound.iter() {
                    changed.push((m.id, scene.material(m.id)?));
                    shader.apply(scene, queue, m, reset)?;
                }
            }
            if let Some(old) = self.surface_shaders.get_mut(&asset) {
                old.remove(scene)?;
            }
            Ok(id)
        })();
        match result {
            Ok(id) => {
                self.surface_shaders.insert(asset, shader);
                Ok(id)
            }
            Err(err) => {
                for (m, v) in changed {
                    scene.set_material(queue, m, v).map_err(diag)?;
                }
                if scene.water_medium() != prev_medium {
                    let _ = scene.set_water_medium(prev_medium);
                }
                shader.remove(scene).map_err(diag)?;
                Err(diag(err))
            }
        }
    }

    pub(crate) fn sync_inputs(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        inputs: WaterInputs,
    ) -> Result<(), SceneError> {
        for (asset, s) in &mut self.surface_shaders {
            if s.slots().is_empty() {
                continue;
            }
            let ready = s.slots().iter().all(|slot| inputs.get(slot).is_some());
            if s.temporary.is_empty()
                && ready == s.id.is_some()
                && (!ready
                    || s.slots()
                        .iter()
                        .all(|slot| inputs.get(slot) == self.inputs.get(slot)))
            {
                continue;
            }
            let bound = self.bound_materials.get_mut(asset);
            if let Some(list) = bound.as_ref() {
                for m in list.iter() {
                    if let Ok(mut v) = scene.material(m.id)
                        && v.shader.is_some()
                    {
                        v.shader = None;
                        if !ready {
                            m.restore(&mut v);
                            if matches!(v.alpha, AlphaMode::Blend { .. })
                                && !crate::extract_water::transmitting_top(&v)
                            {
                                v.planar_reflector = None;
                            }
                        }
                        scene.set_material(queue, m.id, v)?;
                    }
                }
            }
            s.remove(scene)?;
            if ready {
                s.register(scene, inputs)?;
                if let Some(list) = bound {
                    list.retain(|m| scene.material(m.id).is_ok());
                    for m in list.iter() {
                        s.apply(scene, queue, m, false)?;
                    }
                }
            }
        }
        self.inputs = inputs;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn water_header_preserves_input_order_and_rejects_unknown_slots() {
        let o = parse(
            r#"// mycelium: (transmission: 0.75, ior: 1.33, resources: ["ocean", "water_field"])"#,
            "sea",
        )
        .unwrap()
        .unwrap();
        assert_eq!((o.transmission, o.ior), (0.75, 1.33));
        assert_eq!(o.resources, ["ocean", "water_field"]);
        assert!(parse(r#"// mycelium: (resources: ["river"])"#, "sea").is_err());
    }
}
