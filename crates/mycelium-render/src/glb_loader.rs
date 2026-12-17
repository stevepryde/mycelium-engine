//! Runtime `.glb` / `.gltf` model registry backed by [`AssetSource`] and `sgl-3d` (`REN-5`, `REN-6`, `PROJ-3`, `ARCH-10`).
//!
//! Supports synchronous native decoding (`sgl_3d::asset::load_slice`), asynchronous browser decoding
//! (`sgl_3d::asset::load_slice_in_browser` on `wasm32`), zero-allocation steady-state lookups
//! (`ARCH-4`), and live in-place hot-reload via `sgl_3d::Scene::set_model` while preserving the
//! active model on corrupt edits (`PROJ-5`).

#[cfg(target_arch = "wasm32")]
use std::sync::mpsc;

use glam::Mat4;
use mycelium_schema::{AssetId, fnv1a_64};
use rustc_hash::FxHashMap;
use sgl_3d::{
    AssetIds, MaterialId, ModelId, ModelMesh, PreparedModel, PreparedModelOptions, Scene,
    asset::Asset, deformation::Rig,
};

use crate::asset_source::{AssetRevision, AssetSource};
use crate::shaders::ShaderRegistry;

/// SGL binds a shader to the model's materials, not to an individual instance.
/// Keep the asset path as the key across shader generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GlbKey {
    pub asset: AssetId,
    pub shader: AssetId,
}

impl GlbKey {
    pub fn plain(asset: AssetId) -> Self {
        Self {
            asset,
            shader: AssetId::NONE,
        }
    }
}

impl From<&mycelium_api::Mesh3d> for GlbKey {
    fn from(mesh: &mycelium_api::Mesh3d) -> Self {
        Self {
            asset: mesh.asset,
            shader: mesh.shader,
        }
    }
}

/// Events emitted during `.glb` live hot-reload via `Scene::set_model` (`PROJ-3`).
///
/// SGL3D rejects `Scene::set_model` with `SceneError::DeformingModel` if any `Mobility::Static`
/// instance references `model_id`; callers detach static instances on [`Self::BeforeDeformingSetModel`],
/// re-attach them on [`Self::AfterDeformingSetModel`], and invalidate deformation trackers on
/// [`Self::Reloaded`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlbReloadEvent {
    RetiringMaterial(MaterialId),
    BeforeDeformingSetModel {
        model_id: ModelId,
    },
    AfterDeformingSetModel {
        model_id: ModelId,
        succeeded: bool,
    },
    Reloaded {
        asset: AssetId,
        shader: AssetId,
        model_id: ModelId,
        deforms: bool,
    },
}

/// GPU-uploaded `.glb` / `.gltf` model, materials, rig metadata, and precomputed bone lookup tables.
pub struct LoadedGlbModel {
    pub asset_id: AssetId,
    pub path: String,
    pub revision: AssetRevision,
    pub model_id: ModelId,
    pub instanced_models: Vec<ModelId>,
    pub materials: Vec<MaterialId>,
    pub rig: Rig,
    /// `true` iff any `CpuMesh` in `Asset::meshes` has `!mesh.deformation.is_rigid()`.
    pub deforms: bool,
    /// `fnv1a_64(clip_name.as_bytes()) -> clip_index` into `rig.clips`.
    pub clip_by_hash: FxHashMap<u64, usize>,
    /// `fnv1a_64(node_name.as_bytes()) -> node_index` into `rig.nodes`.
    pub node_by_hash: FxHashMap<u64, usize>,
    /// Model-space rest global matrices (`len == rig.nodes.len()`).
    pub rest_node_globals: Vec<Mat4>,
    /// Precomputed inclusive descendant node index lists (`subtree_nodes[root_idx]`) for zero-alloc `mask_root`.
    pub subtree_nodes: Vec<Vec<usize>>,
}

