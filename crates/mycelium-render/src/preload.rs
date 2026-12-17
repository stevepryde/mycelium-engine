//! Upfront scene asset preloading and `LoadingGate` pipeline pre-warming (`REN-8`, `ARCH-4`).
//!
//! Reads [`PreloadAsset3d`] entities declared by game logic during level load so models,
//! custom WGSL surface shaders, decal atlas pages, PBR materials, particle pipelines, and
//! audio clips are decoded, uploaded, and compiled before gameplay begins.

use glam::{Mat4, Vec3};
use mycelium_api::{Component, PreloadAsset3d, PreloadAssetKind3d, WorldHost};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ComponentId};
use rustc_hash::FxHashSet;
use sgl_3d::{Decal, DecalId, DecalImageId, InstanceId, InstanceState, Mobility, ModelId, Scene};

use crate::{
    asset_source::AssetSource,
    audio::AudioBridge,
    decal_atlas::{DecalAtlasRegistry, DecalSamplingMask},
    extract_particles::Particles,
    glb_loader::{GlbKey, GlbModelRegistry},
    materials::PbrMaterialRegistry,
    shaders::ShaderRegistry,
};

#[cfg(target_arch = "wasm32")]
const AUDIO_PRELOADS_PER_FRAME: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const AUDIO_PRELOADS_PER_FRAME: usize = 24;

#[derive(Default)]
pub(crate) struct PreloadState {
    comp_id: Option<ComponentId>,
    entries_scratch: Vec<PreloadAsset3d>,
    pinned_materials_scratch: Vec<AssetId>,
    /// Models that have already been bootstrapped during the current `LoadingGate` pass.
    /// Cleared on `retire_bootstraps` so subsequent level loads or settings transitions re-warm
    /// every preloaded model against the new `LitConstants` / environment / graphics specialization.
    compiled_models: FxHashSet<ModelId>,
    bootstrap_instances: Vec<InstanceId>,
    /// Decal `(asset, kind)` pairs already bootstrapped during the current `LoadingGate` pass.
    /// Cleared on `retire_bootstraps` so every new level load packs its full combat + authored
    /// decal set together into SGL's atlas instead of letting static decals evict combat decals.
    prewarmed_decals: FxHashSet<(AssetId, u32)>,
    /// Dormant zero-alpha decal kept off-view while a scene declares `PreloadAsset3d::Decal*`,
    /// keeping SGL's `decals_enabled` pipeline specialization stable across `LoadingGate`, frame 0,
    /// and the first dynamically spawned combat decal (bullet hole, scorch, blood).
    decal_anchor: Option<(AssetId, DecalId, DecalImageId)>,
    queued_audio: FxHashSet<AssetId>,
    pending_audio: Vec<AssetId>,
    particle_warmup_active: bool,
    added_bootstrap_this_frame: bool,
}

impl PreloadState {
    pub fn has_pending_work(&self) -> bool {
        !self.pending_audio.is_empty() || self.added_bootstrap_this_frame
    }

    pub fn clear_added_bootstrap(&mut self) {
        self.added_bootstrap_this_frame = false;
    }

