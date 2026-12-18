//! Built-in engine components and events shared across simulation, world, rendering,
//! director tools, and `game-logic` (`WORLD-1`, `PHYS-4`, `NAV-3`, `REN-1`..`REN-9`).

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use mycelium_macros::{Component, Event, SchemaValue, Tune};
use mycelium_schema::{AssetId, ChunkCoord, PodEntityId, SymbolId, fnv1a_64};

/// Local 2D transform (`position`, `rotation` radians, `scale`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "transform2d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct Transform2d {
    pub position: Vec2,
    pub scale: Vec2,
    pub rotation: f32,
    pub z_order: f32,
}

impl Default for Transform2d {
    fn default() -> Self {
        Self {
            position: Vec2::ZERO,
            scale: Vec2::ONE,
            rotation: 0.0,
            z_order: 0.0,
        }
    }
}

/// Local 3D transform relative to parent entity (`WORLD-1`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "transform3d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct Transform3d {
    pub rotation: Quat,
    pub position: Vec3,
    pub _pad0: f32,
    pub scale: Vec3,
    pub _pad1: f32,
}

impl Default for Transform3d {
    fn default() -> Self {
        Self {
            rotation: Quat::IDENTITY,
            position: Vec3::ZERO,
            _pad0: 0.0,
            scale: Vec3::ONE,
            _pad1: 0.0,
        }
    }
}

impl Transform3d {
    #[must_use]
    pub fn from_xyz(x: f32, y: f32, z: f32) -> Self {
        Self {
            position: Vec3::new(x, y, z),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.position)
    }
}

/// Large-world chunked root 3D transform (`(ChunkCoord, LocalPos)`, `WORLD-1`, `D-15`).
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Component)]
#[component(slug = "world_transform3d", replicated, predicted, spatial, pod)]
#[repr(C)]
pub struct WorldTransform3d {
    pub rotation: Quat,
    pub chunk: ChunkCoord,
    pub _pad0: i32,
    pub local_position: Vec3,
    pub _pad1: f32,
    pub scale: Vec3,
    pub _pad2: f32,
}

impl Default for WorldTransform3d {
    fn default() -> Self {
        Self {
            rotation: Quat::IDENTITY,
            chunk: ChunkCoord::ZERO,
            _pad0: 0,
            local_position: Vec3::ZERO,
            _pad1: 0.0,
            scale: Vec3::ONE,
            _pad2: 0.0,
        }
    }
}

impl WorldTransform3d {
    /// Normalize `local_position` into `[0.0, chunk_size)` while updating `chunk`.
    pub fn normalize(&mut self, chunk_size: f32) {
        if chunk_size <= 0.0 || !self.local_position.is_finite() {
            return;
        }
        let inv = 1.0 / chunk_size;
        let dx = (self.local_position.x * inv).floor() as i32;
        let dy = (self.local_position.y * inv).floor() as i32;
        let dz = (self.local_position.z * inv).floor() as i32;
        if dx != 0 || dy != 0 || dz != 0 {
            self.chunk.x = self.chunk.x.saturating_add(dx);
            self.chunk.y = self.chunk.y.saturating_add(dy);
            self.chunk.z = self.chunk.z.saturating_add(dz);
            self.local_position -= Vec3::new(dx as f32, dy as f32, dz as f32) * chunk_size;
        }
    }

    /// Compute position offset from `reference_chunk` in metres without catastrophic cancellation (`WORLD-1`).
    #[must_use]
    pub fn relative_to_chunk(&self, reference_chunk: ChunkCoord, chunk_size: f32) -> Vec3 {
        let dc = self.chunk.to_ivec3() - reference_chunk.to_ivec3();
        dc.as_vec3() * chunk_size + self.local_position
    }
}

/// Kinematic 3D character/actor mover backed by `sgl-physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mover3d", replicated, predicted)]
#[repr(C)]
pub struct Mover3d {
    pub velocity: Vec3,
    pub radius: f32,
    pub half_height: f32,
    #[tune(min = 0.0, max = 1.5, step = 0.05, unit = "m")]
    pub step_height: f32,
    #[tune(min = 0.0, max = 2.0, step = 0.05, unit = "m")]
    pub snap_distance: f32,
    pub skin: f32,
    pub normal_threshold: f32,
    pub ledge_drop: f32,
    pub soft_push_limit: f32,
    pub collision_mask: u32,
    pub floor_normal: Vec3,
    pub floor_entity: PodEntityId,
    pub grounded: bool,
    pub drop_through: bool,
}

impl Default for Mover3d {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            radius: 0.4,
            half_height: 0.5,
            step_height: 0.35,
            snap_distance: 0.2,
            skin: 0.01,
            normal_threshold: 0.7,
            ledge_drop: 0.0,
            soft_push_limit: 0.0,
            collision_mask: u32::MAX,
            floor_normal: Vec3::Y,
            floor_entity: PodEntityId::NONE,
            grounded: false,
            drop_through: false,
        }
    }
}

/// Kinematic 2D mover backed by `sgl-physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mover2d", replicated, predicted)]
#[repr(C)]
pub struct Mover2d {
    pub velocity: Vec2,
    pub half_extents: Vec2,
    pub radius: f32,
    pub step_height: f32,
    pub snap_distance: f32,
    pub skin: f32,
    pub collision_mask: u32,
    pub grounded: bool,
    pub bounce: bool,
}

impl Default for Mover2d {
    fn default() -> Self {
        Self {
            velocity: Vec2::ZERO,
            half_extents: Vec2::splat(8.0),
            radius: 0.0,
            step_height: 0.0,
            snap_distance: 0.0,
            skin: 0.05,
            collision_mask: u32::MAX,
            grounded: false,
            bounce: false,
        }
    }
}

