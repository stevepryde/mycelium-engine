//! Zero-steady-state-allocation ECS -> `sgl_3d::Scene` + `FrameInput` extractor (`REN-5`..`REN-7`, `REN-10`).

use glam::{Mat4, Vec3};
use mycelium_api::{
    Camera3d, Component, Decal3d, DirectionalLight3d, Environment3d, Glow3d, GraphicsSettings3d,
    LiveSpecularProbe3d, Mesh3d, PointSpotLight3d, WorldHost, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId};
use rustc_hash::FxHashMap;
use sgl_3d::settings::Settings;
use sgl_3d::timing::GpuTiming;
use sgl_3d::{
    FrameInput, InstanceId, InstanceState, MaterialOverride, Mobility, ModelId, Renderer, Scene,
    ShaderId, View,
};

use crate::asset_source::AssetSource;
use crate::decal_atlas::DecalAtlasRegistry;
use crate::extract_effects::{
    EffectsExtractorState, step_live_probe_refreshes, sync_decals, sync_glows, sync_live_probes,
};
use crate::lighting::{
    CachedDdgiConfig, TrackedLight, build_frame_input, extract_environment,
    extract_graphics_settings, extract_primary_camera, material_override_for,
    sync_dynamic_gi_cascades, sync_point_spot_lights,
};
use crate::origin::{FloatingOriginTracker, PoseInterpolator};
use crate::primitives::BuiltinPrimitiveModels;