impl LoadedGlbModel {
    fn from_rig_and_ids(
        asset_id: AssetId,
        path: String,
        revision: AssetRevision,
        ids: AssetIds,
        rig: Rig,
        deforms: bool,
    ) -> Self {
        let clip_by_hash = build_clip_hash_map(&rig);
        let node_by_hash = build_node_hash_map(&rig);
        let rest_node_globals = compute_rest_node_globals(&rig);
        let subtree_nodes = build_subtree_nodes(&rig);
        Self {
            asset_id,
            path,
            revision,
            model_id: ids.model,
            instanced_models: ids.instanced,
            materials: ids.materials,
            rig,
            deforms,
            clip_by_hash,
            node_by_hash,
            rest_node_globals,
            subtree_nodes,
        }
    }
}

#[cfg(target_arch = "wasm32")]
struct DecodedBrowserGlb {
    key: GlbKey,
    path: String,
    revision: AssetRevision,
    result: Result<Asset, String>,
}

/// Manages runtime `.glb` / `.gltf` assets uploaded to `sgl_3d::Scene` (`REN-5`, `REN-6`).
pub struct GlbModelRegistry {
    loaded: FxHashMap<GlbKey, LoadedGlbModel>,
    pending_shaders: Vec<GlbKey>,
    failed_revisions: FxHashMap<GlbKey, AssetRevision>,
    #[cfg(target_arch = "wasm32")]
    in_flight_counts: FxHashMap<GlbKey, usize>,
    #[cfg(target_arch = "wasm32")]
    in_flight_total: usize,
    #[cfg(target_arch = "wasm32")]
    latest_requested_revision: FxHashMap<GlbKey, AssetRevision>,
    #[cfg(target_arch = "wasm32")]
    tx: mpsc::Sender<DecodedBrowserGlb>,
    #[cfg(target_arch = "wasm32")]
    rx: mpsc::Receiver<DecodedBrowserGlb>,
}

impl Default for GlbModelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GlbModelRegistry {
    #[must_use]
    pub fn new() -> Self {
        #[cfg(target_arch = "wasm32")]
        let (tx, rx) = mpsc::channel();
        Self {
            loaded: FxHashMap::default(),
            pending_shaders: Vec::new(),
            failed_revisions: FxHashMap::default(),
            #[cfg(target_arch = "wasm32")]
            in_flight_counts: FxHashMap::default(),
            #[cfg(target_arch = "wasm32")]
            in_flight_total: 0,
            #[cfg(target_arch = "wasm32")]
            latest_requested_revision: FxHashMap::default(),
            #[cfg(target_arch = "wasm32")]
            tx,
            #[cfg(target_arch = "wasm32")]
            rx,
        }
    }

    /// Zero-allocation steady-state lookup of an already-loaded `.glb` model (`ARCH-4`).
    #[inline]
    #[must_use]
    pub fn get(&self, id: AssetId) -> Option<&LoadedGlbModel> {
        self.get_variant(GlbKey::plain(id))
    }

    pub(crate) fn variants(&self) -> impl Iterator<Item = (GlbKey, &LoadedGlbModel)> {
        self.loaded.iter().map(|(&key, model)| (key, model))
    }

    pub(crate) fn get_variant(&self, key: GlbKey) -> Option<&LoadedGlbModel> {
        self.loaded.get(&key)
    }

    // Both synchronous and browser uploads, including GLB replacements, converge here
    // before the bridge plans pipelines or renders a camera.
    pub(crate) fn bind_pending_shaders(
        &mut self,
        shaders: &mut ShaderRegistry,
        scene: &mut Scene,
        queue: &wgpu::Queue,
    ) -> Result<(), String> {
        while let Some(&key) = self.pending_shaders.last() {
            shaders.bind_glb_materials(scene, queue, key.shader, &self.loaded[&key].materials)?;
            self.pending_shaders.pop();
        }
        Ok(())
    }

