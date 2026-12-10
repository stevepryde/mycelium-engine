//! Camera pose, unprojection, observation channel/preset types, and CPU pixel picking (`REN-11`, `REN-12`).

use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

use glam::{Mat4, Vec3, camera};
use mycelium_api::{SpatialQueryBackend, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityId, LineageId};

use crate::semantic_raster::{gather_mesh_proxies, intersect_proxy};

/// Camera pose specification for `AgentView` (`REN-11`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentCameraPose {
    pub eye: WorldPos3d,
    pub look_at: WorldPos3d,
    pub up: Vec3,
    pub fov_y_degrees: f32,
    pub orthographic: bool,
    pub ortho_height: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for AgentCameraPose {
    fn default() -> Self {
        Self {
            eye: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(0.0, 2.0, 6.0)),
            look_at: WorldPos3d::default(),
            up: Vec3::Y,
            fov_y_degrees: 60.0,
            orthographic: false,
            ortho_height: 12.0,
            near: 0.1,
            far: 2000.0,
        }
    }
}

impl AgentCameraPose {
    /// Compute `(eye_rel, view, projection)` relative to `render_origin_chunk` (`REN-2`, `REN-11`).
    #[must_use]
    pub fn view_and_proj(
        &self,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        aspect: f32,
    ) -> (Vec3, Mat4, Mat4) {
        let eye_rel = self.eye.relative_to(render_origin_chunk, chunk_size);
        let target_rel = self.look_at.relative_to(render_origin_chunk, chunk_size);
        let forward = (target_rel - eye_rel)
            .try_normalize()
            .unwrap_or(Vec3::NEG_Z);
        let up_req = self.up.try_normalize().unwrap_or(Vec3::Y);
        let up_safe = if forward.cross(up_req).length_squared() < 1e-6 {
            if forward.y.abs() > 0.9 {
                Vec3::Z
            } else {
                Vec3::Y
            }
        } else {
            up_req
        };
        let view = camera::rh::view::look_to_mat4(eye_rel, forward, up_safe);
        let near = self.near.max(0.001);
        let far = self.far.max(near + 0.1);
        let aspect = aspect.max(1e-4);
        let projection = if self.orthographic {
            let half_h = (self.ortho_height * 0.5).max(0.01);
            let half_w = half_h * aspect;
            camera::rh::proj::directx::orthographic(-half_w, half_w, -half_h, half_h, far, near)
        } else {
            let fov_rad = self.fov_y_degrees.clamp(5.0, 170.0).to_radians();
            sgl_3d::perspective(fov_rad, aspect, near)
        };
        (eye_rel, view, projection)
    }

    /// Combined `projection * view` matrix relative to `render_origin_chunk`.
    #[must_use]
    pub fn view_proj_matrix(
        &self,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        aspect: f32,
    ) -> Mat4 {
        let (_, view, proj) = self.view_and_proj(render_origin_chunk, chunk_size, aspect);
        proj * view
    }

    /// Build an `sgl_3d::Camera` relative to `render_origin_chunk`.
    #[must_use]
    pub fn to_sgl_camera(
        &self,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        aspect: f32,
    ) -> sgl_3d::Camera {
        let (eye, view, projection) = self.view_and_proj(render_origin_chunk, chunk_size, aspect);
        sgl_3d::Camera {
            view,
            projection,
            eye,
        }
    }

    /// Unproject pixel `(x, y)` (top-left origin) into a world-space ray `(origin, unit_dir)` (`REN-12`).
    #[must_use]
    pub fn unproject_pixel_ray(
        &self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        chunk_size: f32,
    ) -> (WorldPos3d, Vec3) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        let ndc_x = ((x as f32 + 0.5) / w) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((y as f32 + 0.5) / h) * 2.0;
        let aspect = w / h;

        let origin_chunk = self.eye.chunk;
        let inv_vp = self
            .view_proj_matrix(origin_chunk, chunk_size, aspect)
            .inverse();

        // DirectX reversed-Z maps near plane to z = 1.0; z = 0.25 avoids w = 0 for infinite perspective.
        let p_near = inv_vp.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
        let p_mid = inv_vp.project_point3(Vec3::new(
            ndc_x,
            ndc_y,
            if self.orthographic { 0.0 } else { 0.25 },
        ));
        let fallback_dir = self
            .eye
            .delta_to(self.look_at, chunk_size)
            .try_normalize()
            .unwrap_or(Vec3::NEG_Z);
        let dir = (p_mid - p_near).try_normalize().unwrap_or(fallback_dir);