/// 3D collider volume (`shape_kind`: 0 = Box, 1 = Sphere, 2 = Capsule, 3 = MeshAsset) (`PHYS-2`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "collider3d", replicated, spatial)]
#[repr(C)]
pub struct Collider3d {
    pub half_extents: Vec3,
    pub radius: f32,
    pub half_height: f32,
    pub offset: Vec3,
    pub cut_normal: Vec3,
    pub cut_offset: f32,
    pub mesh_asset: AssetId,
    pub layers: u32,
    pub shape_kind: u32,
    pub is_sensor: bool,
    pub has_cut: bool,
    pub active: bool,
}

impl Default for Collider3d {
    fn default() -> Self {
        Self {
            half_extents: Vec3::splat(0.5),
            radius: 0.5,
            half_height: 0.5,
            offset: Vec3::ZERO,
            cut_normal: Vec3::ZERO,
            cut_offset: 0.0,
            mesh_asset: AssetId::NONE,
            layers: 1,
            shape_kind: 0,
            is_sensor: false,
            has_cut: false,
            active: true,
        }
    }
}

/// Built-in 3D NavMesh agent steering component (`NAV-3`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "nav_agent3d", replicated)]
#[repr(C)]
pub struct NavAgent3d {
    pub goal_chunk: ChunkCoord,
    pub goal_local: Vec3,
    #[tune(min = 0.5, max = 30.0, step = 0.25, unit = "m/s")]
    pub max_speed: f32,
    pub arrival_radius: f32,
    pub profile_id: u32,
    pub has_goal: bool,
    pub reached_goal: bool,
    pub path_blocked: bool,
}

impl Default for NavAgent3d {
    fn default() -> Self {
        Self {
            goal_chunk: ChunkCoord::ZERO,
            goal_local: Vec3::ZERO,
            max_speed: 5.0,
            arrival_radius: 0.5,
            profile_id: 0,
            has_goal: false,
            reached_goal: false,
            path_blocked: false,
        }
    }
}

/// Off-mesh / dynamic portal navigation link connecting two 3D positions across doors, lifts,
/// retractable bridges, jump pads, or ledges (`NAV-2`, `NAV-3`, `AGT-8`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "nav_link3d", replicated)]
#[repr(C)]
pub struct NavLink3d {
    pub start_chunk: ChunkCoord,
    pub start_local: Vec3,
    pub end_chunk: ChunkCoord,
    pub end_local: Vec3,
    pub cost_multiplier: f32,
    pub profile_id: u32,
    pub bidirectional: bool,
    /// When `true`, runtime `NavMeshWorld::find_path` and `is_reachable` traverse this link.
    pub active: bool,
    /// When `true`, `audit_region` / `connected_islands` treats this link as a valid level connection
    /// even while a door is closed or a lift/bridge is at rest.
    pub traversable_in_audit: bool,
}

impl Default for NavLink3d {
    fn default() -> Self {
        Self {
            start_chunk: ChunkCoord::ZERO,
            start_local: Vec3::ZERO,
            end_chunk: ChunkCoord::ZERO,
            end_local: Vec3::ZERO,
            cost_multiplier: 1.0,
            profile_id: 0,
            bidirectional: true,
            active: true,
            traversable_in_audit: true,
        }
    }
}

impl NavLink3d {
    /// Bidirectional traversal link between `start` and `end`.
    #[must_use]
    pub const fn between(start: crate::WorldPos3d, end: crate::WorldPos3d) -> Self {
        Self {
            start_chunk: start.chunk,
            start_local: start.local,
            end_chunk: end.chunk,
            end_local: end.local,
            cost_multiplier: 1.0,
            profile_id: 0,
            bidirectional: true,
            active: true,
            traversable_in_audit: true,
        }
    }

    /// One-way traversal link from `start` to `end` (e.g. a ledge drop or jump pad).
    #[must_use]
    pub const fn one_way(start: crate::WorldPos3d, end: crate::WorldPos3d) -> Self {
        Self {
            bidirectional: false,
            ..Self::between(start, end)
        }
    }

    /// Set whether runtime AI pathfinding can currently traverse this link.
    #[must_use]
    pub const fn with_active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Set whether `audit_region` / `myce audit` treats this link as a valid level connection.
    #[must_use]
    pub const fn with_traversable_in_audit(mut self, traversable: bool) -> Self {
        self.traversable_in_audit = traversable;
        self
    }
}

/// Intended physical mounting / placement semantics for `audit_region` spatial QA (`AGT-8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum PlacementMode3d {
    /// Floor- or prop-resting item checked against `ground_under` (`FloatingProp` lint enabled).
    #[default]
    Grounded = 0,
    /// Ceiling- or wall-mounted fixture (e.g. ceiling strip, spotlight cage, wall sconce, lever).
    Mounted = 1,
    /// Intentionally suspended / hovering item (e.g. hover pickup, floating crystal, skybox prop).
    Floating = 2,
}

impl PlacementMode3d {
    #[must_use]
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Mounted,
            2 => Self::Floating,
            _ => Self::Grounded,
        }
    }
}

/// Optional spatial-QA placement metadata telling `audit_region` / `myce audit` whether a static
/// prop is grounded (with optional local base `min_y`), wall/ceiling-mounted, or floating (`AGT-8`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "audit_placement3d")]
#[repr(C)]
pub struct AuditPlacement3d {
    /// Local-space minimum Y of a collider-less mesh (e.g. `0.0` for glTF props authored with origin at base).
    pub local_min_y: f32,
    /// [`PlacementMode3d`] discriminant (`0 = Grounded`, `1 = Mounted`, `2 = Floating`).
    pub mode: u32,
    /// When `true` on a collider-less grounded mesh, compute `bottom_y = pos.y + local_min_y * scale.y`
    /// instead of assuming a unit cube centered at `[-0.5, +0.5]`.
    pub use_local_min_y: bool,
    /// When `true`, exempt this entity from `SolidPenetration` overlap checks (for embedded architectural trim).
    pub skip_penetration: bool,
}

