//! Scene-wide water simulation and receivers. All spatial inputs are render-relative.
use glam::{Vec3, Vec3Swizzles};
use mycelium_api::{
    Ocean3d, PlanarReflector3d, WaterCaustics3d, WaterField3d, WaterMedium3d, WaterObstacle3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, EntityFlags, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::{
    AlphaMode, MaterialId, PlanarReflector, PlanarReflectorId, Scene, SceneError, ShaderResourceId,
    WaterCaustics, WaterField, WaterImpulse, WaterMedium, settings::OceanQuality,
};

use crate::{
    FloatingOriginTracker, PoseInterpolator, RenderDevice,
    extract_fx::{matches, single, visit},
    extract_ocean::Sea,
    glb_loader::GlbModelRegistry,
    materials::PbrMaterialRegistry,
    origin::normalize_quat_or_identity,
    shaders::{ShaderRegistry, WaterInputs},
};

const MAX_SGL_IMPULSES: usize = 12;

fn corner(center: Vec3, extent: f32) -> Vec3 {
    center - Vec3::new(extent * 0.5, 0., extent * 0.5)
}

pub(crate) fn is_opaque_or_masked(v: &sgl_3d::SurfaceMaterial) -> bool {
    !matches!(v.alpha, AlphaMode::Blend { .. }) && v.transmission <= 0.
}

pub(crate) fn transmitting_top(v: &sgl_3d::SurfaceMaterial) -> bool {
    matches!(
        v.alpha,
        AlphaMode::Blend {
            receives_screen_space_reflections: true,
            ..
        }
    ) && v.transmission > 0.
        && !v.unlit
}

pub(crate) fn eligible_planar(v: &sgl_3d::SurfaceMaterial) -> bool {
    is_opaque_or_masked(v) || transmitting_top(v)
}

pub(crate) fn eligible_caustics(v: &sgl_3d::SurfaceMaterial) -> bool {
    !v.unlit && is_opaque_or_masked(v)
}

fn receiver(
    glbs: &GlbModelRegistry,
    asset: AssetId,
    shader: AssetId,
    eligible: impl Fn(MaterialId) -> bool,
) -> Option<MaterialId> {
    glbs.variants()
        .filter(|(key, _)| matches(*key, asset, shader))
        .filter(|(_, model)| model.materials.first().is_some_and(|&m| eligible(m)))
        .min_by_key(|(key, _)| (key.asset.0, key.shader.0))
        .and_then(|(_, model)| model.materials.first().copied())
}

struct Plane {
    owner: EntityId,
    id: PlanarReflectorId,
    target: PlanarReflector3d,
}

#[derive(Clone, Copy, PartialEq)]
struct AuthoredMedium {
    owner: EntityId,
    comp: WaterMedium3d,
    wt: WorldTransform3d,
    surface: MaterialId,
    field: Option<ShaderResourceId>,
    field_wt: Option<WorldTransform3d>,
    ocean: Option<ShaderResourceId>,
}

struct Field {
    owner: EntityId,
    id: ShaderResourceId,
    wt: WorldTransform3d,
    origin: Vec3,
    config: WaterField3d,
    advanced: bool,
    step_dt: f32,
    remainder: f64,
    sgl_deferred: usize,
    queued: [WaterImpulse; MAX_SGL_IMPULSES],
    queued_len: usize,
}

impl Field {
    fn new(
        owner: EntityId,
        id: ShaderResourceId,
        wt: WorldTransform3d,
        origin: Vec3,
        config: WaterField3d,
    ) -> Self {
        let spacing = config.extent / config.resolution.max(1) as f32;
        let step_dt = (0.5 * spacing / (9.81 * config.depth).sqrt()).min(0.01);
        Self {
            owner,
            id,
            wt,
            origin,
            config,
            advanced: false,
            step_dt,
            remainder: 0.,
            sgl_deferred: 0,
            queued: [WaterImpulse {
                center: [0.; 2],
                radius: 0.1,
                height: 0.,
            }; MAX_SGL_IMPULSES],
            queued_len: 0,
        }
    }

    fn enqueue_impulses(&mut self, c: WaterField3d) {
        let count = (c.impulse_count as usize).min(c.impulses.len());
        for p in c.impulses.iter().take(count) {
            if !p.x.is_finite()
                || !p.y.is_finite()
                || !p.z.is_finite()
                || !p.w.is_finite()
                || p.z <= 0.
                || !(0.0..=c.extent).contains(&p.x)
                || !(0.0..=c.extent).contains(&p.y)
            {
                continue;
            }
            let impulse = WaterImpulse {
                center: [p.x, p.y],
                radius: p.z,
                height: p.w,
            };
            if self.queued_len < MAX_SGL_IMPULSES {
                self.queued[self.queued_len] = impulse;
                self.queued_len += 1;
            } else {
                // Keep the freshest impulses when a producer bursts faster than SGL's 12-impulse cap.
                self.queued.rotate_left(1);
                self.queued[MAX_SGL_IMPULSES - 1] = impulse;
            }
        }
    }

    fn advance(
        &mut self,
        scene: &mut Scene,
        c: WaterField3d,
        dt: f32,
        last: &mut Option<(EntityId, u32)>,
    ) -> Result<(), SceneError> {
        if self.config.foam != c.foam {
            scene.set_water_foam(self.id, c.foam)?;
        }
        if self.config.reset_revision != c.reset_revision {
            scene.reset_water(self.id)?;
            self.advanced = false;
            self.remainder = 0.;
            self.sgl_deferred = 0;
            self.queued_len = 0;
        }
        self.config = c;
        if self.advanced || !dt.is_finite() || dt <= 0. {
            return Ok(());
        }
        let serial = (self.owner, c.impulse_serial);
        if *last != Some(serial) {
            self.enqueue_impulses(c);
            *last = Some(serial);
        }
        let room = MAX_SGL_IMPULSES.saturating_sub(self.sgl_deferred);
        let take = self.queued_len.min(room);
        let accepted = match scene.advance_water(self.id, dt, &self.queued[..take]) {
            Ok(accepted) => {
                if take > 0 {
                    self.queued.copy_within(take..self.queued_len, 0);
                    self.queued_len -= take;
                }
                accepted
            }
            Err(SceneError::InvalidShaderResource(_)) if take > 0 => {
                // Advance time alone so SGL drains any previously deferred impulses instead of stalling.
                scene.advance_water(self.id, dt, &[])?
            }
            Err(err) => return Err(err),
        };
        let elapsed = self.remainder + f64::from(accepted);
        let step_dt = f64::from(self.step_dt);
        let ticks = (elapsed / step_dt) as usize;
        self.remainder = elapsed - ticks as f64 * step_dt;
        if ticks > 0 {
            self.sgl_deferred = 0;
        } else {
            self.sgl_deferred = (self.sgl_deferred + take).min(MAX_SGL_IMPULSES);
        }
        self.advanced = true;
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WaterExtractorState {
    field: Option<Field>,
    last_serial: Option<(EntityId, u32)>,
    obstacles: Vec<[usize; 4]>,
    scratch: Vec<[usize; 4]>,
    planes: Vec<Plane>,
    plane_poses: FxHashMap<EntityId, (WorldTransform3d, WorldTransform3d)>,
    wanted: Vec<(EntityId, PlanarReflector3d, PlanarReflector)>,
    sea: Option<Sea>,
    caustics: Option<WaterCaustics>,
    medium_authored: Option<AuthoredMedium>,
    medium_active: Option<WaterMedium>,
    retired: Vec<ShaderResourceId>,
}

impl WaterExtractorState {
    pub fn shift(&mut self, delta: Vec3) {
        // SGL moves the plane, instances and both basin descriptors itself.
        if let Some(field) = &mut self.field {
            field.origin -= delta;
        }
        if let Some(sea) = &mut self.sea {
            sea.position -= delta;
        }
        if let Some(c) = &mut self.caustics {
            c.origin -= delta;
        }
        if let Some(m) = &mut self.medium_active {
            m.bounds[0] -= delta;
            m.bounds[1] -= delta;
            if let Some(field_origin) = &mut m.field_origin {
                *field_origin -= delta.xz();
            }
        }
    }

    pub fn finish(&mut self, scene: &mut Scene) -> Result<(), SceneError> {
        if let Some(f) = &mut self.field {
            f.advanced = false;
        }
        self.retire_unused(scene)
    }

    /// Free any retired GPU resources that SGL no longer holds for a pending frame.
    /// Safe to invoke after inspection-only views so detached fields do not accumulate.
    pub fn retire_unused(&mut self, scene: &mut Scene) -> Result<(), SceneError> {
        let mut idx = self.retired.len();
        while idx > 0 {
            idx -= 1;
            let id = self.retired[idx];
            match scene.remove_shader_resource(id) {
                Ok(()) | Err(SceneError::UnknownShaderResource) => {
                    self.retired.swap_remove(idx);
                }
                Err(SceneError::ShaderResourceInUse) => {
                    // Still referenced by an unfinished frame's history; keep for next primary finish.
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    pub fn retiring_material(&mut self, scene: &mut Scene, id: MaterialId) {
        if scene.water_medium().is_some_and(|m| m.surface == id) {
            scene
                .set_water_medium(None)
                .expect("detaching a medium is unconditional");
            self.medium_authored = None;
            self.medium_active = None;
        }
        if self.caustics.is_some_and(|c| c.receiver == id) {
            scene
                .set_water_caustics(None)
                .expect("detaching caustics is unconditional");
            self.caustics = None;
        }
    }

    fn collect_obstacles(
        &mut self,
        world: &World,
        chunk_size: f32,
        field_wt: WorldTransform3d,
        c: WaterField3d,
    ) {
        self.scratch.clear();
        let side = c.resolution as f32;
        let half_extent = Vec3::new(c.extent * 0.5, 0., c.extent * 0.5);
        let cell = |p: f32| (p * side / c.extent - 0.5).ceil().clamp(0., side) as usize;
        visit(world, false, |_, b: WaterObstacle3d, t, _| {
            if !b.active {
                return;
            }
            // Compute obstacle offset directly relative to the field entity so camera
            // origin shifts never introduce f32 cancellation into cell rasterization.
            let chunk_delta = (t.chunk.to_ivec3() - field_wt.chunk.to_ivec3()).as_vec3();
            let p = chunk_delta * chunk_size
                + (t.local_position - field_wt.local_position)
                + half_extent;
            let lo = p - b.half_extents;
            let hi = p + b.half_extents;
            if lo.y > 0. || hi.y < -c.depth {
                return;
            }
            let rect = [cell(lo.x), cell(lo.z), cell(hi.x), cell(hi.z)];
            if rect[0] < rect[2] && rect[1] < rect[3] {
                self.scratch.push(rect);
            }
        });
        self.scratch.sort_unstable();
    }

    fn build_obstacle_mask(
        rects: &[[usize; 4]],
        gpu: &RenderDevice,
        resolution: u32,
    ) -> Result<Vec<bool>, SceneError> {
        let side = resolution as usize;
        let mut blocked = Vec::new();
        if !rects.is_empty() {
            // Bound host allocation by the same storage limit as SGL's field.
            let limits = gpu.device.limits();
            if u64::from(resolution).pow(2)
                > limits
                    .max_storage_buffer_binding_size
                    .min(limits.max_buffer_size)
                    / 16
            {
                return Err(SceneError::InvalidShaderResource(
                    "water grid exceeds device limits",
                ));
            }
            blocked.resize(side * side, false);
            for &[x, z, end_x, end_z] in rects {
                for row in z..end_z {
                    blocked[row * side + x..row * side + end_x].fill(true);
                }
            }
        }
        Ok(blocked)
    }

    fn create_field(
        &mut self,
        scene: &mut Scene,
        gpu: &RenderDevice,
        owner: EntityId,
        wt: WorldTransform3d,
        c: WaterField3d,
        min: Vec3,
    ) -> Result<(), SceneError> {
        let blocked = Self::build_obstacle_mask(&self.scratch, gpu, c.resolution)?;
        let id = scene.add_water_field(
            WaterField {
                resolution: c.resolution,
                extent: c.extent,
                depth: c.depth,
                displacement_bound: c.displacement_bound,
                foam: c.foam,
            },
            &blocked,
        )?;
        self.obstacles.clone_from(&self.scratch);
        self.field = Some(Field::new(owner, id, wt, min, c));
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn planes(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        alpha: f32,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        glbs: &GlbModelRegistry,
    ) -> Result<(), SceneError> {
        self.wanted.clear();
        visit(world, true, |id, c: PlanarReflector3d, t, flags| {
            if !c.active {
                return;
            }
            let (pos, rot) = if flags.contains(EntityFlags::STATIC) {
                self.plane_poses.remove(&id);
                (
                    origin.relative_transform(&t),
                    normalize_quat_or_identity(t.rotation),
                )
            } else {
                let (prev, curr) = self.plane_poses.entry(id).or_insert((t, t));
                if *curr != t {
                    *prev = *curr;
                    *curr = t;
                }
                let pose = interpolator.interpolate(
                    prev,
                    curr,
                    origin.render_origin_chunk,
                    origin.chunk_size,
                    alpha,
                );
                (pose.position, pose.rotation)
            };
            let normal = (rot * c.normal).normalize_or_zero();
            let mut reflector = PlanarReflector::new(pos, normal);
            reflector.clip_margin =
                (c.clip_margin.is_finite() && c.clip_margin >= 0.).then_some(c.clip_margin);
            self.wanted.push((id, c, reflector));
        });
        if !self.plane_poses.is_empty() {
            self.plane_poses
                .retain(|eid, _| world.entities().is_alive(*eid));
        }
        if self.wanted.is_empty() && self.planes.is_empty() {
            return Ok(());
        }
        for &(owner, target, plane) in &self.wanted {
            if let Some(p) = self.planes.iter_mut().find(|p| p.owner == owner) {
                if scene.planar_reflector(p.id)? != plane {
                    scene.set_planar_reflector(p.id, plane)?;
                }
                p.target = target;
            } else {
                self.planes.push(Plane {
                    owner,
                    target,
                    id: scene.add_planar_reflector(plane)?,
                });
            }
        }
        for (key, model) in glbs.variants() {
            let selected = self
                .planes
                .iter()
                .filter(|p| {
                    matches(key, p.target.target_asset, p.target.target_shader)
                        && self.wanted.iter().any(|w| w.0 == p.owner)
                })
                .min_by_key(|p| p.owner)
                .map(|p| p.id);
            for &id in &model.materials {
                let mut v = scene.material(id)?;
                let next = selected.filter(|_| eligible_planar(&v));
                if v.planar_reflector != next
                    && (next.is_some()
                        || self.planes.iter().any(|p| Some(p.id) == v.planar_reflector))
                {
                    v.planar_reflector = next;
                    scene.set_material(queue, id, v)?;
                }
            }
        }
        for i in (0..self.planes.len()).rev() {
            if self.wanted.iter().all(|w| w.0 != self.planes[i].owner) {
                scene.remove_planar_reflector(self.planes[i].id)?;
                self.planes.swap_remove(i);
            }
        }
        Ok(())
    }

    fn basins(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        scene: &mut Scene,
        glbs: &GlbModelRegistry,
        materials: &mut PbrMaterialRegistry,
    ) -> Result<(), SceneError> {
        let field_id = self.field.as_ref().map(|f| f.id);
        let field_extent = self.field.as_ref().map(|f| f.config.extent);
        let field_wt = self.field.as_ref().map(|f| f.wt);
        let field_origin_xz = self.field.as_ref().map(|f| f.origin.xz());
        let sea_id = self.sea.as_ref().map(|s| s.id);
        let caustics =
            single(world, origin, true, |c: WaterCaustics3d| c.active).and_then(|(_, c, _, p)| {
                if c.target_material.is_none() {
                    return None;
                }
                let receiver = materials
                    .receiver(c.target_material, |id| {
                        scene.material(id).is_ok_and(|v| eligible_caustics(&v))
                    })
                    .or_else(|| {
                        receiver(glbs, c.target_material, AssetId::NONE, |id| {
                            scene.material(id).is_ok_and(|v| eligible_caustics(&v))
                        })
                    })?;
                Some(WaterCaustics {
                    field: field_id?,
                    receiver,
                    origin: corner(p, c.extent),
                    extent: c.extent,
                    depths: [c.min_depth, c.max_depth],
                    ior: c.ior,
                    light: c.light_slot as usize,
                    attenuation_color: c.attenuation_color.to_array(),
                    attenuation_distance: c.attenuation_distance,
                })
            });
        if caustics != self.caustics {
            scene.set_water_caustics(caustics)?;
            self.caustics = caustics;
        }
        materials.caustics_receiver = caustics.map(|c| c.receiver);

        let medium_spec = single(world, origin, true, |m: WaterMedium3d| m.active).and_then(
            |(owner, m, wt, p)| {
                let surface = receiver(glbs, m.surface_asset, m.surface_shader, |id| {
                    scene.material(id).is_ok_and(|v| {
                        transmitting_top(&v) && (m.surface_shader.is_none() || v.shader.is_some())
                    })
                })?;
                let field = if m.use_water_field {
                    Some(field_id?)
                } else {
                    None
                };
                let ocean = if m.use_ocean { Some(sea_id?) } else { None };
                Some((
                    AuthoredMedium {
                        owner,
                        comp: m,
                        wt,
                        surface,
                        field,
                        field_wt: field.and(field_wt),
                        ocean,
                    },
                    p,
                ))
            },
        );
        let desired_medium = match medium_spec {
            None => {
                self.medium_authored = None;
                self.medium_active = None;
                None
            }
            Some((authored, p)) => {
                if self.medium_authored == Some(authored)
                    && let Some(active) = self.medium_active
                    && scene.water_medium() == Some(active)
                {
                    // Preserve SGL's exact translated bounds across floating-origin shifts.
                    Some(active)
                } else {
                    let h = authored.comp.half_extents_xz;
                    let extent_xz = if authored.field.is_some()
                        && let Some(fe) = field_extent
                        && ((2. * h.x) - fe).abs() <= 1e-4
                        && ((2. * h.y) - fe).abs() <= 1e-4
                    {
                        Vec3::new(fe, authored.comp.depth, fe)
                    } else {
                        Vec3::new(2. * h.x, authored.comp.depth, 2. * h.y)
                    };
                    let min = Vec3::new(
                        p.x - extent_xz.x * 0.5,
                        p.y - extent_xz.y,
                        p.z - extent_xz.z * 0.5,
                    );
                    let max = min + extent_xz;
                    let field_origin = authored.field.and(field_origin_xz).and_then(|fo| {
                        let matches_basin_min = (fo - min.xz()).abs().max_element() <= 1e-4
                            && field_extent.is_some_and(|fe| {
                                (extent_xz.x - fe).abs() <= 1e-4 && (extent_xz.z - fe).abs() <= 1e-4
                            });
                        if matches_basin_min { None } else { Some(fo) }
                    });
                    let active = WaterMedium {
                        surface: authored.surface,
                        bounds: [min, max],
                        extinction: authored.comp.extinction,
                        in_scattering: authored.comp.in_scattering,
                        field: authored.field,
                        field_origin,
                        ocean: authored.ocean,
                    };
                    self.medium_authored = Some(authored);
                    self.medium_active = Some(active);
                    Some(active)
                }
            }
        };
        if scene.water_medium() != desired_medium {
            scene.set_water_medium(desired_medium)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        world: &World,
        origin: &FloatingOriginTracker,
        interpolator: &PoseInterpolator,
        alpha: f32,
        scene: &mut Scene,
        gpu: &RenderDevice,
        glbs: &GlbModelRegistry,
        materials: &mut PbrMaterialRegistry,
        shaders: &mut ShaderRegistry,
        quality: OceanQuality,
        dt: f32,
    ) -> Result<(), SceneError> {
        let basin = single(world, origin, false, |c: WaterField3d| c.active);
        let ocean = single(world, origin, true, |o: Ocean3d| {
            o.active && quality != OceanQuality::Off
        });
        if let Some((_, c, wt, _)) = basin {
            self.collect_obstacles(world, origin.chunk_size, wt, c);
        }
        let in_place_mask_update = self.field.as_ref().is_some_and(|f| {
            basin.is_some_and(|(id, c, _, _)| {
                f.owner == id
                    && f.config.resolution == c.resolution
                    && f.config.extent == c.extent
                    && f.config.depth == c.depth
                    && f.config.displacement_bound == c.displacement_bound
                    && self.obstacles != self.scratch
                    && !self.obstacles.is_empty()
                    && !self.scratch.is_empty()
            })
        });
        let replace = !in_place_mask_update
            && self.field.as_ref().is_some_and(|f| {
                basin.is_none_or(|(id, c, _, _)| {
                    f.owner != id
                        || f.config.resolution != c.resolution
                        || f.config.extent != c.extent
                        || f.config.depth != c.depth
                        || f.config.displacement_bound != c.displacement_bound
                        || self.obstacles != self.scratch
                })
            });
        let remove_sea = self
            .sea
            .as_ref()
            .is_some_and(|s| ocean.is_none_or(|(id, _, _, _)| id != s.owner));
        // Remove live consumers before detaching resource shaders. A field
        // replacement preserves the ocean geometry if both inputs stay live.
        if replace || remove_sea {
            scene.set_water_medium(None)?;
            self.medium_authored = None;
            self.medium_active = None;
        }
        if replace {
            scene.set_water_caustics(None)?;
            self.caustics = None;
            materials.caustics_receiver = None;
            self.retired.push(self.field.take().unwrap().id);
        }
        if replace || remove_sea {
            self.planes(world, origin, interpolator, alpha, scene, &gpu.queue, glbs)?;
        }
        if let Some(sea) = &mut self.sea
            && (remove_sea || (basin.is_none() && sea.requires_field(shaders)))
        {
            sea.clear(scene, shaders)?;
            if remove_sea {
                self.retired.push(sea.id);
                self.sea = None;
            }
        }
        if let Some((owner, c, wt, p)) = basin {
            let min = corner(p, c.extent);
            if let Some(f) = self.field.as_mut() {
                if in_place_mask_update {
                    let blocked = Self::build_obstacle_mask(&self.scratch, gpu, c.resolution)?;
                    scene.set_water_obstacles(f.id, &blocked)?;
                    self.obstacles.clone_from(&self.scratch);
                    f.advanced = false;
                    f.remainder = 0.;
                    f.sgl_deferred = 0;
                    f.queued_len = 0;
                }
            } else {
                self.create_field(scene, gpu, owner, wt, c, min)?;
            }
            let f = self.field.as_mut().unwrap();
            f.wt = wt;
            f.origin = min;
            f.advance(scene, c, dt, &mut self.last_serial)?;
        } else {
            self.last_serial = None;
        }
        if let Some((owner, o, _, _)) = ocean
            && self.sea.is_none()
        {
            self.sea = Some(Sea::new(scene, owner, o)?);
        }
        let shore = match self.field.as_ref() {
            Some(f) => scene.water_shore(f.id)?,
            None => None,
        };
        let inputs = WaterInputs {
            field: self.field.as_ref().map(|f| f.id),
            shore,
            ocean: self.sea.as_ref().map(|s| s.id),
        };
        shaders.sync_inputs(scene, &gpu.queue, inputs)?;
        if let (Some(sea), Some((_, o, _, p))) = (&mut self.sea, ocean) {
            sea.sync(scene, gpu, shaders, o, p, quality)?;
        }
        self.planes(world, origin, interpolator, alpha, scene, &gpu.queue, glbs)?;
        self.basins(world, origin, scene, glbs, materials)
    }
}