        if self.orthographic {
            let ray_origin =
                WorldPos3d::from_chunk_and_local_normalized(origin_chunk, p_near, chunk_size);
            (ray_origin, dir)
        } else {
            (self.eye, dir)
        }
    }
}

/// Output channels supported by `RenderBridge::observe_view` (`AGT-7`, `REN-12`, `CAP-2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ObserveChannel {
    Rgb,
    Annotated,
    Depth,
    Normal,
    Segmentation,
}

impl ObserveChannel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rgb => "rgb",
            Self::Annotated => "annotated",
            Self::Depth => "depth",
            Self::Normal => "normal",
            Self::Segmentation => "segmentation",
        }
    }
}

/// Multi-angle view composition presets for `RenderBridge::observe_view` (`CAP-3`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ObservePreset {
    #[default]
    Single,
    Turntable4,
    OrthoTopMap,
    BeforeAfter,
}

/// 3D world-space pin marker overlay passed to `observe_view` (`CAP-2`).
#[derive(Clone, Debug, PartialEq)]
pub struct ObservePinMarker {
    pub label: String,
    pub pos: WorldPos3d,
}

/// 3D world-space `@zone` volume wireframe overlay passed to `observe_view` (`CAP-2`).
#[derive(Clone, Debug, PartialEq)]
pub struct ObserveZoneMarker {
    pub label: String,
    pub center: WorldPos3d,
    pub half_extents: Vec3,
    pub cylinder: bool,
}

/// Encoded PNG output bundle returned by `RenderBridge::observe_view` (`AGT-7`).
#[derive(Clone, Debug, Default)]
pub struct ObserveOutput {
    pub width: u32,
    pub height: u32,
    pub channels: BTreeMap<String, Vec<u8>>,
    pub visible_entities: Vec<u64>,
}

/// Resolved entity, world coordinate, surface normal, material, and source lineage at a pixel (`REN-12`).
#[derive(Clone, Debug, PartialEq)]
pub struct PickedPixel {
    pub entity: Option<EntityId>,
    pub world_pos: WorldPos3d,
    pub normal: Vec3,
    pub material: String,
    pub lineage: LineageId,
}

/// Cast a ray through pixel `(x, y)` using `pose` and resolve exact world hit via `spatial` (`REN-12`).
#[must_use]
pub fn pick_pixel(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    pose: &AgentCameraPose,
    spatial: &dyn SpatialQueryBackend,
) -> Option<PickedPixel> {
    if width == 0 || height == 0 || x >= width || y >= height {
        return None;
    }
    let chunk_size = spatial.chunk_size();
    let (ray_origin, ray_dir) = pose.unproject_pixel_ray(x, y, width, height, chunk_size);
    let max_dist = (pose.far - pose.near).max(1.0);
    let hit = spatial.pick_ray3d(ray_origin, ray_dir, max_dist, u32::MAX)?;
    let world_pos = ray_origin.add_offset(ray_dir * hit.distance, chunk_size);
    let material = lineage_material_name(hit.lineage);
    Some(PickedPixel {
        entity: hit.entity,
        world_pos,
        normal: hit.normal.normalize_or(Vec3::Y),
        material,
        lineage: hit.lineage,
    })
}