impl Default for AuditPlacement3d {
    fn default() -> Self {
        Self {
            local_min_y: 0.0,
            mode: PlacementMode3d::Grounded as u32,
            use_local_min_y: false,
            skip_penetration: false,
        }
    }
}

impl AuditPlacement3d {
    /// Ceiling- or wall-mounted fixture exempt from `FloatingProp` floor-gap checks.
    #[must_use]
    pub const fn mounted() -> Self {
        Self {
            local_min_y: 0.0,
            mode: PlacementMode3d::Mounted as u32,
            use_local_min_y: false,
            skip_penetration: false,
        }
    }

    /// Intentionally hovering / suspended prop exempt from `FloatingProp` floor-gap checks.
    #[must_use]
    pub const fn floating() -> Self {
        Self {
            local_min_y: 0.0,
            mode: PlacementMode3d::Floating as u32,
            use_local_min_y: false,
            skip_penetration: false,
        }
    }

    /// Floor-standing collider-less mesh whose glTF origin sits at its base (`local_min_y = 0.0`).
    #[must_use]
    pub const fn grounded_base() -> Self {
        Self::grounded_with_min_y(0.0)
    }

    /// Floor-standing collider-less mesh with explicit local-space `min_y` bound.
    #[must_use]
    pub const fn grounded_with_min_y(local_min_y: f32) -> Self {
        Self {
            local_min_y,
            mode: PlacementMode3d::Grounded as u32,
            use_local_min_y: true,
            skip_penetration: false,
        }
    }
}

/// 3D renderable mesh or GLB asset (`primitive_kind`: 0 = Box, 1 = Sphere, 2 = Capsule, 3 = Asset) (`REN-5`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "mesh3d", replicated)]
#[repr(C)]
pub struct Mesh3d {
    pub asset: AssetId,
    pub shader: AssetId,
    pub base_color: Vec4,
    pub emissive: Vec3,
    /// False for a fixture whose emission is already represented by a scene light.
    /// Affects diffuse GI only. The camera and reflections keep the visible glow.
    pub emits_into_gi: bool,
    pub shader_data: Vec4,
    pub primitive_kind: u32,
    pub casts_shadow: bool,
    pub outlined: bool,
    pub visible: bool,
    /// When `true`, hidden from camera views (`InstanceState::visible = false`) while still
    /// casting shadows and appearing in GI/probe ray data when `casts_shadow` is `true`
    /// (`InstanceState::capture_visible = true`).
    pub shadow_only: bool,
    /// Opt into GPU-driven ray geometry displacement (`Scene::use_material_ray_displacement`)
    /// for rigid single-mesh models with a resource-free material shader and positive `displacement_bound`.
    pub gpu_ray_displacement: bool,
}

impl Default for Mesh3d {
    fn default() -> Self {
        Self {
            asset: AssetId::NONE,
            shader: AssetId::NONE,
            base_color: Vec4::ONE,
            emissive: Vec3::ZERO,
            emits_into_gi: true,
            shader_data: Vec4::ZERO,
            primitive_kind: 0,
            casts_shadow: true,
            outlined: false,
            visible: true,
            shadow_only: false,
            gpu_ray_displacement: false,
        }
    }
}

/// 3D camera component (`REN-11`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "camera3d", replicated)]
#[repr(C)]
pub struct Camera3d {
    #[tune(min = 15.0, max = 120.0, step = 1.0, unit = "deg")]
    pub fov_y_degrees: f32,
    pub near: f32,
    pub far: f32,
    pub ortho_height: f32,
    pub priority: i32,
    pub visibility_mask: u32,
    pub orthographic: bool,
    pub active: bool,
    pub camera_cut: bool,
}

impl Default for Camera3d {
    fn default() -> Self {
        Self {
            fov_y_degrees: 60.0,
            near: 0.1,
            far: 2000.0,
            ortho_height: 10.0,
            priority: 0,
            visibility_mask: 0,
            orthographic: false,
            active: true,
            camera_cut: false,
        }
    }
}

/// Directional sun/moon light (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "directional_light3d", replicated)]
#[repr(C)]
pub struct DirectionalLight3d {
    pub color: Vec3,
    #[tune(min = 0.0, max = 120000.0, step = 100.0, unit = "lx")]
    pub illuminance: f32,
    #[tune(min = 0.0, max = 1000.0, step = 10.0, unit = "m")]
    pub shadow_distance: f32,
    pub shadow_cascades: u32,
    pub fog_energy: f32,
    pub visible: bool,
}

impl Default for DirectionalLight3d {
    fn default() -> Self {
        Self {
            color: Vec3::ONE,
            illuminance: 10_000.0,
            shadow_distance: 150.0,
            shadow_cascades: 4,
            fog_energy: 1.0,
            visible: true,
        }
    }
}

/// Local point, spot, or rect light (`shape`: 0 = Point, 1 = Spot, 2 = Rect) (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "light3d", replicated)]
#[repr(C)]
pub struct PointSpotLight3d {
    pub cookie: AssetId,
    pub color: Vec3,
    #[tune(min = 0.0, max = 100000.0, step = 10.0, unit = "cd")]
    pub intensity: f32,
    #[tune(min = 0.1, max = 500.0, step = 0.5, unit = "m")]
    pub range: f32,
    pub radius: f32,
    /// Full width and height of a rectangular source in local X and Y, in metres.
    pub rect_size: Vec2,
    pub inner_angle_deg: f32,
    pub outer_angle_deg: f32,
    #[tune(min = 0.0, max = 16.0, step = 0.05)]
    pub fog_energy: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.05)]
    pub shadow_opacity: f32,
    #[tune(min = 0.0, max = 4.0, step = 0.05)]
    pub specular: f32,
    pub shape: u32,
    pub casts_shadow: bool,
    pub visible: bool,
}

