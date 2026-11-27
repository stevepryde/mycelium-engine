//! Self-contained GLBs shared by all entities that draw the same content path.

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::{cell::Cell, rc::Rc};

use sgl_3d::asset::{Asset, CpuMesh, LightPlacement, PunctualLight};
use sgl_3d::glam::Mat4;
use sgl_3d::{
    MaterialId, ModelId, ModelMesh, PreparedModel, PreparedModelOptions, Scene, deformation::Rig,
};
use wgpu::{Device, Queue};

struct Loaded {
    id: ModelId,
    materials: Vec<MaterialId>,
    /// Empty for a model that does not deform.
    rig: Arc<Rig>,
    parts: Arc<Parts>,
    /// Whether a mesh is skinned or morphed, so instances take a pose.
    deforms: bool,
}

/// What an entity drawing a model places besides the model itself.
#[derive(Default)]
pub(crate) struct Parts {
    /// Each `EXT_mesh_gpu_instancing` mesh, with its transforms in the
    /// model's space.
    pub(crate) instanced: Vec<(ModelId, Vec<Mat4>)>,
    /// Its `KHR_lights_punctual` lights, each with its transform in the
    /// model's space.
    pub(crate) lights: Vec<(PunctualLight, Mat4)>,
}

type Update = (String, Result<(), String>);

#[cfg(target_arch = "wasm32")]
type Pending = Rc<Cell<Option<sgl_3d::asset::Result<Asset>>>>;

#[derive(Default)]
pub(crate) struct Models3d {
    loaded: HashMap<String, Loaded>,
    updates: Vec<Update>,
    // Instances from the last submitted frame can still use these until
    // World3d has reconciled the next frame's entity placements.
    retired: Vec<Loaded>,
    /// Instanced meshes a replacement superseded.
    retired_models: Vec<ModelId>,
    // Replacing a slot detaches the previous decode. A late completion can
    // never install older bytes, even after a newer request failed.
    #[cfg(target_arch = "wasm32")]
    pending: HashMap<String, Pending>,
}

impl Models3d {
    pub(crate) fn get(&self, path: &str) -> Option<ModelId> {
        self.loaded.get(path).map(|model| model.id)
    }

    pub(crate) fn deforms(&self, path: &str) -> bool {
        self.loaded.get(path).is_some_and(|model| model.deforms)
    }

    pub(crate) fn parts(&self, path: &str) -> Option<Arc<Parts>> {
        self.loaded.get(path).map(|model| Arc::clone(&model.parts))
    }

    pub(crate) fn materials(&self, path: &str) -> &[MaterialId] {
        self.loaded
            .get(path)
            .map_or(&[], |model| model.materials.as_slice())
    }

    /// The nodes, joints and clips that pose the model at `path`.
    pub(crate) fn rig(&self, path: &str) -> Option<Arc<Rig>> {
        self.loaded.get(path).map(|model| Arc::clone(&model.rig))
    }

    /// A newer source read failed or the path is no longer referenced.
    pub(crate) fn cancel(&mut self, path: &str) {
        #[cfg(target_arch = "wasm32")]
        self.pending.remove(path);
        self.updates.retain(|(name, _)| name != path);
    }

    pub(crate) fn unload(&mut self, path: &str) {
        self.cancel(path);
        if let Some(model) = self.loaded.remove(path) {
            self.retired.push(model);
        }
    }

