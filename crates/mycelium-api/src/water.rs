use glam::{Vec2, Vec3, Vec4};
use mycelium_macros::Component;
use mycelium_schema::AssetId;

/// Plane through the transform, with a local normal. Set one or both selectors.
/// `clip_margin < 0.0` (default `-1.0`) lets SGL retreat automatically by the largest
/// visible displacement on transmitting receivers; nonnegative values specify metres explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "planar_reflector3d")]
#[repr(C)]
pub struct PlanarReflector3d {
    pub normal: Vec3,
    pub target_asset: AssetId,
    pub target_shader: AssetId,
    pub clip_margin: f32,
    pub active: bool,
}
impl Default for PlanarReflector3d {
    fn default() -> Self {
        Self {
            normal: Vec3::Y,
            target_asset: Default::default(),
            target_shader: Default::default(),
            clip_margin: -1.,
            active: true,
        }
    }
}

/// Square basin centred on the transform. Impulses are [x, z, radius, height] in metres from the minimum XZ corner.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "water_field3d")]
#[repr(C)]
pub struct WaterField3d {
    pub resolution: u32,
    pub extent: f32,
    pub depth: f32,
    pub displacement_bound: f32,
    pub foam: bool,
    pub active: bool,
    pub reset_revision: u32,
    pub impulse_count: u32,
    pub impulse_serial: u32,
    pub impulses: [Vec4; 8],
}
impl Default for WaterField3d {
    fn default() -> Self {
        Self {
            resolution: 128,
            extent: 32.,
            depth: 2.,
            displacement_bound: 0.5,
            foam: Default::default(),
            active: true,
            reset_revision: Default::default(),
            impulse_count: Default::default(),
            impulse_serial: Default::default(),
            impulses: Default::default(),
        }
    }
}

/// Axis-aligned blocker in metres at the transform.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "water_obstacle3d")]
#[repr(C)]
pub struct WaterObstacle3d {
    pub half_extents: Vec3,
    pub active: bool,
}
impl Default for WaterObstacle3d {
    fn default() -> Self {
        Self {
            half_extents: Vec3::ONE,
            active: true,
        }
    }
}

/// Projection from the rest surface onto a kit material or the first material of a model.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "water_caustics3d")]
#[repr(C)]
pub struct WaterCaustics3d {
    pub target_material: AssetId,
    pub extent: f32,
    pub min_depth: f32,
    pub max_depth: f32,
    pub ior: f32,
    pub attenuation_color: Vec3,
    pub attenuation_distance: f32,
    pub light_slot: u32,
    pub active: bool,
}
impl Default for WaterCaustics3d {
    fn default() -> Self {
        Self {
            target_material: Default::default(),
            extent: 32.,
            min_depth: 0.5,
            max_depth: 3.,
            ior: 1.33,
            attenuation_color: Vec3::ONE,
            attenuation_distance: 10.,
            light_slot: Default::default(),
            active: true,
        }
    }
}

/// Finite water volume below the transform. Use a dedicated transmitting top material.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "water_medium3d")]
#[repr(C)]
pub struct WaterMedium3d {
    pub surface_asset: AssetId,
    pub surface_shader: AssetId,
    pub half_extents_xz: Vec2,
    pub depth: f32,
    pub extinction: Vec3,
    pub in_scattering: Vec3,
    pub use_water_field: bool,
    pub use_ocean: bool,
    pub active: bool,
}
impl Default for WaterMedium3d {
    fn default() -> Self {
        Self {
            surface_asset: Default::default(),
            surface_shader: Default::default(),
            half_extents_xz: Vec2::splat(16.),
            depth: 2.,
            extinction: Vec3::new(0.4, 0.15, 0.08),
            in_scattering: Vec3::new(0.01, 0.06, 0.08),
            use_water_field: Default::default(),
            use_ocean: Default::default(),
            active: true,
        }
    }
}

/// Open sea with significant wave height in metres and explicit absolute time.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "ocean3d")]
#[repr(C)]
pub struct Ocean3d {
    pub height: f32,
    pub wind: Vec2,
    pub extent: f32,
    pub seconds: f32,
    pub foam: bool,
    pub shader: AssetId,
    pub base_color: Vec4,
    pub roughness: f32,
    pub ior: f32,
    pub transmission: f32,
    pub active: bool,
}
impl Default for Ocean3d {
    fn default() -> Self {
        Self {
            height: 1.5,
            wind: Vec2::new(10., 4.),
            extent: 256.,
            seconds: Default::default(),
            foam: Default::default(),
            shader: Default::default(),
            base_color: Vec4::new(0.02, 0.12, 0.16, 1.),
            roughness: 0.1,
            ior: 1.33,
            transmission: 1.,
            active: true,
        }
    }
}