impl Default for PointSpotLight3d {
    fn default() -> Self {
        Self {
            cookie: AssetId::NONE,
            color: Vec3::ONE,
            intensity: 800.0,
            range: 16.0,
            radius: 0.05,
            rect_size: Vec2::ONE,
            inner_angle_deg: 20.0,
            outer_angle_deg: 35.0,
            fog_energy: 1.0,
            shadow_opacity: 1.0,
            specular: 1.0,
            shape: 0,
            casts_shadow: false,
            visible: true,
        }
    }
}

/// Per-tonal-range ASC CDL + saturation/contrast matching `sgl_3d::ColorGradingSection`.
#[derive(Clone, Copy, Debug, PartialEq, SchemaValue)]
#[repr(C)]
pub struct ColorGradingSection3d {
    pub saturation: f32,
    pub contrast: f32,
    pub gamma: f32,
    pub gain: f32,
    pub lift: f32,
}

impl Default for ColorGradingSection3d {
    fn default() -> Self {
        Self {
            saturation: 1.0,
            contrast: 1.0,
            gamma: 1.0,
            gain: 1.0,
            lift: 0.0,
        }
    }
}

/// Global sky, hemisphere, exposure, fog, mist, color grading, and cascaded DDGI environment resource/component (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component, Tune)]
#[component(slug = "environment3d", replicated, tuneable)]
#[tune_resource(slug = "environment3d")]
#[repr(C)]
pub struct Environment3d {
    // Sky, hemisphere, & backdrop
    pub sky_color: Vec3,
    pub ground_color: Vec3,
    #[tune(min = 0.0, max = 50000.0, step = 50.0)]
    pub hemisphere_intensity: f32,
    pub backdrop_color: Vec3,
    #[tune(min = 0.0, max = 10.0, step = 0.05)]
    pub backdrop_brightness: f32,
    pub backdrop_yaw_rad: f32,
    #[tune(min = 0.0, max = 10.0, step = 0.05)]
    pub diffuse_env_intensity: f32,
    #[tune(min = 0.0, max = 10.0, step = 0.05)]
    pub reflection_env_intensity: f32,

    // Exposure, AutoExposure, LocalExposure, Bloom, AO, Shadows
    #[tune(min = -8.0, max = 8.0, step = 0.1, unit = "EV")]
    pub exposure_stops: f32,
    #[tune(min = 0.0, max = 20.0, step = 0.25, unit = "EV/s")]
    pub auto_exposure_speed_brighten: f32,
    #[tune(min = 0.0, max = 20.0, step = 0.25, unit = "EV/s")]
    pub auto_exposure_speed_darken: f32,
    #[tune(min = -16.0, max = 0.0, step = 0.25, unit = "EV")]
    pub auto_exposure_min_stops: f32,
    #[tune(min = 0.0, max = 16.0, step = 0.25, unit = "EV")]
    pub auto_exposure_max_stops: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.02)]
    pub local_exposure_highlight_contrast: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.02)]
    pub local_exposure_shadow_contrast: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.01)]
    pub bloom_intensity: f32,
    #[tune(min = 0.01, max = 50.0, step = 0.05, unit = "m")]
    pub ambient_occlusion_radius: f32,
    #[tune(min = 0.0, max = 4.0, step = 0.05)]
    pub shadow_softness: f32,

    // Volumetric Fog (`sgl_3d::Fog`)
    #[tune(min = 0.0, max = 1.0, step = 0.002)]
    pub fog_density: f32,
    pub fog_albedo: Vec3,
    #[tune(min = -0.9, max = 0.9, step = 0.05)]
    pub fog_anisotropy: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.05)]
    pub fog_ambient: f32,
    pub fog_height: f32,
    #[tune(min = 0.0, max = 4.0, step = 0.05)]
    pub fog_height_falloff: f32,
    #[tune(min = 1.0, max = 1000.0, step = 1.0, unit = "m")]
    pub fog_length: f32,
    #[tune(min = 0.0, max = 500.0, step = 0.5, unit = "m")]
    pub fog_start: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.05)]
    pub fog_sky_affect: f32,

    // Ground Mist (`sgl_3d::Mist`)
    pub mist_thin_color: Vec3,
    pub mist_dense_color: Vec3,
    #[tune(min = 0.0, max = 1.0, step = 0.02)]
    pub mist_opacity: f32,
    #[tune(min = 0.1, max = 32.0, step = 0.1, unit = "m")]
    pub mist_width: f32,
    #[tune(min = 0.1, max = 32.0, step = 0.1, unit = "m")]
    pub mist_height: f32,
    pub mist_drift: Vec2,

    // Color Grading (`sgl_3d::ColorGrading` + `AgxLook`: 0 = None, 1 = Punchy, 2 = Golden)
    #[tune(min = -0.5, max = 0.5, step = 0.01)]
    pub cg_temperature: f32,
    #[tune(min = -0.5, max = 0.5, step = 0.01)]
    pub cg_tint: f32,
    #[tune(min = -3.15, max = 3.15, step = 0.05, unit = "rad")]
    pub cg_hue: f32,
    #[tune(min = 0.0, max = 2.0, step = 0.02)]
    pub cg_post_saturation: f32,
    #[tune(min = 0.0, max = 1.0, step = 0.02)]
    pub cg_midtones_start: f32,
    #[tune(min = 0.0, max = 2.0, step = 0.02)]
    pub cg_midtones_end: f32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub cg_agx_look: u32,
    pub cg_shadows: ColorGradingSection3d,
    pub cg_midtones: ColorGradingSection3d,
    pub cg_highlights: ColorGradingSection3d,

    // Configurable Cascaded DDGI (`sgl_3d::DynamicGiVolume`, up to 4 cascades)
    #[tune(min = 0.0, max = 4.0, step = 1.0)]
    pub ddgi_cascade_count: u32,
    pub ddgi_spacings: [f32; 4],
    /// Optional per-cascade vertical (`Y`) probe spacing in metres (`<= 0.0` falls back to `ddgi_spacings[i]`).
    pub ddgi_spacings_y: [f32; 4],
    pub ddgi_probes_xz: u32,
    pub ddgi_probes_y: u32,
    pub ddgi_fixed_center: Vec3,
    /// World-space minimum corner of an optional level-fitted coarsest DDGI cascade (`ddgi_coarse_fixed`).
    pub ddgi_coarse_min: Vec3,
    /// World-space maximum corner of an optional level-fitted coarsest DDGI cascade (`ddgi_coarse_fixed`).
    pub ddgi_coarse_max: Vec3,
    /// Maximum probe counts `[nx, ny, nz]` for the level-fitted coarsest DDGI cascade.
    pub ddgi_coarse_probes: [u32; 3],

    // Toggles
    pub procedural_sky: bool,
    pub atmosphere: bool,
    pub dynamic_gi: bool,
    /// Suppress unoccluded sky diffuse and specular when GI cannot supply
    /// visibility. The backdrop, directional light and hemisphere stay authored.
    pub sky_requires_gi: bool,
    pub ddgi_follow_camera: bool,
    /// Pin the coarsest DDGI cascade to `[ddgi_coarse_min, ddgi_coarse_max]` while finer cascades follow the camera.
    pub ddgi_coarse_fixed: bool,
    pub auto_exposure: bool,
}

