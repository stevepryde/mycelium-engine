//! `DecalImage` atlas registry, startup pre-warming, and two-phase hot-reload retirement (`REN-7`, `ARCH-4`).
//!
//! Shared between [`mycelium_api::Decal3d`] projections and [`mycelium_api::PointSpotLight3d::cookie`] gobos.

use glam::Vec3;
use mycelium_schema::AssetId;
use rustc_hash::FxHashMap;
use sgl_3d::{Decal, DecalId, DecalImageId, Scene, SceneError};

use crate::asset_source::{AssetRevision, AssetSource};

/// Sampling mode(s) to pre-pack into SGL3D's decal atlas during startup pre-warming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecalSamplingMask {
    /// Base color decal or spotlight cookie (`Sampling::Color`).
    Color,
    /// Normal or metallic-roughness decal map (`Sampling::Data`).
    Data,
    /// Pre-pack both color and data sampling rects.
    ColorAndData,
}

#[derive(Clone, Copy, Debug)]
struct DecalImageEntry {
    id: DecalImageId,
    revision: AssetRevision,
}

/// Manages `AssetId` -> `sgl_3d::DecalImageId` shared by `Decal3d` and `PointSpotLight3d.cookie`.
#[derive(Default)]
pub struct DecalAtlasRegistry {
    entries: FxHashMap<AssetId, DecalImageEntry>,
    failed_revisions: FxHashMap<AssetId, AssetRevision>,
    /// Old `DecalImageId`s waiting for decals/lights to rebind before `Scene::remove_decal_image`.
    pending_retire: Vec<DecalImageId>,
    /// Temporary zero-alpha bootstrap decals removed right after the first atlas upload (`compile` or `render`).
    bootstrap_decals: Vec<DecalId>,
}

impl DecalAtlasRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up an already-loaded `DecalImageId` without triggering I/O.
    #[must_use]
    pub fn get(&self, asset: AssetId) -> Option<DecalImageId> {
        self.entries.get(&asset).map(|e| e.id)
    }

    /// Number of currently loaded decal/cookie images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Preload decal/cookie images and spawn invisible bootstrap decals so the next
    /// `Renderer::compile` or `Renderer::render` uploads the mipmapped atlas once, avoiding
    /// mid-gameplay atlas repacks (`ARCH-4`).
    pub fn preload_and_prewarm(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        specs: &[(AssetId, DecalSamplingMask)],
    ) -> Result<(), String> {
        for &(asset, mask) in specs {
            if asset.is_none() {
                continue;
            }
            let image_id = self
                .load_or_get_strict(scene, assets, asset)
                .map_err(|e| format!("prewarm decal image {asset:?}: {e}"))?;

            let mut decal = Decal::new(image_id);
            decal.size = Vec3::splat(0.01);
            decal.color = [0.0; 4];
            if matches!(
                mask,
                DecalSamplingMask::Data | DecalSamplingMask::ColorAndData
            ) {
                decal.normal = Some(image_id);
            }
            let bootstrap_id = scene
                .add_decal(device, queue, decal)
                .map_err(|e| format!("prewarm bootstrap decal failed: {e}"))?;
            self.bootstrap_decals.push(bootstrap_id);
        }
        Ok(())
    }

    /// Resolve `asset` to a `DecalImageId`, lazily loading from `assets` on first sight.
    ///
    /// Caches failed `(asset, revision)` pairs so missing/corrupt assets never retry disk I/O every frame.
    pub fn resolve_or_load(
        &mut self,
        scene: &mut Scene,
        assets: &mut AssetSource,
        asset: AssetId,
    ) -> Option<DecalImageId> {
        if asset.is_none() {
            return None;
        }
        if let Some(entry) = self.entries.get(&asset) {
            return Some(entry.id);
        }
        // Fast zero-alloc early return when the asset path has not yet been registered into
        // `AssetSource`; avoids both per-frame error formatting and poisoning `failed_revisions`.
        if assets.resolve_path(asset).is_none() {
            return None;
        }
        let rev = assets.revision(asset);
        if self.failed_revisions.get(&asset).copied() == Some(rev) {
            return None;
        }
        match self.load_or_get_strict(scene, assets, asset) {
            Ok(id) => Some(id),
            Err(err) => {
                log::warn!("DecalAtlasRegistry: failed loading {asset:?}: {err}");
                self.failed_revisions.insert(asset, rev);
                None
            }
        }
    }

    /// Hot-reload any dirty `AssetId`s currently tracked by the decal atlas.
    ///
    /// Inserts the new `DecalImageId` and queues the previous `DecalImageId` in `pending_retire`
    /// so `sync_decals` / `sync_point_spot_lights` rebind before `Scene::remove_decal_image` runs.
    pub fn reload_dirty(&mut self, scene: &mut Scene, assets: &mut AssetSource, dirty: &[AssetId]) {
        for &asset in dirty {
            self.failed_revisions.remove(&asset);
            let Some(existing) = self.entries.get(&asset).copied() else {
                continue;
            };
            let new_rev = assets.revision(asset);
            if new_rev == existing.revision {
                continue;
            }
            match assets.load_sgl3d_image(asset) {
                Ok(img) => match scene.add_decal_image(img) {
                    Ok(new_id) => {
                        self.entries.insert(
                            asset,
                            DecalImageEntry {
                                id: new_id,
                                revision: new_rev,
                            },
                        );
                        self.pending_retire.push(existing.id);
                    }
                    Err(err) => {
                        log::warn!(
                            "DecalAtlasRegistry: add_decal_image failed on hot-reload of {asset:?}: {err}"
                        );
                    }
                },
                Err(err) => {
                    log::warn!("DecalAtlasRegistry: failed hot-reloading image {asset:?}: {err}");
                }
            }
        }
    }

    /// Remove temporary pre-warm bootstrap decals and retire superseded `DecalImageId`s once
    /// decals and lights have rebound to the new image IDs.
    pub fn retire_bootstrap_and_stale(&mut self, scene: &mut Scene) {
        for decal_id in self.bootstrap_decals.drain(..) {
            let _ = scene.remove_decal(decal_id);
        }
        if !self.pending_retire.is_empty() {
            self.pending_retire.retain(|&old_id| {
                match scene.remove_decal_image(old_id) {
                    Ok(()) | Err(SceneError::UnknownDecalImage) => false,
                    // Still referenced until next sync pass rebinds; retry next frame.
                    Err(SceneError::DecalImageInUse) => true,
                    Err(_) => false,
                }
            });
        }
    }

    fn load_or_get_strict(
        &mut self,
        scene: &mut Scene,
        assets: &mut AssetSource,
        asset: AssetId,
    ) -> Result<DecalImageId, String> {
        if let Some(entry) = self.entries.get(&asset) {
            return Ok(entry.id);
        }
        let img = assets.load_sgl3d_image(asset).map_err(|e| e.to_string())?;
        let rev = assets.revision(asset);
        let id = scene
            .add_decal_image(img)
            .map_err(|e| format!("Scene::add_decal_image failed: {e}"))?;
        self.entries
            .insert(asset, DecalImageEntry { id, revision: rev });
        self.failed_revisions.remove(&asset);
        Ok(id)
    }
}
