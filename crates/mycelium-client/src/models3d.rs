//! Self-contained GLBs shared by all entities that draw the same content path.

use std::collections::HashMap;
#[cfg(target_arch = "wasm32")]
use std::{cell::Cell, rc::Rc};

use sgl_3d::{
    MaterialId, ModelId, ModelMesh, PreparedModel, PreparedModelOptions, Scene, asset::Asset,
};
use wgpu::{Device, Queue};

struct Loaded {
    id: ModelId,
    materials: Vec<MaterialId>,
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
    // Replacing a slot detaches the previous decode. A late completion can
    // never install older bytes, even after a newer request failed.
    #[cfg(target_arch = "wasm32")]
    pending: HashMap<String, Pending>,
}

impl Models3d {
    pub(crate) fn get(&self, path: &str) -> Option<ModelId> {
        self.loaded.get(path).map(|model| model.id)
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
        for retired in self.retired.drain(..) {
            scene.remove_model(retired.id).expect("unreferenced model");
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
            .and_then(|asset| install(&mut self.loaded, scene, device, queue, path, asset));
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
            let result = result
                .and_then(|asset| install(&mut self.loaded, scene, device, queue, path, asset));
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
    scene: &mut Scene,
    device: &Device,
    queue: &Queue,
    path: &str,
    asset: Asset,
) -> sgl_3d::asset::Result<()> {
    if !asset.instanced.is_empty() {
        return Err("export ordinary mesh nodes instead of EXT_mesh_gpu_instancing".into());
    }
    if asset.meshes.iter().any(|m| !m.deformation.is_rigid()) {
        return Err("export static geometry without skinning or morph targets".into());
    }

    let materials = scene.add_materials(device, queue, &asset.materials, &asset.images)?;
    let meshes = asset
        .meshes
        .into_iter()
        .map(|mesh| ModelMesh {
            vertices: mesh.vertices,
            indices: mesh.indices,
            material: materials[mesh.material],
            deformation: mesh.deformation,
        })
        .collect();
    let options = PreparedModelOptions {
        ray_data: scene.ray_data(),
    };
    let installed = PreparedModel::with_options(meshes, options).and_then(|model| {
        if let Some(previous) = loaded.get(path) {
            // SGL replaces in place only after the new geometry fits. All
            // live instances keep their identity, placement, and ModelId.
            scene.set_model(device, queue, previous.id, model)?;
            Ok(previous.id)
        } else {
            scene.add_model(device, queue, model)
        }
    });
    let unused = match installed {
        Ok(id) => loaded
            .insert(path.to_owned(), Loaded { id, materials })
            .map(|previous| previous.materials)
            .unwrap_or_default(),
        Err(_) => materials,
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