#[derive(Clone, Copy, Debug)]
struct TrackedInstance {
    instance_id: InstanceId,
    mobility: Mobility,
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

#[derive(Clone, Copy, Debug, Default)]
struct CachedComponentIds {
    world_transform: Option<ComponentId>,
    mesh: Option<ComponentId>,
    camera: Option<ComponentId>,
    dir_light: Option<ComponentId>,
    point_spot_light: Option<ComponentId>,
    environment: Option<ComponentId>,
    graphics_settings: Option<ComponentId>,
    decal: Option<ComponentId>,
    live_probe: Option<ComponentId>,
    glow: Option<ComponentId>,
}

/// Zero-steady-state-allocation bridge reading `mycelium_ecs::World` into `sgl_3d::Scene` (`REN-5`..`REN-7`, `REN-10`).
pub struct SceneExtractor {
    primitives: BuiltinPrimitiveModels,
    asset_models: FxHashMap<AssetId, ModelId>,
    asset_shaders: FxHashMap<AssetId, ShaderId>,
    tracked_instances: FxHashMap<EntityId, TrackedInstance>,
    instance_to_entity: FxHashMap<InstanceId, (EntityId, LineageId)>,
    tracked_lights: FxHashMap<EntityId, TrackedLight>,
    effects: EffectsExtractorState,
    stale_entities: Vec<EntityId>,
    comp_ids: CachedComponentIds,
    seen_mark: u64,
    last_world_tick: u64,
    last_camera_pos: Option<Vec3>,
    pending_camera_cut: bool,
    last_ddgi: CachedDdgiConfig,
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
            asset_shaders: FxHashMap::default(),
            tracked_instances: FxHashMap::default(),
            instance_to_entity: FxHashMap::default(),
            tracked_lights: FxHashMap::default(),
            effects: EffectsExtractorState::default(),
            stale_entities: Vec::new(),
            comp_ids: CachedComponentIds::default(),
            seen_mark: 0,
            last_world_tick: 0,
            last_camera_pos: None,
            pending_camera_cut: false,
            last_ddgi: CachedDdgiConfig::default(),
        })
    }

    #[must_use]
    pub const fn primitives(&self) -> BuiltinPrimitiveModels {
        self.primitives
    }

    pub fn register_asset_model(&mut self, asset: AssetId, model: ModelId) {
        self.asset_models.insert(asset, model);
    }

    pub fn register_asset_shader(&mut self, asset: AssetId, shader: ShaderId) {
        self.asset_shaders.insert(asset, shader);
    }

    /// Resolve a rendered `sgl_3d::InstanceId` back to `(EntityId, LineageId)` (`REN-12`).
    #[must_use]
    pub fn lookup_entity(&self, instance: InstanceId) -> Option<(EntityId, LineageId)> {
        self.instance_to_entity.get(&instance).copied()
    }

    /// Snapshot current `curr_wt` into `prev_wt` across all tracked entities before advancing a fixed sim tick.
    pub fn capture_previous_poses(&mut self) {
        for tracked in self.tracked_instances.values_mut() {
            tracked.prev_wt = tracked.curr_wt;
        }
        for (prev, curr) in self.effects.glow_poses.values_mut() {
            *prev = *curr;
        }
    }

    /// Force `camera_cut = true` on the next extracted frame.
    pub fn mark_camera_cut(&mut self) {
        self.pending_camera_cut = true;
    }

    /// Adjust tracked render-relative camera and DDGI origins after `Scene::move_origin(delta)` so
    /// chunk crossings never trigger false `camera_cut` resets or redundant DDGI uploads (`REN-2`).
    pub fn on_origin_moved(&mut self, delta: Vec3) {
        if let Some(pos) = &mut self.last_camera_pos {
            *pos -= delta;
        }
        for i in 0..self.last_ddgi.count {
            self.last_ddgi.origins[i] -= delta;
        }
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
        let (Some(cam_cid), Some(wt_cid)) = (self.comp_ids.camera, self.comp_ids.world_transform)
        else {
            return ChunkCoord::ZERO;
        };
        let mut best_priority = i32::MIN;
        let mut best_entity: Option<EntityId> = None;
        let mut best_chunk = ChunkCoord::ZERO;
        let required = [cam_cid, wt_cid];
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            let cam_sz = Camera3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let cam =
                    Camera3d::read_component_bytes(&cols[0][row * cam_sz..(row + 1) * cam_sz]);
                if !cam.active {
                    continue;
                }
                let better = match best_entity {
                    None => true,
                    Some(prev) => {
                        cam.priority > best_priority
                            || (cam.priority == best_priority && entity < prev)
                    }
                };
                if better {
                    let wt = WorldTransform3d::read_component_bytes(
                        &cols[1][row * wt_sz..(row + 1) * wt_sz],
                    );
                    best_priority = cam.priority;
                    best_entity = Some(entity);
                    best_chunk = wt.chunk;
                }
            }
        });
        best_chunk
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
        self.sync_world_entities_and_lights(
            world,
            scene,
            device,
            queue,
            origin,
            interpolator,
            decal_atlas,
            assets,
            alpha,
        )?;

        let (camera, cam_vis_mask, mut cam_cut) = extract_primary_camera(
            world,
            self.comp_ids.camera,
            self.comp_ids.world_transform,
            origin,
            interpolator,
            viewport_size,
            &mut self.last_camera_pos,
        );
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
        sync_dynamic_gi_cascades(
            scene,
            device,
            camera.eye,
            origin,
            &env,
            settings,
            &mut self.last_ddgi,
        );

        Ok(build_frame_input(
            world,
            self.comp_ids.dir_light,
            self.comp_ids.world_transform,
            camera,
            cam_vis_mask,
            cam_cut,
            elapsed_seconds,
            frame_time_ms,
            &env,
        ))
    }

    /// Sync ECS meshes/lights/decals/probes into `scene` and build a `FrameInput` for a secondary
    /// `AgentView` camera without mutating primary-camera cut tracking or DDGI cascades (`REN-11`).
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
        assets: &mut AssetSource,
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
            assets,
            alpha,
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
        Ok(self.build_secondary_frame_input(world, camera, elapsed_seconds, frame_time_ms))
    }

    /// Build a `FrameInput` for a secondary `AgentView` camera reusing the scene already synced
    /// by `extract` in the same frame (avoids double ECS scans and preserves `PlayerView` billboard
    /// `Glow3d` orientation, `REN-11`).
    #[must_use]
    pub fn build_secondary_frame_input(
        &mut self,
        world: &World,
        camera: sgl_3d::Camera,
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> FrameInput {
        self.resolve_component_ids(world);
        let env = extract_environment(world, self.comp_ids.environment);
        build_frame_input(
            world,
            self.comp_ids.dir_light,
            self.comp_ids.world_transform,
            camera,
            0,
            true,
            elapsed_seconds,
            frame_time_ms,
            &env,
        )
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
        assets: &mut AssetSource,
        alpha: f32,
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
            alpha,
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
        alpha: f32,
        out_err: &mut Option<String>,
    ) {
        let (Some(mesh_cid), Some(wt_cid)) = (self.comp_ids.mesh, self.comp_ids.world_transform)
        else {
            return;
        };
        let mark = self.seen_mark;
        let required = [mesh_cid, wt_cid];
        let primitives = self.primitives;
        let asset_models = &self.asset_models;
        let tracked = &mut self.tracked_instances;
        let instance_to_entity = &mut self.instance_to_entity;

        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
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

                let model_id = if mesh.primitive_kind == 3 {
                    let Some(&m) = asset_models.get(&mesh.asset) else {
                        continue;
                    };
                    m
                } else if let Some(m) = primitives.model_for_primitive(mesh.primitive_kind) {
                    m
                } else {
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

                if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    entry.curr_wt = wt;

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
                            if let Err(err) = scene.set_instance(queue, entry.instance_id, state) {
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
                            if let Err(err) = scene.set_instance(queue, entry.instance_id, state) {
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
                        if let Err(err) =
                            scene.set_instance_shader_data(queue, entry.instance_id, shader_data)
                        {
                            *out_err = Some(format!("set_instance_shader_data failed: {err}"));
                            return;
                        }
                        entry.last_shader_data = shader_data;
                    }
                } else {
                    let mobility = if is_static {
                        Mobility::Static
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
                    tracked.insert(
                        entity,
                        TrackedInstance {
                            instance_id,
                            mobility,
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
                }
            }
        });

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