impl Environment3d {
    /// Construct an indoor-tuned `Environment3d` with tight DDGI probe cascade spacings
    /// (e.g. `[0.40, 0.95, 2.20, 8.0]`).
    #[must_use]
    pub fn indoor_tight(spacings: [f32; 4], probes_xz: u32, probes_y: u32) -> Self {
        Self {
            ddgi_cascade_count: 4,
            ddgi_spacings: spacings,
            ddgi_probes_xz: probes_xz.max(5),
            ddgi_probes_y: probes_y.max(5),
            dynamic_gi: true,
            sky_requires_gi: true,
            ddgi_follow_camera: true,
            ..Self::default()
        }
    }

    /// Override per-cascade vertical (`Y`) probe spacings so flat multi-room levels keep probe planes inside low rooms.
    #[must_use]
    pub const fn with_ddgi_spacings_y(mut self, spacings_y: [f32; 4]) -> Self {
        self.ddgi_spacings_y = spacings_y;
        self
    }

    /// Fit the coarsest DDGI cascade across world-space `[min, max]` (up to `max_probes`, e.g. `[16, 10, 16]`)
    /// while finer camera-following cascades nest inside it (`REN-7`).
    #[must_use]
    pub fn with_coarse_bounds(mut self, min: Vec3, max: Vec3, max_probes: [u32; 3]) -> Self {
        self.ddgi_coarse_min = min;
        self.ddgi_coarse_max = max;
        self.ddgi_coarse_probes = [
            max_probes[0].clamp(2, 64),
            max_probes[1].clamp(2, 64),
            max_probes[2].clamp(2, 64),
        ];
        self.ddgi_coarse_fixed = true;
        self
    }
}

impl Default for Environment3d {
    fn default() -> Self {
        Self {
            sky_color: Vec3::new(0.45, 0.65, 0.95),
            ground_color: Vec3::new(0.18, 0.16, 0.14),
            hemisphere_intensity: 1.0,
            backdrop_color: Vec3::ZERO,
            backdrop_brightness: 1.0,
            backdrop_yaw_rad: 0.0,
            diffuse_env_intensity: 1.0,
            reflection_env_intensity: 1.0,
            exposure_stops: 0.0,
            auto_exposure_speed_brighten: 3.0,
            auto_exposure_speed_darken: 1.0,
            auto_exposure_min_stops: -8.0,
            auto_exposure_max_stops: 8.0,
            local_exposure_highlight_contrast: 1.0,
            local_exposure_shadow_contrast: 1.0,
            bloom_intensity: 0.05,
            ambient_occlusion_radius: 0.5,
            shadow_softness: 1.0,
            fog_density: 0.0,
            fog_albedo: Vec3::new(0.7, 0.8, 0.9),
            fog_anisotropy: 0.2,
            fog_ambient: 0.0,
            fog_height: 0.0,
            fog_height_falloff: 0.0,
            fog_length: 64.0,
            fog_start: 0.0,
            fog_sky_affect: 1.0,
            mist_thin_color: Vec3::ZERO,
            mist_dense_color: Vec3::ZERO,
            mist_opacity: 0.0,
            mist_width: 1.0,
            mist_height: 1.0,
            mist_drift: Vec2::new(-0.025 / 7.0, 0.035 / 3.0),
            cg_temperature: 0.0,
            cg_tint: 0.0,
            cg_hue: 0.0,
            cg_post_saturation: 1.0,
            cg_midtones_start: 0.2,
            cg_midtones_end: 0.7,
            cg_agx_look: 0,
            cg_shadows: ColorGradingSection3d::default(),
            cg_midtones: ColorGradingSection3d::default(),
            cg_highlights: ColorGradingSection3d::default(),
            ddgi_cascade_count: 4,
            ddgi_spacings: [1.5, 4.5, 13.5, 40.5],
            ddgi_spacings_y: [0.0; 4],
            ddgi_probes_xz: 12,
            ddgi_probes_y: 8,
            ddgi_fixed_center: Vec3::ZERO,
            ddgi_coarse_min: Vec3::ZERO,
            ddgi_coarse_max: Vec3::ZERO,
            ddgi_coarse_probes: [16, 10, 16],
            procedural_sky: true,
            atmosphere: false,
            dynamic_gi: true,
            sky_requires_gi: false,
            ddgi_follow_camera: true,
            ddgi_coarse_fixed: false,
            auto_exposure: false,
        }
    }
}