    /// Number of currently loaded `.glb` models.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.loaded.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.loaded.is_empty()
    }

    /// Whether an asynchronous browser decode for `id` is currently in flight (`wasm32` only).
    #[inline]
    #[must_use]
    pub fn is_in_flight(&self, id: AssetId) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.in_flight_counts.keys().any(|key| key.asset == id)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = id;
            false
        }
    }

    /// Total number of asynchronous browser glTF/GLB decode tasks currently in flight (`0` on native).
    #[inline]
    #[must_use]
    pub fn pending_async_count(&self) -> usize {
        #[cfg(target_arch = "wasm32")]
        {
            self.in_flight_total
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            0
        }
    }

    /// Resolve `asset` from the loaded cache, or trigger a lazy load from `assets` on first sight.
    ///
    /// Executes a single `FxHashMap::get` with zero heap allocations and zero filesystem syscalls
    /// in warmed steady state (`ARCH-4`). Failed `(asset, revision)` pairs are cached so missing
    /// or corrupt models never retry disk I/O every frame.
    pub fn get_or_load(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        asset: AssetId,
    ) -> Option<&LoadedGlbModel> {
        self.get_or_load_variant(scene, device, queue, assets, GlbKey::plain(asset))
    }

    pub(crate) fn get_or_load_variant(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        key: GlbKey,
    ) -> Option<&LoadedGlbModel> {
        let asset = key.asset;
        if asset.is_none() {
            return None;
        }
        if self.loaded.contains_key(&key) {
            return self.loaded.get(&key);
        }
        // Fast zero-alloc early exit when the asset path has not been registered in `AssetSource`.
        assets.resolve_path(asset)?;
        let rev = assets.revision(asset);
        if self.failed_revisions.get(&key).copied() == Some(rev) {
            return None;
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let path = assets.resolve_path(asset).unwrap_or_default().to_owned();
            let decoded = match assets.load_bytes(asset) {
                Ok(bytes) => {
                    sgl_3d::asset::load_slice(bytes.as_slice()).map_err(|err| err.to_string())
                }
                Err(err) => Err(err.to_string()),
            };
            let rev_after = assets.revision(asset);
            match decoded {
                Ok(asset_data) => {
                    match admit_new_asset(scene, device, queue, asset, path, rev_after, asset_data)
                    {
                        Ok(loaded) => {
                            self.failed_revisions.remove(&key);
                            self.loaded.insert(key, loaded);
                            if !key.shader.is_none() {
                                self.pending_shaders.push(key);
                            }
                            self.loaded.get(&key)
                        }
                        Err(err) => {
                            log::warn!("GlbModelRegistry: failed admitting {asset:?}: {err}");
                            self.failed_revisions.insert(key, rev_after);
                            None
                        }
                    }
                }
                Err(err) => {
                    log::warn!("GlbModelRegistry: failed loading {asset:?}: {err}");
                    self.failed_revisions.insert(key, rev_after);
                    None
                }
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = queue;
            if self.in_flight_counts.contains_key(&key) {
                return None;
            }
            let path = assets.resolve_path(asset).unwrap_or_default().to_owned();
            let owned = match assets.load_bytes(asset) {
                Ok(bytes) => bytes.into_owned(),
                Err(err) => {
                    let rev_after = assets.revision(asset);
                    log::warn!("GlbModelRegistry: failed reading {asset:?}: {err}");
                    self.failed_revisions.insert(key, rev_after);
                    return None;
                }
            };
            let rev_after = assets.revision(asset);
            self.spawn_browser_decode(
                key,
                path,
                rev_after,
                owned,
                crate::materials::baseline_ray_storage(scene, device),
            );
            None
        }
    }

    /// Deterministically load `asset` asynchronously (`load_slice_in_browser` on `wasm32`,
    /// `load_slice` on native) and admit it into `scene`, returning its `ModelId`.
    pub async fn load_async(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        asset: AssetId,
    ) -> Result<ModelId, String> {
        self.load_variant_async(scene, device, queue, assets, GlbKey::plain(asset))
            .await
    }

    pub(crate) async fn load_variant_async(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        key: GlbKey,
    ) -> Result<ModelId, String> {
        let asset = key.asset;
        if asset.is_none() {
            return Err("cannot load AssetId::NONE".to_string());
        }
        if let Some(existing) = self.loaded.get(&key) {
            return Ok(existing.model_id);
        }
        let path = assets
            .resolve_path(asset)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("AssetId({:#x})", asset.0));
        let owned = assets
            .load_bytes(asset)
            .map(|b| b.into_owned())
            .map_err(|err| err.to_string())?;
        let rev_after = assets.revision(asset);

        #[cfg(not(target_arch = "wasm32"))]
        let asset_data = sgl_3d::asset::load_slice(&owned).map_err(|err| err.to_string())?;
        #[cfg(target_arch = "wasm32")]
        let asset_data = decode_browser_model(
            &owned,
            crate::materials::baseline_ray_storage(scene, device),
        )
        .await?;

        let loaded = admit_new_asset(scene, device, queue, asset, path, rev_after, asset_data)?;
        let model_id = loaded.model_id;
        self.failed_revisions.remove(&key);
        self.loaded.insert(key, loaded);
        if !key.shader.is_none() {
            self.pending_shaders.push(key);
        }
        Ok(model_id)
    }

    /// Hot-reload any dirty `.glb` / `.gltf` assets currently loaded in this registry (`PROJ-3`, `PROJ-5`).
    ///
    /// Replaces geometry and materials in-place via `Scene::set_model` while preserving `ModelId`.
    /// On read, parse, or upload errors, logs a warning and keeps the previously live model intact.
    #[allow(clippy::too_many_arguments)]
    pub fn reload_dirty<F>(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        dirty: &[AssetId],
        mut on_event: F,
    ) where
        F: FnMut(&mut Scene, &wgpu::Device, &wgpu::Queue, GlbReloadEvent),
    {
        self.failed_revisions
            .retain(|key, _| !dirty.contains(&key.asset));
        let keys = self.loaded.keys();
        // An edit can arrive before a browser's initial decode finishes. Supersede that
        // request too, while scheduling each resident variant only once.
        #[cfg(target_arch = "wasm32")]
        let keys = keys.chain(
            self.in_flight_counts
                .keys()
                .filter(|key| !self.loaded.contains_key(key)),
        );
        let variants: Vec<_> = keys
            .copied()
            .filter(|key| dirty.contains(&key.asset))
            .collect();
        for key in variants {
            let asset = key.asset;
            let path = assets
                .resolve_path(asset)
                .map(str::to_owned)
                .or_else(|| self.loaded.get(&key).map(|model| model.path.clone()))
                .unwrap_or_default();

            #[cfg(not(target_arch = "wasm32"))]
            {
                let decoded = match assets.load_bytes(asset) {
                    Ok(bytes) => {
                        sgl_3d::asset::load_slice(bytes.as_slice()).map_err(|err| err.to_string())
                    }
                    Err(err) => Err(err.to_string()),
                };
                let rev_after = assets.revision(asset);
                match decoded {
                    Ok(new_asset) => {
                        let existing = self.loaded.get_mut(&key).expect("checked above");
                        match replace_loaded_asset(
                            scene,
                            device,
                            queue,
                            existing,
                            path,
                            rev_after,
                            new_asset,
                            &mut on_event,
                        ) {
                            Ok((model_id, deforms)) => {
                                if !key.shader.is_none() {
                                    self.pending_shaders.push(key);
                                }
                                on_event(
                                    scene,
                                    device,
                                    queue,
                                    GlbReloadEvent::Reloaded {
                                        asset,
                                        shader: key.shader,
                                        model_id,
                                        deforms,
                                    },
                                );
                            }
                            Err(err) => {
                                log::warn!(
                                    "GlbModelRegistry: set_model hot-reload failed for {asset:?} (keeping previous model): {err}"
                                );
                                self.failed_revisions.insert(key, rev_after);
                            }
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "GlbModelRegistry: failed decoding hot-reloaded {asset:?} (keeping previous model): {err}"
                        );
                        self.failed_revisions.insert(key, rev_after);
                    }
                }
            }

            #[cfg(target_arch = "wasm32")]
            {
                let _ = (&mut on_event, queue);
                let owned = match assets.load_bytes(asset) {
                    Ok(bytes) => bytes.into_owned(),
                    Err(err) => {
                        let rev_after = assets.revision(asset);
                        log::warn!(
                            "GlbModelRegistry: failed reading hot-reloaded {asset:?} (keeping previous model): {err}"
                        );
                        self.failed_revisions.insert(key, rev_after);
                        self.latest_requested_revision.insert(key, rev_after);
                        continue;
                    }
                };
                let rev_after = assets.revision(asset);
                self.spawn_browser_decode(
                    key,
                    path,
                    rev_after,
                    owned,
                    crate::materials::baseline_ray_storage(scene, device),
                );
            }
        }
    }

    /// Non-blockingly drain completed browser `load_slice_in_browser` tasks and admit or hot-reload
    /// them into `scene` (`wasm32` only; zero-alloc no-op when no decode is in flight).
    #[cfg(target_arch = "wasm32")]
    pub fn flush_async_loads<F>(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut on_event: F,
    ) where
        F: FnMut(&mut Scene, &wgpu::Device, &wgpu::Queue, GlbReloadEvent),
    {
        if self.in_flight_total == 0 {
            return;
        }
        while let Ok(decoded) = self.rx.try_recv() {
            self.in_flight_total = self.in_flight_total.saturating_sub(1);
            if let Some(count) = self.in_flight_counts.get_mut(&decoded.key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.in_flight_counts.remove(&decoded.key);
                }
            }
            if self
                .latest_requested_revision
                .get(&decoded.key)
                .is_some_and(|&latest| decoded.revision < latest)
            {
                continue;
            }
            match decoded.result {
                Ok(asset_data) => {
                    if let Some(existing) = self.loaded.get_mut(&decoded.key) {
                        match replace_loaded_asset(
                            scene,
                            device,
                            queue,
                            existing,
                            decoded.path,
                            decoded.revision,
                            asset_data,
                            &mut on_event,
                        ) {
                            Ok((model_id, deforms)) => {
                                self.failed_revisions.remove(&decoded.key);
                                if !decoded.key.shader.is_none() {
                                    self.pending_shaders.push(decoded.key);
                                }
                                on_event(
                                    scene,
                                    device,
                                    queue,
                                    GlbReloadEvent::Reloaded {
                                        asset: decoded.key.asset,
                                        shader: decoded.key.shader,
                                        model_id,
                                        deforms,
                                    },
                                );
                            }
                            Err(err) => {
                                log::warn!(
                                    "GlbModelRegistry: async set_model hot-reload failed for {:?}: {err}",
                                    decoded.key
                                );
                                self.failed_revisions.insert(decoded.key, decoded.revision);
                            }
                        }
                    } else {
                        match admit_new_asset(
                            scene,
                            device,
                            queue,
                            decoded.key.asset,
                            decoded.path,
                            decoded.revision,
                            asset_data,
                        ) {
                            Ok(loaded) => {
                                let model_id = loaded.model_id;
                                let deforms = loaded.deforms;
                                self.failed_revisions.remove(&decoded.key);
                                if !decoded.key.shader.is_none() {
                                    self.pending_shaders.push(decoded.key);
                                }
                                self.loaded.insert(decoded.key, loaded);
                                on_event(
                                    scene,
                                    device,
                                    queue,
                                    GlbReloadEvent::Reloaded {
                                        asset: decoded.key.asset,
                                        shader: decoded.key.shader,
                                        model_id,
                                        deforms,
                                    },
                                );
                            }
                            Err(err) => {
                                log::warn!(
                                    "GlbModelRegistry: async admit failed for {:?}: {err}",
                                    decoded.key
                                );
                                self.failed_revisions.insert(decoded.key, decoded.revision);
                            }
                        }
                    }
                }
                Err(err) => {
                    log::warn!(
                        "GlbModelRegistry: async browser glTF decode failed for {:?}: {err}",
                        decoded.key
                    );
                    self.failed_revisions.insert(decoded.key, decoded.revision);
                }
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn_browser_decode(
        &mut self,
        key: GlbKey,
        path: String,
        revision: AssetRevision,
        bytes: Vec<u8>,
        baseline: bool,
    ) {
        self.in_flight_total = self.in_flight_total.saturating_add(1);
        *self.in_flight_counts.entry(key).or_insert(0) += 1;
        self.latest_requested_revision
            .entry(key)
            .and_modify(|latest| {
                if revision > *latest {
                    *latest = revision;
                }
            })
            .or_insert(revision);
        let tx = self.tx.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = decode_browser_model(&bytes, baseline).await;
            let _ = tx.send(DecodedBrowserGlb {
                key,
                path,
                revision,
                result,
            });
        });
    }
}