    /// Extract [`PreloadAsset3d`] requests from `world`, load requested GLBs, decals, materials,
    /// and audio clips, and (while `loading_gate` is active) attach temporary tiny bootstrap
    /// instances in front of the camera so SGL's planning pass compiles every model/shader pipeline.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_and_warm(
        &mut self,
        world: &World,
        camera: &sgl_3d::Camera,
        loading_gate: bool,
        drain_all_audio: bool,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &mut AssetSource,
        glb_models: &mut GlbModelRegistry,
        shaders: &mut ShaderRegistry,
        decal_atlas: &mut DecalAtlasRegistry,
        materials: &mut PbrMaterialRegistry,
        default_terrain_material: sgl_3d::MaterialId,
        audio: &mut AudioBridge,
        particles: &Particles,
    ) -> Result<(), String> {
        self.added_bootstrap_this_frame = false;
        let cid = match self.comp_id {
            Some(cid) => cid,
            None => {
                let Some(cid) = world.component_id_by_slug(PreloadAsset3d::SCHEMA.slug) else {
                    return Ok(());
                };
                self.comp_id = Some(cid);
                cid
            }
        };

        self.entries_scratch.clear();
        self.pinned_materials_scratch.clear();
        let sz = PreloadAsset3d::SCHEMA.size;
        world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
            for row in 0..entities.len() {
                let entry = PreloadAsset3d::read_component_bytes(&cols[0][row * sz..(row + 1) * sz]);
                if !entry.asset.is_none() {
                    self.entries_scratch.push(entry);
                }
            }
        });

        // Anchor bootstrap instances cleanly inside the active view frustum during LoadingGate.
        let v = camera.view;
        let forward = -Vec3::new(v.x_axis.z, v.y_axis.z, v.z_axis.z).normalize_or(Vec3::NEG_Z);
        let bootstrap_pos = camera.eye + forward * 2.5;
        let bootstrap_pose = Mat4::from_scale_rotation_translation(
            Vec3::splat(0.01),
            glam::Quat::IDENTITY,
            bootstrap_pos,
        );

        let mut loaded_any_shader_model = false;
        let mut first_decal_asset: Option<AssetId> = None;

        for idx in 0..self.entries_scratch.len() {
            let entry = self.entries_scratch[idx];
            match PreloadAssetKind3d::from_u32(entry.kind) {
                PreloadAssetKind3d::Model => {
                    let key = GlbKey {
                        asset: entry.asset,
                        shader: entry.shader,
                    };
                    let was_loaded = glb_models.get_variant(key).is_some();
                    if let Some(loaded) =
                        glb_models.get_or_load_variant(scene, device, queue, assets, key)
                    {
                        if !was_loaded && !entry.shader.is_none() {
                            loaded_any_shader_model = true;
                        }
                        let model_id = loaded.model_id;
                        if loading_gate && self.compiled_models.insert(model_id) {
                            let state = InstanceState {
                                model: model_id,
                                pose: bootstrap_pose,
                                visible: true,
                                capture_visible: true,
                            };
                            if let Ok(inst_id) =
                                scene.add_instance(device, queue, state, Mobility::Moving)
                            {
                                self.bootstrap_instances.push(inst_id);
                                self.added_bootstrap_this_frame = true;
                            }
                        }
                    }
                }
                PreloadAssetKind3d::DecalColor
                | PreloadAssetKind3d::DecalData
                | PreloadAssetKind3d::DecalColorAndData => {
                    if first_decal_asset.is_none() {
                        first_decal_asset = Some(entry.asset);
                    }
                    let key = (entry.asset, entry.kind);
                    if loading_gate && self.prewarmed_decals.insert(key) {
                        let mask = match PreloadAssetKind3d::from_u32(entry.kind) {
                            PreloadAssetKind3d::DecalData => DecalSamplingMask::Data,
                            PreloadAssetKind3d::DecalColorAndData => DecalSamplingMask::ColorAndData,
                            _ => DecalSamplingMask::Color,
                        };
                        if let Err(err) = decal_atlas.preload_and_prewarm(
                            scene,
                            device,
                            queue,
                            assets,
                            &[(entry.asset, mask)],
                        ) {
                            log::warn!("PreloadAsset3d decal {:?}: {err}", entry.asset);
                        }
                        self.added_bootstrap_this_frame = true;
                    } else if decal_atlas.get(entry.asset).is_none() {
                        let _ = decal_atlas.resolve_or_load(scene, assets, entry.asset);
                    }
                }
                PreloadAssetKind3d::Material => {
                    self.pinned_materials_scratch.push(entry.asset);
                    if let Err(err) = materials.preload_material(
                        assets,
                        scene,
                        device,
                        queue,
                        entry.asset,
                        default_terrain_material,
                    ) {
                        log::warn!("PreloadAsset3d material {:?}: {err}", entry.asset);
                    }
                }
                PreloadAssetKind3d::Audio => {
                    if audio.clip_load_count(entry.asset) == 0
                        && self.queued_audio.insert(entry.asset)
                    {
                        self.pending_audio.push(entry.asset);
                    }
                }
            }
        }

        // Maintain one off-view zero-alpha decal anchor while this scene declares dynamic decal
        // preloads so SGL never toggles `decals_enabled` off after `LoadingGate` or back on at the
        // first gunshot/explosion.
        match first_decal_asset.and_then(|asset| decal_atlas.get(asset).map(|img| (asset, img))) {
            Some((asset, image_id)) => {
                let needs_update = self
                    .decal_anchor
                    .is_none_or(|(a, _, img)| a != asset || img != image_id);
                if needs_update {
                    if let Some((_, old_id, _)) = self.decal_anchor.take() {
                        let _ = scene.remove_decal(old_id);
                    }
                    let mut anchor = Decal::new(image_id);
                    anchor.position = Vec3::new(0.0, -10_000.0, 0.0);
                    anchor.size = Vec3::splat(0.001);
                    anchor.color = [0.0; 4];
                    if let Ok(decal_id) = scene.add_decal(device, queue, anchor) {
                        self.decal_anchor = Some((asset, decal_id, image_id));
                        if loading_gate {
                            self.added_bootstrap_this_frame = true;
                        }
                    }
                }
            }
            None => {
                if let Some((_, old_id, _)) = self.decal_anchor.take() {
                    let _ = scene.remove_decal(old_id);
                }
            }
        }

        materials.set_pinned_materials(self.pinned_materials_scratch.iter().copied());

        if loaded_any_shader_model {
            glb_models.bind_pending_shaders(shaders, scene, queue)?;
        }

        if loading_gate && !self.particle_warmup_active && particles.warmup_idle_pool(scene) {
            self.particle_warmup_active = true;
            self.added_bootstrap_this_frame = true;
        }

        if !self.pending_audio.is_empty() {
            let budget = if drain_all_audio {
                self.pending_audio.len()
            } else {
                AUDIO_PRELOADS_PER_FRAME
            };
            let take = self.pending_audio.len().min(budget);
            for clip in self.pending_audio.drain(..take) {
                let _ = audio.preload_clip(clip, assets);
            }
        }

        Ok(())
    }

    /// Remove all temporary `LoadingGate` bootstrap model instances, clear per-gate model
    /// bootstrap deduplication so future level loads / tier changes re-warm against the new
    /// scene specialization, and reset any warmed idle particle pool.
    pub fn retire_bootstraps(&mut self, scene: &mut Scene, particles: &mut Particles) {
        for inst in self.bootstrap_instances.drain(..) {
            let _ = scene.remove_instance(inst);
        }
        self.compiled_models.clear();
        self.prewarmed_decals.clear();
        if self.particle_warmup_active {
            particles.reset_after_warmup(scene);
            self.particle_warmup_active = false;
        }
        self.added_bootstrap_this_frame = false;
    }

    /// Clear cached preload flags when assets are invalidated/reloaded so updates re-warm cleanly.
    pub fn invalidate_assets(&mut self, dirty: &[AssetId]) {
        for &asset in dirty {
            self.queued_audio.remove(&asset);
            self.prewarmed_decals.retain(|&(id, _)| id != asset);
        }
    }

    /// Clear compiled model cache when a shader or model reloads so its pipelines re-warm.
    pub fn invalidate_model(&mut self, model_id: ModelId) {
        self.compiled_models.remove(&model_id);
    }
}