/// Standalone menu pause. Only presentation systems continue to receive ticks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Component)]
#[component(slug = "gameplay_pause")]
#[repr(C)]
pub struct GameplayPause {
    pub active: bool,
}

/// Local master sound preference. A world without this component plays normally.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Component)]
#[component(slug = "audio_settings")]
#[repr(C)]
pub struct AudioSettings {
    pub muted: bool,
}

/// 3D spatial or 2D ambient (`range <= 0.0`) audio emitter (`CAP-4`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "audio_emitter3d", replicated)]
#[repr(C)]
pub struct AudioEmitter3d {
    pub clip: AssetId,
    #[tune(min = 0.0, max = 2.0, step = 0.05)]
    pub volume: f32,
    #[tune(min = 0.0, max = 200.0, step = 1.0, unit = "m")]
    pub range: f32,
    pub looping: bool,
    pub playing: bool,
}

impl Default for AudioEmitter3d {
    fn default() -> Self {
        Self {
            clip: AssetId::NONE,
            volume: 1.0,
            range: 20.0,
            looping: true,
            playing: true,
        }
    }
}

/// 2D sprite or solid rect (`texture == AssetId::NONE`) (`REN-1`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "sprite2d", replicated)]
#[repr(C)]
pub struct Sprite2d {
    pub texture: AssetId,
    pub size: Vec2,
    pub color: Vec4,
    pub screen_space: bool,
    pub visible: bool,
}

impl Default for Sprite2d {
    fn default() -> Self {
        Self {
            texture: AssetId::NONE,
            size: Vec2::splat(16.0),
            color: Vec4::ONE,
            screen_space: false,
            visible: true,
        }
    }
}

impl Sprite2d {
    /// Screen-space solid-color HUD rectangle (`texture == AssetId::NONE`, `screen_space: true`).
    #[must_use]
    pub const fn hud_rect(size: Vec2, color: Vec4) -> Self {
        Self {
            texture: AssetId::NONE,
            size,
            color,
            screen_space: true,
            visible: true,
        }
    }

    /// Screen-space textured HUD sprite (`screen_space: true`).
    #[must_use]
    pub const fn hud_textured(texture: AssetId, size: Vec2, color: Vec4) -> Self {
        Self {
            texture,
            size,
            color,
            screen_space: true,
            visible: true,
        }
    }
}

/// Horizontal text alignment: left-aligned at `Transform2d.position` (`Text2d::align`).
pub const TEXT_ALIGN_LEFT: u32 = 0;
/// Horizontal text alignment: horizontally centered on `Transform2d.position` (`Text2d::align`).
pub const TEXT_ALIGN_CENTER: u32 = 1;
/// Horizontal text alignment: right-aligned at `Transform2d.position` (`Text2d::align`).
pub const TEXT_ALIGN_RIGHT: u32 = 2;

/// 2D HUD / world text label (`text` interned in host `Arena` via `SymbolId`; `font == AssetId::NONE` uses bundled TTF).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "text2d", replicated)]
#[repr(C)]
pub struct Text2d {
    pub font: AssetId,
    pub text: SymbolId,
    pub font_size: f32,
    pub color: Vec4,
    pub align: u32,
    pub screen_space: bool,
    pub visible: bool,
}

impl Default for Text2d {
    fn default() -> Self {
        Self {
            font: AssetId::NONE,
            text: SymbolId::EMPTY,
            font_size: 18.0,
            color: Vec4::ONE,
            align: TEXT_ALIGN_LEFT,
            screen_space: true,
            visible: true,
        }
    }
}

/// Built-in 3D collision contact event emitted during `Physics` (`PHYS-4`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Event)]
#[event(slug = "collision3d")]
#[repr(C)]
pub struct CollisionEvent3d {
    pub entity_a: PodEntityId,
    pub entity_b: PodEntityId,
    pub normal: Vec3,
    pub is_sensor: bool,
}

/// Built-in 3D kinematic crush event emitted when a moving collider (lift, bridge, door, or crusher)
/// traps a `Mover3d` against opposing solid geometry with no valid push-out escape (`PHYS-4`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Event)]
#[event(slug = "crush3d")]
#[repr(C)]
pub struct CrushEvent3d {
    /// Crushed `Mover3d` entity.
    pub victim: PodEntityId,
    /// Moving collider entity (`Contacts::pushed_by`) driving the crush (`PodEntityId::NONE` if non-entity).
    pub crusher: PodEntityId,
    /// Prior floor/support entity under `victim` (`PodEntityId::NONE` if airborne or static chunk surface).
    pub support_entity: PodEntityId,
    /// Translation applied to `victim` during the crush press before halting (`Contacts::effective`).
    pub press_translation: Vec3,
    /// `true` when `victim`'s own rising carrier platform (`carried_by == pushed_by`) crushed it into a ceiling.
    pub from_carrier: bool,
}

/// Maximum blended animation clip layers per [`AnimationState3d`] (`4 * 56 + 8 = 232` bytes <= 256 B stack limit).
pub const MAX_ANIM_LAYERS: usize = 4;

