use glam::{Vec2, Vec3, Vec4};
use mycelium_macros::Component;
use mycelium_schema::AssetId;

/// How a GPU particle pool composites its camera-facing quads (mirrors `sgl_3d::ParticleBlend`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum ParticleBlend3d {
    #[default]
    Additive = 0,
    Blended = 1,
}

impl ParticleBlend3d {
    #[must_use]
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Blended,
            _ => Self::Additive,
        }
    }
}

/// GPU particle simulation box. `WorldTransform3d` centres the axis-aligned box.
/// Multiple pools can coexist, distinguished by `pool_tag` for `ParticleBurst3d` routing.
/// Leave `image` as `AssetId::NONE` for soft radial orbs, or supply a sprite texture path.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "particle_pool3d")]
#[repr(C)]
pub struct ParticlePool3d {
    pub pool_tag: u32,
    pub capacity: u32,
    pub half_extents: Vec3,
    pub lifetime: f32,
    pub seed: u32,
    pub gravity: Vec3,
    pub drag: f32,
    pub size: f32,
    pub image: AssetId,
    pub blend: u32,
    pub fade_in: f32,
    pub fade_out: f32,
    pub size_scale: Vec2,
    pub size_jitter: f32,
    pub brightness_jitter: f32,
    pub color: Vec4,
    pub soft_distance: f32,
    pub reset_revision: u32,
    pub active: bool,
}
impl Default for ParticlePool3d {
    fn default() -> Self {
        Self {
            pool_tag: 0,
            capacity: 2048,
            half_extents: Vec3::splat(24.),
            lifetime: 1.,
            seed: 0,
            gravity: Vec3::new(0., -9.81, 0.),
            drag: 1.5,
            size: 0.05,
            image: AssetId::NONE,
            blend: ParticleBlend3d::Additive as u32,
            fade_in: 0.1,
            fade_out: 0.2,
            size_scale: Vec2::ONE,
            size_jitter: 0.,
            brightness_jitter: 0.,
            color: Vec4::new(3., 1.5, 0.4, 1.),
            soft_distance: 0.08,
            reset_revision: 0,
            active: true,
        }
    }
}

/// Change serial to emit once at the transform, with world velocity in m/s.
/// `pool_tag` routes the burst to the active `ParticlePool3d` with matching tag.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "particle_burst3d")]
#[repr(C)]
pub struct ParticleBurst3d {
    pub pool_tag: u32,
    pub velocity: Vec3,
    pub spread: f32,
    pub count: u32,
    pub serial: u32,
    pub active: bool,
}
impl Default for ParticleBurst3d {
    fn default() -> Self {
        Self {
            pool_tag: 0,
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

/// Linear emission for GI and reflection hits. Set at least one selector (`target_asset` or `target_shader`).
/// Leave `shader` as `AssetId::NONE` to use the built-in CPU pattern modes (`pattern`),
/// or set `shader` to a WGSL `ray_emission` module for SGL's GPU-baked procedural emission.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "ray_emission3d")]
#[repr(C)]
pub struct RayEmission3d {
    pub target_asset: AssetId,
    pub target_shader: AssetId,
    pub shader: AssetId,
    pub shader_width: u32,
    pub shader_height: u32,
    pub shader_params: [Vec4; 4],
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
            shader: AssetId::NONE,
            shader_width: 64,
            shader_height: 64,
            shader_params: [Vec4::ZERO; 4],
            color_a: Vec3::ONE,
            color_b: Vec3::ZERO,
            intensity: 1.,
            pattern: RayEmissionPattern3d::SolidPulse as u32,
            phase: 0.,
            active: true,
        }
    }
}
