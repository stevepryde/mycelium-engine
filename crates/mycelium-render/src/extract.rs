//! Zero-steady-state-allocation ECS -> `sgl_3d::Scene` + `FrameInput` extractor (`REN-5`..`REN-7`, `REN-10`).

use glam::{Mat4, Vec3, Vec4};
use mycelium_api::{
    AnimationState3d, BoneAttachment3d, BonePose3d, Camera3d, Component, Decal3d,
    DirectionalLight3d, Environment3d, Glow3d, GraphicsSettings3d, LiveSpecularProbe3d, Mesh3d,
    PointSpotLight3d, WorldHost, WorldPos3d, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{
    AssetId, ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId, SymbolId, fnv1a_64,
};
use rustc_hash::FxHashMap;
use sgl_3d::settings::{DynamicGiQuality, Settings};
use sgl_3d::timing::GpuTiming;
use sgl_3d::{
    Camera, FrameInput, InstanceId, InstanceState, MaterialOverride, Mobility, ModelId, Renderer,
    Scene, ShaderId, View,
};

use crate::asset_source::AssetSource;
use crate::decal_atlas::DecalAtlasRegistry;
use crate::deform::{DeformationDirtyTracker, PoseAnimator};
use crate::extract_effects::{
    EffectsExtractorState, step_live_probe_refreshes, sync_decals, sync_glows, sync_live_probes,
};
use crate::glb_loader::{GlbKey, GlbModelRegistry, GlbReloadEvent, LoadedGlbModel};
use crate::lighting::{
    TrackedLight, build_frame_input, extract_environment, extract_graphics_settings,
    extract_primary_camera, material_override_for, primary_camera, sync_point_spot_lights,
};
use crate::origin::{FloatingOriginTracker, PoseInterpolator, normalize_quat_or_identity};
use crate::primitives::BuiltinPrimitiveModels;

#[derive(Clone, Copy, Debug)]
struct TrackedInstance {
    instance_id: InstanceId,
    mobility: Mobility,
    is_deforming: bool,
    prev_wt: WorldTransform3d,
    curr_wt: WorldTransform3d,
    last_raw_wt: WorldTransform3d,
    last_submitted_pose: Mat4,
    last_mesh: Mesh3d,
    last_entity_visible: bool,
    last_model: ModelId,
    last_override: MaterialOverride,
    last_shader_data: [f32; 4],
    seen_mark: u64,
}

#[derive(Clone, Copy, Debug)]
struct DetachedStaticInstance {
    entity: EntityId,
    lineage: LineageId,
    state: InstanceState,
    override_val: MaterialOverride,
    shader_data: [f32; 4],
}

#[derive(Clone, Copy, Debug, Default)]
struct CachedComponentIds {
    world_transform: Option<ComponentId>,
    mesh: Option<ComponentId>,
    anim_state: Option<ComponentId>,
    bone_attachment: Option<ComponentId>,
    camera: Option<ComponentId>,
    dir_light: Option<ComponentId>,
    point_spot_light: Option<ComponentId>,
    environment: Option<ComponentId>,
    graphics_settings: Option<ComponentId>,
    decal: Option<ComponentId>,
    live_probe: Option<ComponentId>,
    glow: Option<ComponentId>,
}

// Move the live map here for the duration of a seek session. A preview may
// even despawn an entity or change its model without losing its live cursor.
struct HistoryPoses {
    live: FxHashMap<EntityId, PoseAnimator>,
    seconds_back: f64,
}

impl HistoryPoses {
    fn sample(&self, entity: EntityId, state: &mut AnimationState3d) {
        let Some(live) = self.live.get(&entity).filter(|_| !state.paused) else {
            return;
        };
        for (slot, layer) in state.layers.iter_mut().enumerate() {
            let Some(cursor) = live.layer_cursor(slot) else {
                continue;
            };
            if !cursor.initialized
                || cursor.last_ecs_key != (layer.clip.0, layer.clip_hash, layer.clip_index)
            {
                continue;
            }
            // ECS-stepped clips already contain the exact historical pose. Only
            // rewind the part advanced independently by the presentation clock.
            if layer.playing && cursor.last_ecs_playing && layer.time == cursor.last_ecs_time {
                let remaining = (cursor.render_time - layer.time).abs()
                    - self.seconds_back as f32 * (layer.speed * state.playback_rate).abs();
                layer.time += remaining.max(0.0).copysign(cursor.render_time - layer.time);
            }
            if layer.fade_rate > 0.0
                && layer.weight == cursor.last_ecs_weight
                && layer.fade_target == cursor.last_ecs_fade_target
            {
                let remaining = (cursor.render_weight - layer.weight).abs()
                    - self.seconds_back as f32 * layer.fade_rate;
                layer.weight += remaining
                    .max(0.0)
                    .copysign(cursor.render_weight - layer.weight);
            }
        }
    }
}

/// Zero-steady-state-allocation bridge reading `mycelium_ecs::World` into `sgl_3d::Scene` (`REN-5`..`REN-7`, `REN-10`).
pub struct SceneExtractor {
    primitives: BuiltinPrimitiveModels,
    asset_models: FxHashMap<AssetId, ModelId>,
    known_glb_models: FxHashMap<GlbKey, (ModelId, bool)>,
    asset_shaders: FxHashMap<AssetId, ShaderId>,
    tracked_instances: FxHashMap<EntityId, TrackedInstance>,
    instance_to_entity: FxHashMap<InstanceId, (EntityId, LineageId)>,
    pose_animators: FxHashMap<EntityId, PoseAnimator>,
    history: Option<HistoryPoses>,
    restoring_live_poses: bool,
    deform_tracker: DeformationDirtyTracker,
    tracked_lights: FxHashMap<EntityId, TrackedLight>,
    camera_poses: FxHashMap<EntityId, (WorldTransform3d, WorldTransform3d)>,
    effects: EffectsExtractorState,
    pub(crate) particles: crate::extract_particles::Particles,
    pub(crate) fog_fields: crate::extract_fog_fields::FogFields,
    pub(crate) emission: crate::extract_ray_emission::RayEmission,
    pub(crate) water: crate::extract_water::WaterExtractorState,
    stale_entities: Vec<EntityId>,
    pending_static_upgrades: Vec<DetachedStaticInstance>,
    comp_ids: CachedComponentIds,
    seen_mark: u64,
    last_world_tick: u64,
    last_elapsed_seconds: Option<f64>,
    last_camera_pos: Option<Vec3>,
    pending_camera_cut: bool,
    last_gi_active: bool,
}

impl SceneExtractor {
    /// Create an extractor and pre-register the built-in Box/Sphere/Capsule models in `scene`.
    pub fn new(
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, String> {
        let primitives = BuiltinPrimitiveModels::register(scene, device, queue)?;
        Ok(Self {
            primitives,
            asset_models: FxHashMap::default(),
            known_glb_models: FxHashMap::default(),
            asset_shaders: FxHashMap::default(),
            tracked_instances: FxHashMap::default(),
            instance_to_entity: FxHashMap::default(),
            pose_animators: FxHashMap::default(),
            history: None,
            restoring_live_poses: false,
            deform_tracker: DeformationDirtyTracker::new(),
            tracked_lights: FxHashMap::default(),
            camera_poses: FxHashMap::default(),
            effects: EffectsExtractorState::default(),
            particles: Default::default(),
            fog_fields: Default::default(),
            emission: Default::default(),
            water: Default::default(),
            stale_entities: Vec::new(),
            pending_static_upgrades: Vec::new(),
            comp_ids: CachedComponentIds::default(),
            seen_mark: 0,
            last_world_tick: 0,
            last_elapsed_seconds: None,
            last_camera_pos: None,
            pending_camera_cut: false,
            last_gi_active: false,
        })
    }

    #[must_use]
    pub const fn primitives(&self) -> BuiltinPrimitiveModels {
        self.primitives
    }

    pub fn register_asset_model(&mut self, asset: AssetId, model: ModelId) {
        self.asset_models.insert(asset, model);
    }

    #[must_use]
    pub(crate) fn registered_asset_model(&self, asset: AssetId) -> Option<ModelId> {
        self.asset_models.get(&asset).copied()
    }

    pub(crate) fn unregister_asset_model(&mut self, asset: AssetId) -> Option<ModelId> {
        self.asset_models.remove(&asset)
    }

    pub fn register_asset_shader(&mut self, asset: AssetId, shader: ShaderId) {
        self.asset_shaders.insert(asset, shader);
    }

    /// Record a loaded `.glb` model's `(ModelId, deforms)` pair so secondary camera passes that
    /// run without `&mut GlbModelRegistry` keep those instances live (`REN-11`).
    pub fn sync_known_glb_model(&mut self, asset: AssetId, model_id: ModelId, deforms: bool) {
        let key = GlbKey::plain(asset);
        if self.known_glb_models.get(&key).copied() != Some((model_id, deforms)) {
            self.known_glb_models.insert(key, (model_id, deforms));
        }
    }

    /// Resolve a rendered `sgl_3d::InstanceId` back to `(EntityId, LineageId)` (`REN-12`).
    #[must_use]
    pub fn lookup_entity(&self, instance: InstanceId) -> Option<(EntityId, LineageId)> {
        self.instance_to_entity.get(&instance).copied()
    }

    /// Resolve a tracked entity's rendered `sgl_3d::InstanceId`, if currently in `scene` (`DIR-3`).
    #[must_use]
    pub fn instance_for_entity(&self, entity: EntityId) -> Option<InstanceId> {
        self.tracked_instances.get(&entity).map(|t| t.instance_id)
    }

    /// Total GPU `Scene::set_instance_deformation` uploads performed so far (`REN-6`).
    #[must_use]
    pub const fn deformation_upload_count(&self) -> u64 {
        self.deform_tracker.upload_count()
    }

    pub(crate) fn in_history_preview(&self) -> bool {
        self.history.is_some()
    }

    pub(crate) fn reset_capture_history(&mut self) {
        self.pose_animators.clear();
        self.last_elapsed_seconds = None;
        self.camera_poses.clear();
        self.pending_camera_cut = true;
    }

    pub(crate) fn set_history_tick(&mut self, tick: Option<u64>, live_tick: u64, tick_hz: u32) {
        if let Some(tick) = tick {
            self.restoring_live_poses = false;
            let history = self.history.get_or_insert_with(|| HistoryPoses {
                live: std::mem::take(&mut self.pose_animators),
                seconds_back: 0.0,
            });
            history.seconds_back =
                live_tick.saturating_sub(tick) as f64 / f64::from(tick_hz.max(1));
        } else if let Some(history) = self.history.take() {
            self.pose_animators = history.live;
            // The GPU may still hold a different model or animated deformation
            // from the preview. Resubmit even a live model at rest once.
            self.restoring_live_poses = true;
            for animator in self.pose_animators.values_mut() {
                animator.was_animated = true;
            }
        }
    }

    fn display_time(&self, seconds: f64) -> f64 {
        self.history
            .as_ref()
            .map_or(seconds, |h| (seconds - h.seconds_back).max(0.0))
    }

    /// Inspect an entity's [`PoseAnimator`], if present.
    #[must_use]
    pub fn pose_animator(&self, entity: EntityId) -> Option<&PoseAnimator> {
        self.pose_animators.get(&entity)
    }

    /// Inspect a tracked entity's current `sgl_3d::Mobility`, if rendered.
    #[must_use]
    pub fn tracked_instance_mobility(&self, entity: EntityId) -> Option<Mobility> {
        self.tracked_instances.get(&entity).map(|e| e.mobility)
    }

    /// Inspect a tracked entity's last submitted render-origin-relative matrix, if rendered.
    #[must_use]
    pub fn tracked_instance_pose(&self, entity: EntityId) -> Option<Mat4> {
        self.tracked_instances
            .get(&entity)
            .map(|e| e.last_submitted_pose)
    }

    /// Handle a `.glb` reload lifecycle event emitted by [`GlbModelRegistry::reload_dirty`] or
    /// `flush_async_loads` (`PROJ-3`).
    pub fn handle_glb_reload_event(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        event: GlbReloadEvent,
    ) {
        match event {
            GlbReloadEvent::RetiringMaterial(id) => {
                self.emission.retiring_material(scene, queue, id);
                self.water.retiring_material(scene, id);
            }
            GlbReloadEvent::BeforeDeformingSetModel { model_id } => {
                self.pending_static_upgrades.clear();
                for (&entity, entry) in &self.tracked_instances {
                    if entry.last_model == model_id && entry.mobility == Mobility::Static {
                        let lineage = self
                            .instance_to_entity
                            .remove(&entry.instance_id)
                            .map_or(LineageId::DYNAMIC, |(_, l)| l);
                        self.deform_tracker.remove(entry.instance_id);
                        let _ = scene.remove_instance(entry.instance_id);
                        let camera_visible = entry.last_entity_visible
                            && entry.last_mesh.visible
                            && !entry.last_mesh.shadow_only;
                        let capture_visible = entry.last_entity_visible
                            && entry.last_mesh.casts_shadow
                            && (entry.last_mesh.visible || entry.last_mesh.shadow_only);
                        self.pending_static_upgrades.push(DetachedStaticInstance {
                            entity,
                            lineage,
                            state: InstanceState {
                                model: model_id,
                                pose: entry.last_submitted_pose,
                                visible: camera_visible,
                                capture_visible,
                            },
                            override_val: entry.last_override,
                            shader_data: entry.last_shader_data,
                        });
                    }
                }
            }
            GlbReloadEvent::AfterDeformingSetModel {
                model_id: _,
                succeeded,
            } => {
                let target_mobility = if succeeded {
                    Mobility::Moving
                } else {
                    Mobility::Static
                };
                for detached in self.pending_static_upgrades.drain(..) {
                    match scene.add_instance(device, queue, detached.state, target_mobility) {
                        Ok(new_id) => {
                            if !detached.override_val.is_identity() {
                                let _ = scene.set_instance_material_override(
                                    queue,
                                    new_id,
                                    Some(detached.override_val),
                                );
                            }
                            if detached.shader_data != [0.0; 4] {
                                let _ = scene.set_instance_shader_data(
                                    queue,
                                    new_id,
                                    detached.shader_data,
                                );
                            }
                            if let Some(entry) = self.tracked_instances.get_mut(&detached.entity) {
                                entry.instance_id = new_id;
                                entry.mobility = target_mobility;
                                entry.is_deforming = succeeded;
                            }
                            self.instance_to_entity
                                .insert(new_id, (detached.entity, detached.lineage));
                        }
                        Err(err) => {
                            log::warn!(
                                "SceneExtractor: failed re-attaching instance {:?} after set_model: {err}",
                                detached.entity
                            );
                            self.tracked_instances.remove(&detached.entity);
                            self.pose_animators.remove(&detached.entity);
                        }
                    }
                }
            }
            GlbReloadEvent::Reloaded {
                asset,
                shader,
                model_id,
                deforms,
            } => {
                self.known_glb_models
                    .insert(GlbKey { asset, shader }, (model_id, deforms));
                for (&entity, entry) in &mut self.tracked_instances {
                    if entry.last_model == model_id {
                        entry.is_deforming = deforms;
                        self.deform_tracker.invalidate(entry.instance_id);
                        self.pose_animators.remove(&entity);
                    }
                }
            }
        }
    }

    /// Compute the exact chunk-normalized [`WorldPos3d`] and render-origin-relative `Mat4` for a
    /// [`BoneAttachment3d`] socket without far-chunk `f32` cancellation (`REN-6`, `D-15`).
    #[must_use]
    pub fn resolve_bone_world_pose(
        &self,
        world: &World,
        glb_registry: &GlbModelRegistry,
        origin: &FloatingOriginTracker,
        att: &BoneAttachment3d,
    ) -> Option<(WorldPos3d, Mat4)> {
        let parent_eid = att.parent_entity.get()?;
        let parent_tracked = self.tracked_instances.get(&parent_eid)?;
        let bone_model_mat = glb_registry
            .get_variant(GlbKey::from(&parent_tracked.last_mesh))
            .map_or(Mat4::IDENTITY, |loaded| {
                resolve_bone_model_matrix(world, loaded, self.pose_animators.get(&parent_eid), att)
            });
        let local_mat = Mat4::from_scale_rotation_translation(
            att.local_scale,
            normalize_quat_or_identity(att.local_rotation),
            att.local_position,
        );
        let socket_pose = parent_tracked.last_submitted_pose * bone_model_mat * local_mat;

        let a = parent_tracked.curr_wt.chunk.to_ivec3();
        let b = origin.render_origin_chunk.to_ivec3();
        let dc = glam::IVec3::new(
            a.x.saturating_sub(b.x),
            a.y.saturating_sub(b.y),
            a.z.saturating_sub(b.z),
        );
        let world_pos = if dc.x.abs() <= 4 && dc.y.abs() <= 4 && dc.z.abs() <= 4 {
            WorldPos3d::from_chunk_and_local_normalized(
                origin.render_origin_chunk,
                socket_pose.w_axis.truncate(),
                origin.chunk_size,
            )
        } else {
            let parent_local = Mat4::from_scale_rotation_translation(
                parent_tracked.curr_wt.scale,
                normalize_quat_or_identity(parent_tracked.curr_wt.rotation),
                parent_tracked.curr_wt.local_position,
            );
            let local_socket = parent_local * bone_model_mat * local_mat;
            WorldPos3d::from_chunk_and_local_normalized(
                parent_tracked.curr_wt.chunk,
                local_socket.w_axis.truncate(),
                origin.chunk_size,
            )
        };
        Some((world_pos, socket_pose))
    }

    pub(crate) fn needs_glow_warmup(&self) -> bool {
        self.effects.has_dormant_glows && !self.effects.had_active_glows
    }

    /// Snapshot current `curr_wt` into `prev_wt` across all tracked entities before advancing a fixed sim tick.
    pub fn capture_previous_poses(&mut self) {
        for tracked in self.tracked_instances.values_mut() {
            tracked.prev_wt = tracked.curr_wt;
        }
        for (prev, curr) in self.effects.glow_poses.values_mut() {
            *prev = *curr;
        }
        for (prev, curr) in self.camera_poses.values_mut() {
            *prev = *curr;
        }
    }

    /// Force `camera_cut = true` on the next extracted frame.
    pub fn mark_camera_cut(&mut self) {
        self.pending_camera_cut = true;
    }

    /// Adjust tracked render-relative camera and instance poses after
    /// `Scene::move_origin(delta)` so chunk crossings never trigger false `camera_cut` resets or
    /// stale socket attachment transforms (`REN-2`).
    pub fn on_origin_moved(&mut self, delta: Vec3) {
        if let Some(pos) = &mut self.last_camera_pos {
            *pos -= delta;
        }
        let shift = Vec4::new(delta.x, delta.y, delta.z, 0.0);
        for entry in self.tracked_instances.values_mut() {
            entry.last_submitted_pose.w_axis -= shift;
        }
        for anim in self.pose_animators.values_mut() {
            if let Some(sb) = &mut anim.spring_bones {
                sb.reset();
            }
        }
        self.water.shift(delta);
        self.particles.shift(delta);
        self.fog_fields.shift(delta);
        self.effects.last_glow_vertices.clear();
    }

    /// Record that `primary_view` has completed at least one finished render frame (enabling live probe refreshes).
    pub fn mark_primary_frame_finished(&mut self) {
        self.effects.has_finished_primary_frame = true;
    }

    /// Number of completed live specular probe publications performed so far.
    #[must_use]
    pub fn published_probe_count(&self) -> u64 {
        self.effects.published_probe_count
    }

    /// Number of active tracked live specular probes in `scene`.
    #[must_use]
    pub fn active_live_probe_count(&self) -> usize {
        self.effects.tracked_probes.len()
    }

    /// Extract authored [`GraphicsSettings3d`] from `world`, or `None` if neither tuner nor entity exists.
    pub fn read_graphics_settings(&mut self, world: &World) -> Option<GraphicsSettings3d> {
        self.resolve_component_ids(world);
        extract_graphics_settings(world, self.comp_ids.graphics_settings)
    }

    /// Extract authored [`Environment3d`] from `world` (or its default when unset).
    pub fn read_environment(&mut self, world: &World) -> Environment3d {
        self.resolve_component_ids(world);
        extract_environment(world, self.comp_ids.environment)
    }

    /// Advance at most one live specular probe refresh strictly after `Renderer::finish_frame` (`REN-7`).
    #[allow(clippy::too_many_arguments)]
    pub fn step_live_probe_refreshes(
        &mut self,
        renderer: &mut Renderer,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        primary_view: &mut View,
        input: &FrameInput,
        settings: &Settings,
        gpu_timing: Option<&GpuTiming>,
    ) {
        step_live_probe_refreshes(
            &mut self.effects,
            renderer,
            device,
            queue,
            scene,
            primary_view,
            input,
            settings,
            gpu_timing,
        );
    }

    /// Inspect `world` to find the primary active `Camera3d`'s chunk coordinate (`REN-2`).
    #[must_use]
    pub fn find_primary_camera_chunk(&mut self, world: &World) -> ChunkCoord {
        self.resolve_component_ids(world);
        primary_camera(world, self.comp_ids.camera, self.comp_ids.world_transform)
            .map_or(ChunkCoord::ZERO, |(_, _, wt)| wt.chunk)
    }

    /// Extract entities, lights, cookies, decals, live probes, glows, environment, DDGI cascades,
    /// and primary camera from `world` into `scene` and `FrameInput` with zero steady-state heap
    /// allocations (`REN-5`..`REN-7`, `REN-10`).
    #[allow(clippy::too_many_arguments)]
    pub fn extract(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        decal_atlas: &mut DecalAtlasRegistry,
        assets: &mut AssetSource,
        settings: &Settings,
        alpha: f32,
        viewport_size: [u32; 2],
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> Result<FrameInput, String> {
        self.extract_primary_frame(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            decal_atlas,
            None,
            assets,
            settings,
            alpha,
            viewport_size,
            None,
            elapsed_seconds,
            frame_time_ms,
            true,
        )
    }

    /// Extract entities (including `.glb` models, multi-layer `AnimationState3d` rigs, and
    /// `BoneAttachment3d` sockets), lights, cookies, decals, live probes, glows, environment,
    /// DDGI cascades, and primary camera into `scene` and `FrameInput` with zero steady-state
    /// heap allocations (`REN-5`..`REN-7`, `REN-10`).
    #[allow(clippy::too_many_arguments)]
    pub fn extract_with_glb(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        decal_atlas: &mut DecalAtlasRegistry,
        glb_models: &mut GlbModelRegistry,
        assets: &mut AssetSource,
        settings: &Settings,
        alpha: f32,
        viewport_size: [u32; 2],
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> Result<FrameInput, String> {
        self.extract_primary_frame(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            decal_atlas,
            Some(glb_models),
            assets,
            settings,
            alpha,
            viewport_size,
            None,
            elapsed_seconds,
            frame_time_ms,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn extract_primary_frame(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        decal_atlas: &mut DecalAtlasRegistry,
        glb_models: Option<&mut GlbModelRegistry>,
        assets: &mut AssetSource,
        settings: &Settings,
        alpha: f32,
        viewport_size: [u32; 2],
        camera_override: Option<Camera>,
        elapsed_seconds: f64,
        frame_time_ms: f32,
        update_gi_placement: bool,
    ) -> Result<FrameInput, String> {
        let dt_sec = match self.last_elapsed_seconds {
            Some(prev) if elapsed_seconds > prev => (elapsed_seconds - prev) as f32,
            _ => 0.0,
        };
        self.last_elapsed_seconds = Some(elapsed_seconds);

        self.sync_world_entities_and_lights(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            decal_atlas,
            glb_models,
            assets,
            alpha,
            dt_sec,
        )?;

        let (camera, cam_vis_mask, mut cam_cut) = extract_primary_camera(
            world,
            self.comp_ids.camera,
            self.comp_ids.world_transform,
            origin,
            interpolator,
            alpha,
            viewport_size,
            &mut self.camera_poses,
            &mut self.last_camera_pos,
        );
        let camera = camera_override.unwrap_or(camera);
        if self.pending_camera_cut {
            cam_cut = true;
            self.pending_camera_cut = false;
        }

        sync_glows(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            alpha,
            camera.view,
            self.comp_ids.glow,
            self.comp_ids.world_transform,
            &mut self.effects,
        )?;

        let env = extract_environment(world, self.comp_ids.environment);
        if update_gi_placement {
            self.last_gi_active = env.dynamic_gi
                && scene.ray_data() != sgl_3d::RayData::Disabled
                && settings.dynamic_gi != DynamicGiQuality::Off;
        }
        let env = self.resolve_sky_light(env);
        Ok(build_frame_input(
            world,
            self.comp_ids.dir_light,
            self.comp_ids.world_transform,
            origin,
            camera,
            cam_vis_mask,
            cam_cut,
            self.display_time(elapsed_seconds),
            frame_time_ms,
            &env,
        ))
    }

    /// Sync ECS meshes/lights/decals/probes into `scene` and build a `FrameInput` for a secondary
    /// `AgentView` camera. The primary camera anchors DDGI even when the
    /// inspection is the first view. Leave cut and interpolation history alone.
    #[allow(clippy::too_many_arguments)]
    pub fn extract_for_secondary_camera(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        decal_atlas: &mut DecalAtlasRegistry,
        glb_models: &mut GlbModelRegistry,
        assets: &mut AssetSource,
        settings: &Settings,
        director_eye: Option<Vec3>,
        alpha: f32,
        camera: sgl_3d::Camera,
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> Result<FrameInput, String> {
        self.sync_world_entities_and_lights(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            decal_atlas,
            Some(glb_models),
            assets,
            alpha,
            0.0,
        )?;
        sync_glows(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            alpha,
            camera.view,
            self.comp_ids.glow,
            self.comp_ids.world_transform,
            &mut self.effects,
        )?;
        let _ = director_eye;
        let env = extract_environment(world, self.comp_ids.environment);
        self.last_gi_active = env.dynamic_gi
            && scene.ray_data() != sgl_3d::RayData::Disabled
            && settings.dynamic_gi != DynamicGiQuality::Off;
        Ok(self.secondary_frame_input(world, origin, camera, elapsed_seconds, frame_time_ms, env))
    }

    /// Build a `FrameInput` for a secondary `AgentView` camera reusing the scene already synced
    /// by `extract` in the same frame (avoids double ECS scans and preserves `PlayerView` billboard
    /// `Glow3d` orientation, `REN-11`).
    #[must_use]
    pub fn build_secondary_frame_input(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        camera: sgl_3d::Camera,
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> FrameInput {
        self.resolve_component_ids(world);
        let env = extract_environment(world, self.comp_ids.environment);
        self.secondary_frame_input(world, origin, camera, elapsed_seconds, frame_time_ms, env)
    }

    fn secondary_frame_input(
        &self,
        world: &World,
        origin: &FloatingOriginTracker,
        camera: Camera,
        elapsed_seconds: f64,
        frame_time_ms: f32,
        env: Environment3d,
    ) -> FrameInput {
        let env = self.resolve_sky_light(env);
        build_frame_input(
            world,
            self.comp_ids.dir_light,
            self.comp_ids.world_transform,
            origin,
            camera,
            0,
            true,
            self.display_time(elapsed_seconds),
            frame_time_ms,
            &env,
        )
    }

    // Primary and secondary cameras share the scene's actual GI availability.
    fn resolve_sky_light(&self, mut env: Environment3d) -> Environment3d {
        if env.sky_requires_gi && !self.last_gi_active {
            env.diffuse_env_intensity = 0.;
            env.reflection_env_intensity = 0.;
        }
        env
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_world_entities_and_lights(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        decal_atlas: &mut DecalAtlasRegistry,
        glb_models: Option<&mut GlbModelRegistry>,
        assets: &mut AssetSource,
        alpha: f32,
        dt_sec: f32,
    ) -> Result<(), String> {
        self.resolve_component_ids(world);
        if world.tick() != self.last_world_tick {
            self.last_world_tick = world.tick();
            self.capture_previous_poses();
        }
        self.seen_mark = self.seen_mark.wrapping_add(1).max(1);

        let mut error: Option<String> = None;
        self.sync_meshes(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            glb_models,
            assets,
            alpha,
            dt_sec,
            &mut error,
        );
        if let Some(err) = error {
            return Err(err);
        }

        sync_point_spot_lights(
            world,
            scene,
            device,
            queue,
            origin,
            decal_atlas,
            assets,
            self.comp_ids.point_spot_light,
            self.comp_ids.world_transform,
            &mut self.tracked_lights,
            &mut self.stale_entities,
            self.seen_mark,
        )?;

        sync_decals(
            world,
            scene,
            device,
            queue,
            origin,
            decal_atlas,
            assets,
            self.comp_ids.decal,
            self.comp_ids.world_transform,
            &mut self.effects.tracked_decals,
            &mut self.stale_entities,
            self.seen_mark,
        )?;

        sync_live_probes(
            world,
            scene,
            device,
            queue,
            origin,
            self.comp_ids.live_probe,
            self.comp_ids.world_transform,
            &mut self.effects,
            &mut self.stale_entities,
            self.seen_mark,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_meshes(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        mut glb_models: Option<&mut GlbModelRegistry>,
        assets: &mut AssetSource,
        alpha: f32,
        dt_sec: f32,
        out_err: &mut Option<String>,
    ) {
        let (Some(mesh_cid), Some(wt_cid)) = (self.comp_ids.mesh, self.comp_ids.world_transform)
        else {
            return;
        };
        let anim_cid = self.comp_ids.anim_state;
        let bone_att_cid = self.comp_ids.bone_attachment;
        let mark = self.seen_mark;
        let primitives = self.primitives;
        let asset_models = &self.asset_models;
        let known_glb_models = &mut self.known_glb_models;
        let tracked = &mut self.tracked_instances;
        let instance_to_entity = &mut self.instance_to_entity;
        let history = self.history.as_ref();
        let restoring = std::mem::take(&mut self.restoring_live_poses);
        let pose_animators = &mut self.pose_animators;
        let deform_tracker = &mut self.deform_tracker;

        // Pass 1: non-attached meshes + skeletal pose evaluation.
        let required = [mesh_cid, wt_cid];
        let without_buf: [ComponentId; 1];
        let without: &[ComponentId] = if let Some(ba_cid) = bone_att_cid {
            without_buf = [ba_cid];
            &without_buf
        } else {
            &[]
        };

        world.for_each_read_pages(&required, without, &mut |entities, cols| {
            if out_err.is_some() {
                return;
            }
            let mesh_sz = Mesh3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let mesh =
                    Mesh3d::read_component_bytes(&cols[0][row * mesh_sz..(row + 1) * mesh_sz]);
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );

                let Some((model_id, model_deforms)) = resolve_mesh_model(
                    &mesh,
                    primitives,
                    asset_models,
                    known_glb_models,
                    glb_models.as_deref_mut(),
                    scene,
                    device,
                    queue,
                    assets,
                ) else {
                    continue;
                };

                let slot = world.entities().get(entity);
                let flags = slot.map_or(EntityFlags::DEFAULT_ACTOR, |s| s.flags);
                let lineage = slot.map_or(LineageId::DYNAMIC, |s| s.lineage);
                let is_static = flags.contains(EntityFlags::STATIC);
                let entity_visible = flags.contains(EntityFlags::VISIBLE);
                let camera_visible = entity_visible && mesh.visible && !mesh.shadow_only;
                let capture_visible =
                    entity_visible && mesh.casts_shadow && (mesh.visible || mesh.shadow_only);
                let override_val = material_override_for(&mesh);
                let shader_data = mesh.shader_data.to_array();

                let (instance_id, submitted_pose) = if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    entry.curr_wt = wt;

                    // SGL3D forbids `Mobility::Static` on deforming models, forbids
                    // `Mobility::MovingStructure` on deforming models, and rejects
                    // `Scene::set_instance` model swaps whenever either the old or new model
                    // deforms (`SceneError::DeformingModel`). Recreate the instance cleanly.
                    let desired_mobility = if model_deforms {
                        Mobility::Moving
                    } else if is_static {
                        if entry.mobility == Mobility::Static {
                            Mobility::Static
                        } else {
                            entry.mobility
                        }
                    } else if mesh.moving_structure {
                        Mobility::MovingStructure
                    } else {
                        Mobility::Moving
                    };
                    let needs_recreate = (entry.mobility != desired_mobility)
                        || (entry.last_model != model_id && (entry.is_deforming || model_deforms));
                    if needs_recreate {
                        let old_id = entry.instance_id;
                        instance_to_entity.remove(&old_id);
                        deform_tracker.remove(old_id);
                        if !restoring {
                            pose_animators.remove(&entity);
                        }
                        let _ = scene.remove_instance(old_id);
                        let new_mobility = desired_mobility;
                        let pose = if new_mobility != Mobility::Static {
                            interpolator
                                .interpolate(
                                    &entry.prev_wt,
                                    &wt,
                                    origin.render_origin_chunk,
                                    origin.chunk_size,
                                    alpha,
                                )
                                .matrix
                        } else {
                            origin.relative_mat4(&wt)
                        };
                        let state = InstanceState {
                            model: model_id,
                            pose,
                            visible: camera_visible,
                            capture_visible,
                        };
                        let new_id = match scene.add_instance(device, queue, state, new_mobility) {
                            Ok(id) => id,
                            Err(err) => {
                                *out_err = Some(format!("add_instance(upgrade) failed: {err}"));
                                return;
                            }
                        };
                        if !override_val.is_identity()
                            && let Err(err) = scene.set_instance_material_override(
                                queue,
                                new_id,
                                Some(override_val),
                            )
                        {
                            *out_err =
                                Some(format!("set_instance_material_override failed: {err}"));
                            return;
                        }
                        if shader_data != [0.0; 4]
                            && let Err(err) =
                                scene.set_instance_shader_data(queue, new_id, shader_data)
                        {
                            *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                            return;
                        }
                        if mesh.gpu_ray_displacement {
                            let _ = scene.use_material_ray_displacement(new_id);
                        }
                        entry.instance_id = new_id;
                        entry.mobility = new_mobility;
                        entry.is_deforming = model_deforms;
                        entry.last_raw_wt = wt;
                        entry.last_submitted_pose = pose;
                        entry.last_model = model_id;
                        entry.last_mesh = mesh;
                        entry.last_entity_visible = entity_visible;
                        entry.last_override = override_val;
                        entry.last_shader_data = shader_data;
                        instance_to_entity.insert(new_id, (entity, lineage));
                        (new_id, pose)
                    } else {
                        let prev_gpu_disp = entry.last_mesh.gpu_ray_displacement;
                        let prev_shader = entry.last_mesh.shader;
                        if entry.mobility == Mobility::Static {
                            if entry.last_raw_wt != wt
                                || entry.last_model != model_id
                                || entry.last_mesh != mesh
                                || entry.last_entity_visible != entity_visible
                            {
                                let pose = origin.relative_mat4(&wt);
                                let state = InstanceState {
                                    model: model_id,
                                    pose,
                                    visible: camera_visible,
                                    capture_visible,
                                };
                                if let Err(err) =
                                    scene.set_instance(queue, entry.instance_id, state)
                                {
                                    *out_err = Some(format!("set_instance(static) failed: {err}"));
                                    return;
                                }
                                entry.last_raw_wt = wt;
                                entry.last_submitted_pose = pose;
                                entry.last_model = model_id;
                                entry.last_mesh = mesh;
                                entry.last_entity_visible = entity_visible;
                            }
                        } else {
                            let interp = interpolator.interpolate(
                                &entry.prev_wt,
                                &wt,
                                origin.render_origin_chunk,
                                origin.chunk_size,
                                alpha,
                            );
                            let prev_cam_vis = entry.last_entity_visible
                                && entry.last_mesh.visible
                                && !entry.last_mesh.shadow_only;
                            let prev_cap_vis = entry.last_entity_visible
                                && entry.last_mesh.casts_shadow
                                && (entry.last_mesh.visible || entry.last_mesh.shadow_only);
                            if entry.last_submitted_pose != interp.matrix
                                || entry.last_model != model_id
                                || prev_cam_vis != camera_visible
                                || prev_cap_vis != capture_visible
                            {
                                let state = InstanceState {
                                    model: model_id,
                                    pose: interp.matrix,
                                    visible: camera_visible,
                                    capture_visible,
                                };
                                if let Err(err) =
                                    scene.set_instance(queue, entry.instance_id, state)
                                {
                                    *out_err = Some(format!("set_instance(moving) failed: {err}"));
                                    return;
                                }
                                entry.last_submitted_pose = interp.matrix;
                                entry.last_model = model_id;
                            }
                            entry.last_raw_wt = wt;
                            entry.last_mesh = mesh;
                            entry.last_entity_visible = entity_visible;
                        }
                        entry.is_deforming = model_deforms;

                        if entry.last_override != override_val {
                            let arg = (!override_val.is_identity()).then_some(override_val);
                            if let Err(err) =
                                scene.set_instance_material_override(queue, entry.instance_id, arg)
                            {
                                *out_err =
                                    Some(format!("set_instance_material_override failed: {err}"));
                                return;
                            }
                            entry.last_override = override_val;
                        }
                        if entry.last_shader_data != shader_data {
                            if let Err(err) = scene.set_instance_shader_data(
                                queue,
                                entry.instance_id,
                                shader_data,
                            ) {
                                *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                                return;
                            }
                            entry.last_shader_data = shader_data;
                        }
                        if mesh.gpu_ray_displacement && (!prev_gpu_disp || prev_shader != mesh.shader) {
                            let _ = scene.use_material_ray_displacement(entry.instance_id);
                        } else if !mesh.gpu_ray_displacement && prev_gpu_disp {
                            let _ = scene.set_instance_ray_positions(entry.instance_id, None);
                        }
                        (entry.instance_id, entry.last_submitted_pose)
                    }
                } else {
                    let mobility = if is_static && !model_deforms {
                        Mobility::Static
                    } else if mesh.moving_structure && !model_deforms {
                        Mobility::MovingStructure
                    } else {
                        Mobility::Moving
                    };
                    let pose = origin.relative_mat4(&wt);
                    let state = InstanceState {
                        model: model_id,
                        pose,
                        visible: camera_visible,
                        capture_visible,
                    };
                    let instance_id = match scene.add_instance(device, queue, state, mobility) {
                        Ok(id) => id,
                        Err(err) => {
                            *out_err = Some(format!("add_instance failed: {err}"));
                            return;
                        }
                    };
                    if !override_val.is_identity()
                        && let Err(err) = scene.set_instance_material_override(
                            queue,
                            instance_id,
                            Some(override_val),
                        )
                    {
                        *out_err = Some(format!("set_instance_material_override failed: {err}"));
                        return;
                    }
                    if shader_data != [0.0; 4]
                        && let Err(err) =
                            scene.set_instance_shader_data(queue, instance_id, shader_data)
                    {
                        *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                        return;
                    }
                    if mesh.gpu_ray_displacement {
                        let _ = scene.use_material_ray_displacement(instance_id);
                    }
                    tracked.insert(
                        entity,
                        TrackedInstance {
                            instance_id,
                            mobility,
                            is_deforming: model_deforms,
                            prev_wt: wt,
                            curr_wt: wt,
                            last_raw_wt: wt,
                            last_submitted_pose: pose,
                            last_mesh: mesh,
                            last_entity_visible: entity_visible,
                            last_model: model_id,
                            last_override: override_val,
                            last_shader_data: shader_data,
                            seen_mark: mark,
                        },
                    );
                    instance_to_entity.insert(instance_id, (entity, lineage));
                    (instance_id, pose)
                };

                if model_deforms
                    && let Some(reg) = glb_models.as_deref()
                    && let Some(loaded) = reg.get_variant(GlbKey::from(&mesh))
                    && let Err(err) = sync_entity_deformation(
                        world,
                        entity,
                        anim_cid,
                        loaded,
                        submitted_pose,
                        dt_sec,
                        scene,
                        queue,
                        instance_id,
                        pose_animators,
                        history,
                        deform_tracker,
                    )
                {
                    *out_err = Some(err);
                    return;
                }
            }
        });

        if out_err.is_some() {
            return;
        }

        // Pass 2: `BoneAttachment3d` socket meshes attached to parent rig nodes.
        if let Some(ba_cid) = bone_att_cid {
            let att_required = [mesh_cid, ba_cid];
            world.for_each_read_pages(&att_required, &[], &mut |entities, cols| {
                if out_err.is_some() {
                    return;
                }
                let mesh_sz = Mesh3d::SCHEMA.size;
                let att_sz = BoneAttachment3d::SCHEMA.size;
                for (row, &entity) in entities.iter().enumerate() {
                    let mesh =
                        Mesh3d::read_component_bytes(&cols[0][row * mesh_sz..(row + 1) * mesh_sz]);
                    let att = BoneAttachment3d::read_component_bytes(
                        &cols[1][row * att_sz..(row + 1) * att_sz],
                    );

                    let Some(parent_eid) = att.parent_entity.get() else {
                        continue;
                    };
                    if world.entities().get(parent_eid).is_none() {
                        continue;
                    }
                    let Some(parent_tracked) = tracked
                        .get(&parent_eid)
                        .copied()
                        .filter(|p| p.seen_mark == mark)
                    else {
                        continue;
                    };
                    let Some((model_id, model_deforms)) = resolve_mesh_model(
                        &mesh,
                        primitives,
                        asset_models,
                        known_glb_models,
                        glb_models.as_deref_mut(),
                        scene,
                        device,
                        queue,
                        assets,
                    ) else {
                        continue;
                    };

                    let bone_model_mat = glb_models
                        .as_deref()
                        .and_then(|reg| reg.get_variant(GlbKey::from(&parent_tracked.last_mesh)))
                        .map_or(Mat4::IDENTITY, |loaded| {
                            resolve_bone_model_matrix(
                                world,
                                loaded,
                                pose_animators.get(&parent_eid),
                                &att,
                            )
                        });
                    let local_mat = Mat4::from_scale_rotation_translation(
                        att.local_scale,
                        normalize_quat_or_identity(att.local_rotation),
                        att.local_position,
                    );
                    let socket_pose =
                        parent_tracked.last_submitted_pose * bone_model_mat * local_mat;

                    let slot = world.entities().get(entity);
                    let flags = slot.map_or(EntityFlags::DEFAULT_ACTOR, |s| s.flags);
                    let lineage = slot.map_or(LineageId::DYNAMIC, |s| s.lineage);
                    let entity_visible =
                        flags.contains(EntityFlags::VISIBLE) && parent_tracked.last_entity_visible;
                    let camera_visible = entity_visible && mesh.visible && !mesh.shadow_only;
                    let capture_visible =
                        entity_visible && mesh.casts_shadow && (mesh.visible || mesh.shadow_only);
                    let override_val = material_override_for(&mesh);
                    let shader_data = mesh.shader_data.to_array();

                    let instance_id = if let Some(entry) = tracked.get_mut(&entity) {
                        entry.seen_mark = mark;
                        entry.curr_wt = parent_tracked.curr_wt;
                        let needs_recreate = entry.mobility == Mobility::Static
                            || (entry.last_model != model_id
                                && (entry.is_deforming || model_deforms));
                        if needs_recreate {
                            let old_id = entry.instance_id;
                            instance_to_entity.remove(&old_id);
                            deform_tracker.remove(old_id);
                            if !restoring {
                                pose_animators.remove(&entity);
                            }
                            let _ = scene.remove_instance(old_id);
                            let state = InstanceState {
                                model: model_id,
                                pose: socket_pose,
                                visible: camera_visible,
                                capture_visible,
                            };
                            let new_id =
                                match scene.add_instance(device, queue, state, Mobility::Moving) {
                                    Ok(id) => id,
                                    Err(err) => {
                                        *out_err = Some(format!(
                                            "add_instance(socket upgrade) failed: {err}"
                                        ));
                                        return;
                                    }
                                };
                            if !override_val.is_identity()
                                && let Err(err) = scene.set_instance_material_override(
                                    queue,
                                    new_id,
                                    Some(override_val),
                                )
                            {
                                *out_err =
                                    Some(format!("set_instance_material_override failed: {err}"));
                                return;
                            }
                            if shader_data != [0.0; 4]
                                && let Err(err) =
                                    scene.set_instance_shader_data(queue, new_id, shader_data)
                            {
                                *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                                return;
                            }
                            entry.instance_id = new_id;
                            entry.mobility = Mobility::Moving;
                            entry.is_deforming = model_deforms;
                            entry.last_submitted_pose = socket_pose;
                            entry.last_model = model_id;
                            entry.last_mesh = mesh;
                            entry.last_entity_visible = entity_visible;
                            entry.last_override = override_val;
                            entry.last_shader_data = shader_data;
                            instance_to_entity.insert(new_id, (entity, lineage));
                            new_id
                        } else {
                            let prev_cam_vis = entry.last_entity_visible
                                && entry.last_mesh.visible
                                && !entry.last_mesh.shadow_only;
                            let prev_cap_vis = entry.last_entity_visible
                                && entry.last_mesh.casts_shadow
                                && (entry.last_mesh.visible || entry.last_mesh.shadow_only);
                            if entry.last_submitted_pose != socket_pose
                                || entry.last_model != model_id
                                || prev_cam_vis != camera_visible
                                || prev_cap_vis != capture_visible
                            {
                                let state = InstanceState {
                                    model: model_id,
                                    pose: socket_pose,
                                    visible: camera_visible,
                                    capture_visible,
                                };
                                if let Err(err) =
                                    scene.set_instance(queue, entry.instance_id, state)
                                {
                                    *out_err = Some(format!("set_instance(socket) failed: {err}"));
                                    return;
                                }
                                entry.last_submitted_pose = socket_pose;
                                entry.last_model = model_id;
                            }
                            entry.is_deforming = model_deforms;
                            entry.last_mesh = mesh;
                            entry.last_entity_visible = entity_visible;

                            if entry.last_override != override_val {
                                let arg = (!override_val.is_identity()).then_some(override_val);
                                if let Err(err) = scene.set_instance_material_override(
                                    queue,
                                    entry.instance_id,
                                    arg,
                                ) {
                                    *out_err = Some(format!(
                                        "set_instance_material_override failed: {err}"
                                    ));
                                    return;
                                }
                                entry.last_override = override_val;
                            }
                            if entry.last_shader_data != shader_data {
                                if let Err(err) = scene.set_instance_shader_data(
                                    queue,
                                    entry.instance_id,
                                    shader_data,
                                ) {
                                    *out_err =
                                        Some(format!("set_instance_shader_data failed: {err}"));
                                    return;
                                }
                                entry.last_shader_data = shader_data;
                            }
                            entry.instance_id
                        }
                    } else {
                        let state = InstanceState {
                            model: model_id,
                            pose: socket_pose,
                            visible: camera_visible,
                            capture_visible,
                        };
                        let instance_id =
                            match scene.add_instance(device, queue, state, Mobility::Moving) {
                                Ok(id) => id,
                                Err(err) => {
                                    *out_err = Some(format!("add_instance(socket) failed: {err}"));
                                    return;
                                }
                            };
                        if !override_val.is_identity()
                            && let Err(err) = scene.set_instance_material_override(
                                queue,
                                instance_id,
                                Some(override_val),
                            )
                        {
                            *out_err =
                                Some(format!("set_instance_material_override failed: {err}"));
                            return;
                        }
                        if shader_data != [0.0; 4]
                            && let Err(err) =
                                scene.set_instance_shader_data(queue, instance_id, shader_data)
                        {
                            *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                            return;
                        }
                        tracked.insert(
                            entity,
                            TrackedInstance {
                                instance_id,
                                mobility: Mobility::Moving,
                                is_deforming: model_deforms,
                                prev_wt: parent_tracked.curr_wt,
                                curr_wt: parent_tracked.curr_wt,
                                last_raw_wt: parent_tracked.curr_wt,
                                last_submitted_pose: socket_pose,
                                last_mesh: mesh,
                                last_entity_visible: entity_visible,
                                last_model: model_id,
                                last_override: override_val,
                                last_shader_data: shader_data,
                                seen_mark: mark,
                            },
                        );
                        instance_to_entity.insert(instance_id, (entity, lineage));
                        instance_id
                    };

                    if model_deforms
                        && let Some(reg) = glb_models.as_deref()
                        && let Some(loaded) = reg.get_variant(GlbKey::from(&mesh))
                        && let Err(err) = sync_entity_deformation(
                            world,
                            entity,
                            anim_cid,
                            loaded,
                            socket_pose,
                            dt_sec,
                            scene,
                            queue,
                            instance_id,
                            pose_animators,
                            history,
                            deform_tracker,
                        )
                    {
                        *out_err = Some(err);
                        return;
                    }
                }
            });
        }

        if out_err.is_some() {
            return;
        }

        self.stale_entities.clear();
        for (&entity, entry) in &self.tracked_instances {
            if entry.seen_mark != mark {
                self.stale_entities.push(entity);
            }
        }
        for &entity in &self.stale_entities {
            if let Some(entry) = self.tracked_instances.remove(&entity) {
                self.instance_to_entity.remove(&entry.instance_id);
                self.pose_animators.remove(&entity);
                self.deform_tracker.remove(entry.instance_id);
                let _ = scene.remove_instance(entry.instance_id);
            }
        }
    }

    fn resolve_component_ids(&mut self, world: &World) {
        let c = &mut self.comp_ids;
        if c.world_transform.is_none() {
            c.world_transform = world.component_id_by_slug(WorldTransform3d::SCHEMA.slug);
        }
        if c.mesh.is_none() {
            c.mesh = world.component_id_by_slug(Mesh3d::SCHEMA.slug);
        }
        if c.anim_state.is_none() {
            c.anim_state = world.component_id_by_slug(AnimationState3d::SCHEMA.slug);
        }
        if c.bone_attachment.is_none() {
            c.bone_attachment = world.component_id_by_slug(BoneAttachment3d::SCHEMA.slug);
        }
        if c.camera.is_none() {
            c.camera = world.component_id_by_slug(Camera3d::SCHEMA.slug);
        }
        if c.dir_light.is_none() {
            c.dir_light = world.component_id_by_slug(DirectionalLight3d::SCHEMA.slug);
        }
        if c.point_spot_light.is_none() {
            c.point_spot_light = world.component_id_by_slug(PointSpotLight3d::SCHEMA.slug);
        }
        if c.environment.is_none() {
            c.environment = world.component_id_by_slug(<Environment3d as Component>::SCHEMA.slug);
        }
        if c.graphics_settings.is_none() {
            c.graphics_settings =
                world.component_id_by_slug(<GraphicsSettings3d as Component>::SCHEMA.slug);
        }
        if c.decal.is_none() {
            c.decal = world.component_id_by_slug(Decal3d::SCHEMA.slug);
        }
        if c.live_probe.is_none() {
            c.live_probe = world.component_id_by_slug(LiveSpecularProbe3d::SCHEMA.slug);
        }
        if c.glow.is_none() {
            c.glow = world.component_id_by_slug(Glow3d::SCHEMA.slug);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_mesh_model(
    mesh: &Mesh3d,
    primitives: BuiltinPrimitiveModels,
    asset_models: &FxHashMap<AssetId, ModelId>,
    known_glb_models: &mut FxHashMap<GlbKey, (ModelId, bool)>,
    glb_models: Option<&mut GlbModelRegistry>,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    assets: &mut AssetSource,
) -> Option<(ModelId, bool)> {
    if mesh.primitive_kind == 3 {
        if let Some(&m) = asset_models.get(&mesh.asset) {
            return Some((m, false));
        }
        let key = GlbKey::from(mesh);
        if let Some(reg) = glb_models {
            if let Some(loaded) = reg.get_or_load_variant(scene, device, queue, assets, key) {
                let pair = (loaded.model_id, loaded.deforms);
                if known_glb_models.get(&key).copied() != Some(pair) {
                    known_glb_models.insert(key, pair);
                }
                return Some(pair);
            }
            return None;
        }
        known_glb_models.get(&key).copied()
    } else {
        primitives
            .model_for_primitive(mesh.primitive_kind)
            .map(|m| (m, false))
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_entity_deformation(
    world: &World,
    entity: EntityId,
    anim_cid: Option<ComponentId>,
    loaded: &LoadedGlbModel,
    world_pose: Mat4,
    dt_sec: f32,
    scene: &mut Scene,
    queue: &wgpu::Queue,
    instance_id: InstanceId,
    pose_animators: &mut FxHashMap<EntityId, PoseAnimator>,
    history: Option<&HistoryPoses>,
    deform_tracker: &mut DeformationDirtyTracker,
) -> Result<(), String> {
    let mut anim_buf = [0u8; 256];
    let anim_sz = AnimationState3d::SCHEMA.size;
    debug_assert!(anim_sz <= anim_buf.len());
    let has_anim =
        anim_cid.is_some_and(|cid| world.read_component_raw(entity, cid, &mut anim_buf[..anim_sz]));

    let (state, bone_pose, dt) = if has_anim {
        let mut state = AnimationState3d::read_component_bytes(&anim_buf[..anim_sz]);
        if let Some(history) = history {
            history.sample(entity, &mut state);
            state.paused = true;
        }
        (state, world.get_component::<BonePose3d>(entity), dt_sec)
    } else if pose_animators.get(&entity).is_none_or(|a| a.was_animated) {
        (AnimationState3d::default(), None, 0.0)
    } else {
        return Ok(());
    };
    let animator = pose_animators.entry(entity).or_default();
    animator.was_animated = has_anim;
    animator
        .evaluate_state_with_pose(world, loaded, &state, bone_pose.as_ref(), world_pose, dt)
        .map_err(|err| format!("Rig::joint_matrices failed: {err}"))?;
    animator.sync_pose(scene, queue, instance_id, deform_tracker)?;
    Ok(())
}

fn resolve_bone_model_matrix(
    world: &World,
    loaded: &LoadedGlbModel,
    animator: Option<&PoseAnimator>,
    att: &BoneAttachment3d,
) -> Mat4 {
    let node_idx = if att.bone_name != SymbolId::EMPTY {
        world
            .arena()
            .resolve_symbol(att.bone_name)
            .and_then(|name| loaded.node_by_hash.get(&fnv1a_64(name.as_bytes())).copied())
    } else if att.bone_index >= 0 {
        let idx = att.bone_index as usize;
        (idx < loaded.rig.nodes.len()).then_some(idx)
    } else {
        None
    };

    let Some(idx) = node_idx else {
        return Mat4::IDENTITY;
    };
    animator
        .and_then(|a| a.node_global_matrix(idx))
        .or_else(|| loaded.rest_node_globals.get(idx).copied())
        .unwrap_or(Mat4::IDENTITY)
}