/// Single layered skeletal animation slot inside [`AnimationState3d`] (`REN-6`).
#[derive(Clone, Copy, Debug, PartialEq, SchemaValue)]
#[repr(C)]
pub struct AnimationClipLayer3d {
    /// FNV-1a 64-bit hash of the glTF clip name (`0` when unset; usable from stateless Rust via [`Self::from_clip_name`]).
    pub clip_hash: u64,
    /// Bitmask over rig node indices `0..64` (`u64::MAX` = all nodes; bit 63 extends to nodes `>= 64`).
    pub bone_mask: u64,
    /// Optional Arena-interned clip name (authored as a string in `.prefab.ron`, overrides `clip_hash` when non-empty).
    pub clip: SymbolId,
    /// Optional Arena-interned root bone name restricting this layer to that node and its descendants.
    pub mask_root: SymbolId,
    /// Playback time cursor in seconds.
    pub time: f32,
    /// Layer playback speed multiplier (`1.0` = authored speed).
    pub speed: f32,
    /// Current blend weight in `0.0..=1.0`.
    pub weight: f32,
    /// Target blend weight for smooth cross-fades in `0.0..=1.0`.
    pub fade_target: f32,
    /// Weight ramp speed in `weight_units / second` (`0.0` = disabled, hold `weight`).
    pub fade_rate: f32,
    /// Fallback clip index into `Rig::clips` used when `clip == SymbolId::EMPTY && clip_hash == 0`.
    pub clip_index: u16,
    /// `true` -> `sgl_3d::animation::Wrap::Loop`; `false` -> `Wrap::Clamp`.
    pub looping: bool,
    /// `true` -> additive delta from `t = 0.0` (`Pose::add`); `false` -> normalized/override (`Pose::blend`).
    pub additive: bool,
    /// Whether this layer advances its playback cursor.
    pub playing: bool,
}

impl AnimationClipLayer3d {
    /// Construct a playing, full-weight animation layer addressing a glTF clip by name hash.
    #[must_use]
    pub const fn from_clip_name(name: &str) -> Self {
        Self {
            clip_hash: fnv1a_64(name.as_bytes()),
            bone_mask: u64::MAX,
            clip: SymbolId::EMPTY,
            mask_root: SymbolId::EMPTY,
            time: 0.0,
            speed: 1.0,
            weight: 1.0,
            fade_target: 1.0,
            fade_rate: 0.0,
            clip_index: 0,
            looping: true,
            additive: false,
            playing: true,
        }
    }

    /// Construct a playing, full-weight animation layer addressing a glTF clip by index into `Rig::clips`.
    #[must_use]
    pub const fn from_clip_index(index: u16) -> Self {
        Self {
            clip_hash: 0,
            bone_mask: u64::MAX,
            clip: SymbolId::EMPTY,
            mask_root: SymbolId::EMPTY,
            time: 0.0,
            speed: 1.0,
            weight: 1.0,
            fade_target: 1.0,
            fade_rate: 0.0,
            clip_index: index,
            looping: true,
            additive: false,
            playing: true,
        }
    }
}

impl Default for AnimationClipLayer3d {
    fn default() -> Self {
        Self {
            clip_hash: 0,
            bone_mask: u64::MAX,
            clip: SymbolId::EMPTY,
            mask_root: SymbolId::EMPTY,
            time: 0.0,
            speed: 1.0,
            weight: 0.0,
            fade_target: 1.0,
            fade_rate: 0.0,
            clip_index: 0,
            looping: true,
            additive: false,
            playing: false,
        }
    }
}

/// Multi-layer replicated skeletal animation state driving `PoseAnimator` (`REN-6`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "animation_state3d", replicated, predicted)]
#[repr(C)]
pub struct AnimationState3d {
    pub layers: [AnimationClipLayer3d; MAX_ANIM_LAYERS],
    #[tune(min = 0.0, max = 4.0, step = 0.05)]
    pub playback_rate: f32,
    pub spring_bones_enabled: bool,
    pub paused: bool,
}

impl AnimationState3d {
    /// Construct an animation state playing a single named clip on `layers[0]`.
    #[must_use]
    pub fn play_clip_name(name: &str, looping: bool) -> Self {
        let mut state = Self::default();
        let mut layer = AnimationClipLayer3d::from_clip_name(name);
        layer.looping = looping;
        state.layers[0] = layer;
        state
    }

    /// Cross-fade active non-additive base layers out while ramping `next` into `layers[slot]`
    /// over `duration_sec` seconds (`<= 1e-4` switches instantaneously).
    pub fn crossfade_to(&mut self, slot: usize, next: AnimationClipLayer3d, duration_sec: f32) {
        if slot >= MAX_ANIM_LAYERS {
            return;
        }
        let next_is_masked = next.bone_mask != u64::MAX || next.mask_root != SymbolId::EMPTY;
        let fade_rate = if duration_sec > 1e-4 {
            1.0 / duration_sec
        } else {
            0.0
        };
        for (idx, layer) in self.layers.iter_mut().enumerate() {
            let layer_is_masked = layer.bone_mask != u64::MAX || layer.mask_root != SymbolId::EMPTY;
            if idx == slot || layer.additive || (!next_is_masked && layer_is_masked) {
                continue;
            }
            if layer.weight > 0.0 || layer.playing {
                if fade_rate > 0.0 {
                    layer.fade_target = 0.0;
                    // Scale outgoing ramp rate by current weight so overlapping 3+ layer
                    // cross-fades maintain sum(w_i) == 1.0 without dipping toward rest pose.
                    layer.fade_rate = if layer.weight > 0.0 {
                        layer.weight.max(1e-3) / duration_sec
                    } else {
                        fade_rate
                    };
                } else {
                    layer.weight = 0.0;
                    layer.fade_target = 0.0;
                    layer.fade_rate = 0.0;
                    layer.playing = false;
                }
            }
        }
        let mut entering = next;
        let target = if entering.fade_target > 0.0 {
            entering.fade_target.clamp(0.0, 1.0)
        } else {
            1.0
        };
        entering.fade_target = target;
        entering.playing = true;
        if fade_rate > 0.0 {
            entering.weight = 0.0;
            entering.fade_rate = fade_rate;
        } else {
            entering.weight = target;
            entering.fade_rate = 0.0;
        }
        self.layers[slot] = entering;
    }