#[cfg(target_arch = "wasm32")]
async fn decode_browser_model(bytes: &[u8], baseline: bool) -> Result<Asset, String> {
    if baseline {
        // Opaque browser bitmaps cannot be shared by content or filtered on the CPU.
        sgl_3d::asset::load_slice(bytes)
    } else {
        sgl_3d::asset::load_slice_in_browser(bytes, sgl_3d::asset::LoadOptions::default()).await
    }
    .map_err(|err| err.to_string())
}

fn admit_new_asset(
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    asset_id: AssetId,
    path: String,
    revision: AssetRevision,
    mut asset_data: Asset,
) -> Result<LoadedGlbModel, String> {
    crate::materials::fit_decoded_maps(
        scene,
        device,
        &asset_data.materials,
        &mut asset_data.images,
    )?;
    let deforms = asset_data.meshes.iter().any(|m| !m.deformation.is_rigid());
    let rig = std::mem::take(&mut asset_data.rig);
    let ids = scene
        .add_asset(device, queue, asset_data)
        .map_err(|err| format!("Scene::add_asset failed: {err}"))?;
    Ok(LoadedGlbModel::from_rig_and_ids(
        asset_id, path, revision, ids, rig, deforms,
    ))
}

#[allow(clippy::too_many_arguments)]
fn replace_loaded_asset<F>(
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    existing: &mut LoadedGlbModel,
    path: String,
    revision: AssetRevision,
    mut new_asset: Asset,
    on_event: &mut F,
) -> Result<(ModelId, bool), String>
where
    F: FnMut(&mut Scene, &wgpu::Device, &wgpu::Queue, GlbReloadEvent),
{
    if new_asset
        .meshes
        .iter()
        .any(|m| m.material >= new_asset.materials.len())
    {
        return Err("glTF mesh references out-of-range material index".to_string());
    }

    crate::materials::fit_decoded_maps(scene, device, &new_asset.materials, &mut new_asset.images)?;
    let new_deforms = new_asset.meshes.iter().any(|m| !m.deformation.is_rigid());
    let new_rig = std::mem::take(&mut new_asset.rig);
    let new_materials = scene
        .add_materials(device, queue, &new_asset.materials, &new_asset.images)
        .map_err(|err| format!("Scene::add_materials failed: {err}"))?;

    let model_meshes: Vec<ModelMesh> = new_asset
        .meshes
        .into_iter()
        .map(|mesh| ModelMesh {
            vertices: mesh.vertices,
            indices: mesh.indices,
            material: new_materials[mesh.material],
            deformation: mesh.deformation,
        })
        .collect();

    let prepared = match PreparedModel::with_options(
        model_meshes,
        PreparedModelOptions {
            ray_data: scene.ray_data(),
        },
    ) {
        Ok(prepared) => prepared,
        Err(err) => {
            for &mat in &new_materials {
                let _ = scene.remove_material(mat);
            }
            return Err(format!("PreparedModel::with_options failed: {err}"));
        }
    };

    let model_id = existing.model_id;
    if new_deforms {
        on_event(
            scene,
            device,
            queue,
            GlbReloadEvent::BeforeDeformingSetModel { model_id },
        );
    }

    let set_res = scene.set_model(device, queue, model_id, prepared);

    if new_deforms {
        on_event(
            scene,
            device,
            queue,
            GlbReloadEvent::AfterDeformingSetModel {
                model_id,
                succeeded: set_res.is_ok(),
            },
        );
    }

    if let Err(err) = set_res {
        for &mat in &new_materials {
            let _ = scene.remove_material(mat);
        }
        return Err(format!("Scene::set_model failed: {err}"));
    }

    // Release any superseded instanced models and old materials now that `set_model` unbound them.
    let old_instanced = std::mem::take(&mut existing.instanced_models);
    for m in old_instanced {
        let _ = scene.remove_model(m);
    }
    let old_materials = std::mem::replace(&mut existing.materials, new_materials);
    for m in old_materials {
        on_event(scene, device, queue, GlbReloadEvent::RetiringMaterial(m));
        let _ = scene.remove_material(m);
    }

    existing.path = path;
    existing.revision = revision;
    existing.deforms = new_deforms;
    existing.clip_by_hash = build_clip_hash_map(&new_rig);
    existing.node_by_hash = build_node_hash_map(&new_rig);
    existing.rest_node_globals = compute_rest_node_globals(&new_rig);
    existing.subtree_nodes = build_subtree_nodes(&new_rig);
    existing.rig = new_rig;

    Ok((model_id, new_deforms))
}

