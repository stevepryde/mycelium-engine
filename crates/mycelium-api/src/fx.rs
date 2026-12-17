use glam::{Vec3, Vec4};
use mycelium_macros::Component;
use mycelium_schema::AssetId;

/// Scene-wide additive particles. WorldTransform3d centres the axis-aligned box.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "particle_pool3d")]
#[repr(C)]
pub struct ParticlePool3d {
    pub capacity: u32,
    pub half_extents: Vec3,
    pub lifetime: f32,
    pub seed: u32,
    pub gravity: Vec3,
    pub drag: f32,
    pub size: f32,
    pub color: Vec4,
    pub soft_distance: f32,
    pub reset_revision: u32,
    pub active: bool,
}
impl Default for ParticlePool3d {
    fn default() -> Self {
        Self {
            capacity: 2048,
            half_extents: Vec3::splat(24.),
            lifetime: 1.,
            seed: 0,
            gravity: Vec3::new(0., -9.81, 0.),
            drag: 1.5,
            size: 0.05,
            color: Vec4::new(3., 1.5, 0.4, 1.),
            soft_distance: 0.08,
            reset_revision: 0,
            active: true,
        }
    }
}

/// Change serial to emit once at the transform, with world velocity in m/s.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "particle_burst3d")]
#[repr(C)]
pub struct ParticleBurst3d {
    pub velocity: Vec3,
    pub spread: f32,
    pub count: u32,
    pub serial: u32,
    pub active: bool,
}
impl Default for ParticleBurst3d {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            spread: 0.,
            count: 0,
            serial: 0,
            active: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum FogFieldPattern3d {
    Plume = 0,
    Fireball = 1,
    DriftingMist = 2,
    ThresholdHaze = 3,
}

/// Local density and linear emission in a rotated box. Phase is in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "fog_field3d")]
#[repr(C)]
pub struct FogField3d {
    pub size: Vec3,
    pub density: f32,
    pub albedo: Vec3,
    pub emission: Vec3,
    pub edge_fade: f32,
    pub pattern: u32,
    pub phase: f32,
    pub seed: u32,
    pub visible: bool,
}
impl Default for FogField3d {
    fn default() -> Self {
        Self {
            size: Vec3::splat(4.),
            density: 0.35,
            albedo: Vec3::splat(0.7),
            emission: Vec3::ZERO,
            edge_fade: 0.4,
            pattern: FogFieldPattern3d::Plume as u32,
            phase: 0.,
            seed: 0,
            visible: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum RayEmissionPattern3d {
    SolidPulse = 0,
    ScanlineProjection = 1,
    PortalSlit = 2,
    AlertBoard = 3,
}

/// Linear emission for GI and reflection hits. Set at least one selector.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "ray_emission3d")]
#[repr(C)]
pub struct RayEmission3d {
    pub target_asset: AssetId,
    pub target_shader: AssetId,
    pub color_a: Vec3,
    pub color_b: Vec3,
    pub intensity: f32,
    pub pattern: u32,
    pub phase: f32,
    pub active: bool,
}
impl Default for RayEmission3d {
    fn default() -> Self {
        Self {
            target_asset: AssetId::NONE,
            target_shader: AssetId::NONE,
            color_a: Vec3::ONE,
            color_b: Vec3::ZERO,
            intensity: 1.,
            pattern: RayEmissionPattern3d::SolidPulse as u32,
            phase: 0.,
            active: true,
        }
    }
}