    /// Called after old instances have been removed or pointed at new models.
    pub(crate) fn release_unused(&mut self, scene: &mut Scene) {
        for model in self.retired_models.drain(..) {
            scene
                .remove_model(model)
                .expect("unreferenced instanced model");
        }
        for retired in self.retired.drain(..) {
            scene.remove_model(retired.id).expect("unreferenced model");
            for &(model, _) in &retired.parts.instanced {
                scene
                    .remove_model(model)
                    .expect("unreferenced instanced model");
            }
            for material in retired.materials {
                scene
                    .remove_material(material)
                    .expect("unreferenced model material");
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn load(
        &mut self,
        scene: &mut Scene,
        device: &Device,
        queue: &Queue,
        path: &str,
        bytes: Vec<u8>,
    ) {
        let result = check_glb(&bytes)
            .and_then(|()| sgl_3d::asset::load_slice(&bytes))
            .and_then(|asset| {
                install(
                    &mut self.loaded,
                    &mut self.retired_models,
                    scene,
                    device,
                    queue,
                    path,
                    asset,
                )
            });
        self.updates
            .push((path.to_owned(), result.map_err(|e| e.to_string())));
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn load(
        &mut self,
        _scene: &mut Scene,
        _device: &Device,
        _queue: &Queue,
        path: &str,
        bytes: Vec<u8>,
    ) {
        let finished = Rc::new(Cell::new(None));
        self.pending.insert(path.to_owned(), Rc::clone(&finished));
        wasm_bindgen_futures::spawn_local(async move {
            let result = match check_glb(&bytes) {
                Ok(()) => sgl_3d::asset::load_slice_in_browser(&bytes, Default::default()).await,
                Err(error) => Err(error),
            };
            finished.set(Some(result));
        });
    }

    pub(crate) fn poll(
        &mut self,
        scene: &mut Scene,
        device: &Device,
        queue: &Queue,
    ) -> Vec<Update> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (scene, device, queue);
        #[cfg(target_arch = "wasm32")]
        self.pending.retain(|path, finished| {
            let Some(result) = finished.take() else {
                return true;
            };
            let result = result.and_then(|asset| {
                install(
                    &mut self.loaded,
                    &mut self.retired_models,
                    scene,
                    device,
                    queue,
                    path,
                    asset,
                )
            });
            self.updates
                .push((path.clone(), result.map_err(|e| e.to_string())));
            false
        });
        std::mem::take(&mut self.updates)
    }
}

// SGL also accepts loose JSON glTF. Mycelium's model contract is a GLB.
fn check_glb(bytes: &[u8]) -> sgl_3d::asset::Result<()> {
    if !bytes.starts_with(b"glTF") {
        return Err("expected a self-contained glTF 2.0 binary (.glb)".into());
    }
    Ok(())
}

fn install(
    loaded: &mut HashMap<String, Loaded>,
    retired_models: &mut Vec<ModelId>,
    scene: &mut Scene,
    device: &Device,
    queue: &Queue,
    path: &str,
    asset: Asset,
) -> sgl_3d::asset::Result<()> {
    let materials = scene.add_materials(device, queue, &asset.materials, &asset.images)?;
    let options = PreparedModelOptions {
        ray_data: scene.ray_data(),
    };
    let prepare = |meshes: Vec<CpuMesh>| {
        let meshes = meshes
            .into_iter()
            .map(|mesh| ModelMesh {
                vertices: mesh.vertices,
                indices: mesh.indices,
                material: materials[mesh.material],
                deformation: mesh.deformation,
            })
            .collect();
        PreparedModel::with_options(meshes, options)
    };
    let deforms = asset.meshes.iter().any(|mesh| !mesh.deformation.is_rigid());
    let mut instanced = Vec::new();
    let mut failed = None;
    for mesh in asset.instanced {
        let transforms = mesh
            .nodes
            .into_iter()
            .flat_map(|node| node.transforms)
            .collect();
        match prepare(mesh.meshes).and_then(|model| scene.add_model(device, queue, model)) {
            Ok(model) => instanced.push((model, transforms)),
            Err(error) => {
                failed = Some(error);
                break;
            }
        }
    }
    let installed = match failed {
        Some(error) => Err(error),
        None => prepare(asset.meshes).and_then(|model| {
            if let Some(previous) = loaded.get(path) {
                // SGL replaces in place only after the new geometry fits. All
                // live instances keep their identity, placement, and ModelId.
                scene.set_model(device, queue, previous.id, model)?;
                Ok(previous.id)
            } else {
                scene.add_model(device, queue, model)
            }
        }),
    };
    let unused = match installed {
        Ok(id) => {
            let lights = asset
                .lights
                .placements
                .iter()
                .map(
                    |LightPlacement {
                         light, transform, ..
                     }| {
                        (asset.lights.definitions[*light].clone(), *transform)
                    },
                )
                .collect();
            let parts = Arc::new(Parts { instanced, lights });
            let rig = Arc::new(asset.rig);
            let previous = loaded.insert(
                path.to_owned(),
                Loaded {
                    id,
                    materials,
                    rig,
                    parts,
                    deforms,
                },
            );
            previous.map_or_else(Vec::new, |previous| {
                // Placements move to the new instanced models before these go.
                retired_models.extend(previous.parts.instanced.iter().map(|&(model, _)| model));
                previous.materials
            })
        }
        Err(_) => {
            for (model, _) in instanced {
                scene
                    .remove_model(model)
                    .expect("a model just added has no instances");
            }
            materials
        }
    };
    // No mesh references these materials. Their last use also releases
    // their image textures in SGL.
    for material in unused {
        scene.remove_material(material)?;
    }
    installed?;
    Ok(())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use sgl_2d::canvas::Gpu;
    use sgl_3d::{InstanceState, Mobility, SceneError};

    #[test]
    fn reloading_and_unloading_a_placed_model_release_its_resources() {
        let Ok(gpu) = Gpu::headless() else {
            eprintln!("skipped GPU model lifecycle check: no headless device");
            return;
        };
        let scene = &mut Scene::new(&gpu.device, &gpu.queue);
        let mut models = Models3d::default();
        let path = "props/crate.glb";
        let bytes = include_bytes!("../../../examples/switch-room/game/props/crate.glb");
        models.load(scene, &gpu.device, &gpu.queue, path, bytes.to_vec());
        models
            .poll(scene, &gpu.device, &gpu.queue)
            .pop()
            .unwrap()
            .1
            .unwrap();
        let previous = models.loaded[path].materials.clone();
        let placed = scene
            .add_instance(
                &gpu.device,
                &gpu.queue,
                InstanceState::new(models.get(path).unwrap()),
                Mobility::Moving,
            )
            .unwrap();

        models.load(scene, &gpu.device, &gpu.queue, path, bytes.to_vec());
        models
            .poll(scene, &gpu.device, &gpu.queue)
            .pop()
            .unwrap()
            .1
            .unwrap();
        let current = models.get(path).unwrap();
        assert_eq!(scene.instance(placed).unwrap().model, current);
        assert!(!previous.is_empty());
        for material in previous {
            assert!(matches!(
                scene.material(material),
                Err(SceneError::UnknownMaterial)
            ));
        }
        let materials = models.loaded[path].materials.clone();
        models.unload(path);
        scene.remove_instance(placed).unwrap();
        models.release_unused(scene);
        // Look up through SGL so a forgotten release would leave a live ID.
        assert!(matches!(
            scene.remove_model(current),
            Err(SceneError::UnknownModel)
        ));
        for material in materials {
            assert!(matches!(
                scene.material(material),
                Err(SceneError::UnknownMaterial)
            ));
        }
    }
}