/// Cast a ray through pixel `(x, y)` using `pose`, combining `spatial.pick_ray3d(...)` with a
/// collider-less visible `Mesh3d` + `WorldTransform3d` oriented-box/sphere fallback in `world` (`REN-12`, `CAP-3`).
#[must_use]
pub fn pick_pixel_with_world(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    pose: &AgentCameraPose,
    spatial: &dyn SpatialQueryBackend,
    world: &World,
) -> Option<PickedPixel> {
    if width == 0 || height == 0 || x >= width || y >= height {
        return None;
    }
    let chunk_size = spatial.chunk_size();
    let (ray_origin, raw_dir) = pose.unproject_pixel_ray(x, y, width, height, chunk_size);
    let ray_dir = raw_dir.normalize_or_zero();
    if ray_dir == Vec3::ZERO {
        return None;
    }
    let max_dist = (pose.far - pose.near).max(1.0);
    let spatial_hit = spatial
        .pick_ray3d(ray_origin, ray_dir, max_dist, u32::MAX)
        .filter(|h| h.distance >= 0.0 && h.distance <= max_dist);

    let origin_chunk = ray_origin.chunk;
    let origin_rel = ray_origin.relative_to(origin_chunk, chunk_size);
    let proxies = gather_mesh_proxies(world, origin_chunk, chunk_size);
    let mut best_mesh: Option<(f32, Vec3, EntityId)> = None;
    for proxy in &proxies {
        if let Some((t, n)) = intersect_proxy(proxy, origin_rel, ray_dir)
            && t > 0.0
            && t <= max_dist
            && best_mesh.is_none_or(|(bt, _, _)| t < bt)
        {
            best_mesh = Some((t, n, proxy.entity));
        }
    }

    if let Some((mt, mn, me)) = best_mesh
        && spatial_hit
            .as_ref()
            .is_none_or(|sh| sh.entity != Some(me) && mt < sh.distance)
    {
        let lineage = world
            .entities()
            .get(me)
            .map_or(LineageId::DYNAMIC, |s| s.lineage);
        return Some(PickedPixel {
            entity: Some(me),
            world_pos: ray_origin.add_offset(ray_dir * mt, chunk_size),
            normal: mn.normalize_or(Vec3::Y),
            material: lineage_material_name(lineage),
            lineage,
        });
    }

    let hit = spatial_hit?;
    Some(PickedPixel {
        entity: hit.entity,
        world_pos: ray_origin.add_offset(ray_dir * hit.distance, chunk_size),
        normal: hit.normal.normalize_or(Vec3::Y),
        material: lineage_material_name(hit.lineage),
        lineage: hit.lineage,
    })
}

fn lineage_material_name(lineage: LineageId) -> String {
    if lineage == LineageId::DYNAMIC {
        "default".to_owned()
    } else {
        format!("lineage_{}", lineage.0)
    }
}

pub(crate) fn ortho_top_pose(pose: &AgentCameraPose, chunk_size: f32) -> AgentCameraPose {
    AgentCameraPose {
        eye: pose.look_at.add_offset(Vec3::Y * 50.0, chunk_size),
        look_at: pose.look_at,
        up: Vec3::NEG_Z,
        fov_y_degrees: pose.fov_y_degrees,
        orthographic: true,
        ortho_height: pose.ortho_height.max(12.0),
        near: 0.1,
        far: 500.0,
    }
}

pub(crate) fn turntable_poses(pose: &AgentCameraPose, chunk_size: f32) -> [AgentCameraPose; 4] {
    let radius = pose
        .eye
        .delta_to(pose.look_at, chunk_size)
        .length()
        .max(3.0);
    let specs = [
        (0.0_f32, 0.25_f32),
        (FRAC_PI_2, 0.25_f32),
        (PI, 0.25_f32),
        (FRAC_PI_4, 0.65_f32),
    ];
    specs.map(|(yaw, pitch)| {
        let dir = Vec3::new(
            pitch.cos() * yaw.sin(),
            pitch.sin(),
            pitch.cos() * yaw.cos(),
        );
        AgentCameraPose {
            eye: pose.look_at.add_offset(dir * radius, chunk_size),
            look_at: pose.look_at,
            up: Vec3::Y,
            fov_y_degrees: pose.fov_y_degrees,
            orthographic: false,
            ortho_height: pose.ortho_height,
            near: pose.near,
            far: pose.far,
        }
    })
}

pub(crate) fn blit_quadrant(
    dst: &mut [u8],
    dst_w: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    qx: u32,
    qy: u32,
) {
    let src_row_bytes = (src_w * 4) as usize;
    let dst_row_bytes = (dst_w * 4) as usize;
    let dst_x_bytes = (qx * 4) as usize;
    for y in 0..src_h {
        let s0 = (y as usize) * src_row_bytes;
        let d0 = ((qy + y) as usize) * dst_row_bytes + dst_x_bytes;
        dst[d0..d0 + src_row_bytes].copy_from_slice(&src[s0..s0 + src_row_bytes]);
    }
}