    /// Advance active layer cursors and cross-fade weights deterministically by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        if self.paused || dt <= 0.0 {
            return;
        }
        for layer in &mut self.layers {
            if layer.playing {
                layer.time += dt * layer.speed * self.playback_rate;
            }
            if layer.fade_rate > 0.0 {
                let target = layer.fade_target.clamp(0.0, 1.0);
                let delta = layer.fade_rate * dt;
                if layer.weight < target {
                    layer.weight = (layer.weight + delta).min(target);
                } else if layer.weight > target {
                    layer.weight = (layer.weight - delta).max(target);
                }
                if (layer.weight - target).abs() <= 1e-6 {
                    layer.weight = target;
                }
                if layer.fade_target <= 0.0 && layer.weight <= 0.0 {
                    layer.weight = 0.0;
                    layer.playing = false;
                }
            }
        }
    }
}

impl Default for AnimationState3d {
    fn default() -> Self {
        Self {
            layers: [AnimationClipLayer3d::default(); MAX_ANIM_LAYERS],
            playback_rate: 1.0,
            spring_bones_enabled: true,
            paused: false,
        }
    }
}

/// Optional local pose overrides applied after [`AnimationState3d`] and spring motion (`REN-6`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "bone_pose3d", replicated)]
#[repr(C)]
pub struct BonePose3d {
    /// Absolute local rotations indexed by source glTF node.
    pub rotations: [Quat; 24],
    /// Bit `i` selects `rotations[i]`. Nodes outside the rig are ignored.
    pub mask: u32,
    /// Blend from animation (0) to the supplied transforms (1).
    pub weight: f32,
    /// Source glTF node for the translation, independent of `mask` (-1 disables).
    pub translation_node: i32,
    /// Absolute local translation in the node's parent space.
    pub translation: Vec3,
}

impl Default for BonePose3d {
    fn default() -> Self {
        Self {
            rotations: [Quat::IDENTITY; 24],
            mask: 0,
            weight: 0.0,
            translation_node: -1,
            translation: Vec3::ZERO,
        }
    }
}

/// Attaches an entity's rendered 3D pose to a named or indexed rig node on `parent_entity` (`REN-6`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "bone_attachment3d", replicated)]
#[repr(C)]
pub struct BoneAttachment3d {
    pub parent_entity: PodEntityId,
    pub bone_name: SymbolId,
    /// Direct node index into `Rig::nodes` (`< 0` = resolve via `bone_name`).
    pub bone_index: i32,
    pub local_position: Vec3,
    pub local_rotation: Quat,
    pub local_scale: Vec3,
}

impl Default for BoneAttachment3d {
    fn default() -> Self {
        Self {
            parent_entity: PodEntityId::NONE,
            bone_name: SymbolId::EMPTY,
            bone_index: -1,
            local_position: Vec3::ZERO,
            local_rotation: Quat::IDENTITY,
            local_scale: Vec3::ONE,
        }
    }
}

/// Built-in one-shot 2D or 3D spatial sound cue event (`CAP-4`, `CAP-5`).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, Event)]
#[event(slug = "play_sound")]
#[repr(C)]
pub struct PlaySoundEvent {
    pub clip: AssetId,
    pub chunk: ChunkCoord,
    pub local_position: Vec3,
    pub volume: f32,
    pub range: f32,
    pub spatial: bool,
    pub replicated: bool,
}

impl Default for PlaySoundEvent {
    fn default() -> Self {
        Self {
            clip: AssetId::NONE,
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::ZERO,
            volume: 1.0,
            range: 20.0,
            spatial: false,
            replicated: false,
        }
    }
}

impl PlaySoundEvent {
    /// Non-spatial 2D UI / ambient one-shot cue (defaults to local `replicated: false`).
    #[must_use]
    pub const fn global_2d(clip: AssetId, volume: f32) -> Self {
        Self {
            clip,
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::ZERO,
            volume,
            range: 0.0,
            spatial: false,
            replicated: false,
        }
    }

    /// Authoritative 3D spatialized gameplay cue (`replicated: true` by default).
    #[must_use]
    pub const fn spatial(clip: AssetId, pos: crate::WorldPos3d, range: f32, volume: f32) -> Self {
        Self {
            clip,
            chunk: pos.chunk,
            local_position: pos.local,
            volume,
            range,
            spatial: true,
            replicated: true,
        }
    }

    /// Local-only 3D spatialized presentation cue (`replicated: false`).
    #[must_use]
    pub const fn local_spatial(
        clip: AssetId,
        pos: crate::WorldPos3d,
        range: f32,
        volume: f32,
    ) -> Self {
        Self {
            replicated: false,
            ..Self::spatial(clip, pos, range, volume)
        }
    }

    #[must_use]
    pub const fn with_replicated(mut self, replicated: bool) -> Self {
        self.replicated = replicated;
        self
    }

    /// Resolved chunked 3D position, or `None` when 2D (`!spatial || range <= 0.0`).
    #[must_use]
    pub fn world_pos(&self) -> Option<crate::WorldPos3d> {
        (self.spatial && self.range > 0.0 && self.range.is_finite())
            .then(|| crate::WorldPos3d::new(self.chunk, self.local_position))
    }
}