fn build_clip_hash_map(rig: &Rig) -> FxHashMap<u64, usize> {
    let mut map = FxHashMap::default();
    for (idx, clip) in rig.clips.iter().enumerate() {
        if let Some(name) = clip.name.as_deref()
            && !name.is_empty()
        {
            map.entry(fnv1a_64(name.as_bytes())).or_insert(idx);
        }
    }
    map
}

fn build_node_hash_map(rig: &Rig) -> FxHashMap<u64, usize> {
    let mut map = FxHashMap::default();
    for (idx, node) in rig.nodes.iter().enumerate() {
        if let Some(name) = node.name.as_deref()
            && !name.is_empty()
        {
            map.entry(fnv1a_64(name.as_bytes())).or_insert(idx);
        }
    }
    map
}

fn compute_rest_node_globals(rig: &Rig) -> Vec<Mat4> {
    let n = rig.nodes.len();
    let mut globals = vec![Mat4::IDENTITY; n];
    let mut ready = vec![false; n];
    let mut chain = Vec::with_capacity(n.min(32));

    for start in 0..n {
        if ready[start] {
            continue;
        }
        chain.clear();
        let mut at = start;
        let mut above = Mat4::IDENTITY;
        loop {
            if ready[at] {
                above = globals[at];
                break;
            }
            chain.push(at);
            match rig.nodes[at].parent {
                Some(parent) if parent < n && chain.len() < n => at = parent,
                _ => break,
            }
        }
        for &node in chain.iter().rev() {
            above *= rig.nodes[node].rest.matrix();
            globals[node] = above;
            ready[node] = true;
        }
    }
    globals
}

fn build_subtree_nodes(rig: &Rig) -> Vec<Vec<usize>> {
    let n = rig.nodes.len();
    let mut subtrees = vec![Vec::new(); n];
    let mut visited = vec![false; n];

    for node in 0..n {
        visited.fill(false);
        let mut at = node;
        let mut steps = 0;
        while at < n && !visited[at] && steps < n {
            visited[at] = true;
            subtrees[at].push(node);
            steps += 1;
            match rig.nodes[at].parent {
                Some(parent) if parent < n => at = parent,
                _ => break,
            }
        }
    }
    subtrees
}
