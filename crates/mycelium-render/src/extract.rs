//! Zero-steady-state-allocation ECS -> `sgl_3d::Scene` + `FrameInput` extractor (`REN-5`..`REN-7`, `REN-10`).

use glam::{Mat4, Vec3, Vec4};
use mycelium_api::{
    Camera3d, Component, DirectionalLight3d, Environment3d, Mesh3d, PointSpotLight3d, WorldHost,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId};
use rustc_hash::FxHashMap;
use sgl_3d::{
    BloomParameters, Exposure, Fog, FrameEnvironment, FrameInput, HemisphereLight, InstanceId,
    InstanceState, MaterialOverride, Mobility, ModelId, Scene, ShaderId, Sky,
};

use crate::lighting::{
    TrackedLight, extract_directional_lights, extract_environment, extract_primary_camera,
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
}

/// Zero-steady-state-allocation bridge reading `mycelium_ecs::World` into `sgl_3d::Scene` (`REN-5`..`REN-7`, `REN-10`).
pub struct SceneExtractor {
    primitives: BuiltinPrimitiveModels,
    asset_models: FxHashMap<AssetId, ModelId>,
    asset_shaders: FxHashMap<AssetId, ShaderId>,
    tracked_instances: FxHashMap<EntityId, TrackedInstance>,
    instance_to_entity: FxHashMap<InstanceId, (EntityId, LineageId)>,
    tracked_lights: FxHashMap<EntityId, TrackedLight>,
    stale_entities: Vec<EntityId>,
    comp_ids: CachedComponentIds,
    seen_mark: u64,
    last_world_tick: u64,
    last_camera_pos: Option<Vec3>,
    pending_camera_cut: bool,
    last_ddgi_enabled: bool,
    last_ddgi_center: Option<Vec3>,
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
            stale_entities: Vec::new(),
            comp_ids: CachedComponentIds::default(),
            seen_mark: 0,
            last_world_tick: 0,
            last_camera_pos: None,
            pending_camera_cut: false,
            last_ddgi_enabled: false,
            last_ddgi_center: None,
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
    }

    /// Force `camera_cut = true` on the next extracted frame.
    pub fn mark_camera_cut(&mut self) {
        self.pending_camera_cut = true;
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

    /// Extract entities, lights, environment, DDGI cascades, and primary camera from `world` into
    /// `scene` and `FrameInput` with zero steady-state heap allocations (`REN-5`..`REN-7`, `REN-10`).
    #[allow(clippy::too_many_arguments)]
    pub fn extract(
        &mut self,
        world: &World,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        alpha: f32,
        viewport_size: [u32; 2],
        elapsed_seconds: f64,
        frame_time_ms: f32,
    ) -> Result<FrameInput, String> {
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
            self.comp_ids.point_spot_light,
            self.comp_ids.world_transform,
            &mut self.tracked_lights,
            &mut self.stale_entities,
            self.seen_mark,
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

        let env = extract_environment(world, self.comp_ids.environment);
        sync_dynamic_gi_cascades(
            scene,
            device,
            camera.eye,
            env.dynamic_gi,
            &mut self.last_ddgi_enabled,
            &mut self.last_ddgi_center,
        );

        let mut input = FrameInput::new(camera);
        input.camera_cut = cam_cut;
        input.elapsed_seconds = elapsed_seconds;
        input.frame_time_ms = frame_time_ms;
        input.visibility_mask = cam_vis_mask;
        input.directional_lights = extract_directional_lights(
            world,
            self.comp_ids.dir_light,
            self.comp_ids.world_transform,
        );
        input.hemisphere_light = HemisphereLight {
            sky_color: env.sky_color.max(Vec3::ZERO).to_array(),
            ground_color: env.ground_color.max(Vec3::ZERO).to_array(),
            intensity: env.ambient_intensity.max(0.0),
        };
        input.environment = if env.procedural_sky {
            FrameEnvironment::Sky(Sky::default())
        } else {
            FrameEnvironment::None
        };
        input.atmosphere = env.fog_density > 0.0;
        input.fog = Fog {
            density: env.fog_density.max(0.0),
            albedo: env.fog_color.clamp(Vec3::ZERO, Vec3::ONE).to_array(),
            ..Fog::default()
        };
        input.bloom = BloomParameters {
            intensity: env.bloom_strength.clamp(0.0, 1.0),
        };
        input.exposure = Exposure {
            stops: env.exposure_ev100 - 10.0,
            automatic: None,
        };
        Ok(input)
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
                let visible = mesh.visible && flags.contains(EntityFlags::VISIBLE);
                let capture_visible = visible && mesh.casts_shadow;
                let override_val = material_override_for(&mesh);
                let shader_data = mesh.shader_data.to_array();

                if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    entry.curr_wt = wt;

                    if entry.mobility == Mobility::Static {
                        if entry.last_raw_wt != wt
                            || entry.last_model != model_id
                            || entry.last_mesh != mesh
                        {
                            let pose = origin.relative_mat4(&wt);
                            let state = InstanceState {
                                model: model_id,
                                pose,
                                visible,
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
                        }
                    } else {
                        let interp = interpolator.interpolate(
                            &entry.prev_wt,
                            &wt,
                            origin.render_origin_chunk,
                            origin.chunk_size,
                            alpha,
                        );
                        let prev_vis = entry.last_mesh.visible;
                        let prev_cast = entry.last_mesh.casts_shadow;
                        if entry.last_submitted_pose != interp.matrix
                            || entry.last_model != model_id
                            || prev_vis != visible
                            || prev_cast != mesh.casts_shadow
                        {
                            let state = InstanceState {
                                model: model_id,
                                pose: interp.matrix,
                                visible,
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
                        visible,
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
        if self.comp_ids.world_transform.is_none() {
            self.comp_ids.world_transform =
                world.component_id_by_slug(WorldTransform3d::SCHEMA.slug);
        }
        if self.comp_ids.mesh.is_none() {
            self.comp_ids.mesh = world.component_id_by_slug(Mesh3d::SCHEMA.slug);
        }
        if self.comp_ids.camera.is_none() {
            self.comp_ids.camera = world.component_id_by_slug(Camera3d::SCHEMA.slug);
        }
        if self.comp_ids.dir_light.is_none() {
            self.comp_ids.dir_light = world.component_id_by_slug(DirectionalLight3d::SCHEMA.slug);
        }
        if self.comp_ids.point_spot_light.is_none() {
            self.comp_ids.point_spot_light =
                world.component_id_by_slug(PointSpotLight3d::SCHEMA.slug);
        }
        if self.comp_ids.environment.is_none() {
            self.comp_ids.environment =
                world.component_id_by_slug(<Environment3d as Component>::SCHEMA.slug);
        }
    }
}

fn material_override_for(mesh: &Mesh3d) -> MaterialOverride {
    if mesh.base_color == Vec4::ONE && mesh.emissive == Vec3::ZERO {
        MaterialOverride::default()
    } else {
        MaterialOverride {
            tint: [
                mesh.base_color.x.max(0.0),
                mesh.base_color.y.max(0.0),
                mesh.base_color.z.max(0.0),
            ],
            alpha: mesh.base_color.w.clamp(0.0, 1.0),
            emissive: mesh.emissive.max(Vec3::ZERO).to_array(),
        }
    }
}
