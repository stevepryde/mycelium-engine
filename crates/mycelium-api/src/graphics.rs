//! 3D graphics settings, decals, live specular probes, and additive glow components (`REN-7`, `REN-8`).
//!
//! Pure `#[repr(C)]` data types and `#[repr(u32)]` enums with zero GPU or `sgl-3d` dependencies (`ARCH-2`).

pub use crate::water::*;
use glam::{Vec2, Vec3, Vec4};
use mycelium_macros::{Component, Tune};
use mycelium_schema::AssetId;

macro_rules! graphics_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $($variant:ident = $val:literal),* $(,)?
        }
        default = $default_variant:ident;
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u32)]
        pub enum $name {
            $(
                $variant = $val,
            )*
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default_variant
            }
        }

        impl $name {
            #[must_use]
            pub const fn from_u32(v: u32) -> Self {
                match v {
                    $($val => Self::$variant,)*
                    _ => Self::$default_variant,
                }
            }
        }
    };
}

graphics_enum! {
    /// Quality tier that `Preset` settings resolve against (mirrors `sgl_3d::settings::RenderPreset`).
    pub enum RenderPreset3d {
        High = 0,
        Low = 1,
        Medium = 2,
    }
    default = High;
}

graphics_enum! {
    /// Display transform applied after exposure and color grading (mirrors `sgl_3d::ToneMapping`).
    pub enum ToneMapping3d {
        KhronosPbrNeutral = 0,
        AcesFilmic = 1,
        Agx = 2,
    }
    default = KhronosPbrNeutral;
}

graphics_enum! {
    /// AgX creative contrast/saturation look (mirrors `sgl_3d::AgxLook`).
    pub enum AgxLook3d {
        None = 0,
        Punchy = 1,
        Golden = 2,
    }
    default = None;
}

graphics_enum! {
    /// Automatic clipmapped voxel GI quality (mirrors `sgl_3d::settings::DynamicGiQuality`).
    pub enum DynamicGiQuality3d {
        Off = 0,
        Low = 1,
        Medium = 2,
        High = 3,
        Preset = 4,
    }
    default = Preset;
}

graphics_enum! {
    /// Antialiasing / temporal upscaling method (mirrors `sgl_3d::settings::Antialiasing`).
    pub enum Antialiasing3d {
        Preset = 0,
        Off = 1,
        Smaa = 2,
        Taa = 3,
        Fsr3 = 4,
    }
    default = Preset;
}

graphics_enum! {
    /// AMD FSR 3.1 quality mode (mirrors `sgl_3d::settings::FsrQuality`).
    pub enum FsrQuality3d {
        NativeAa = 0,
        Quality = 1,
        Balanced = 2,
        Performance = 3,
        UltraPerformance = 4,
        Preset = 5,
    }
    default = Preset;
}

graphics_enum! {
    /// SMAA edge search preset (mirrors `sgl_3d::settings::SmaaQuality`).
    pub enum SmaaQuality3d {
        Low = 0,
        Medium = 1,
        High = 2,
        Ultra = 3,
    }
    default = Medium;
}

graphics_enum! {
    /// Spatial reconstruction when scene resolution is below output size (mirrors `sgl_3d::settings::Upscaling`).
    pub enum Upscaling3d {
        Off = 0,
        On = 1,
    }
    default = Off;
}

graphics_enum! {
    /// AMD RCAS sharpening toggle (mirrors `sgl_3d::settings::Sharpening`).
    pub enum Sharpening3d {
        Preset = 0,
        Off = 1,
        On = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Internal scene resolution mode (mirrors `sgl_3d::settings::SceneResolution`).
    pub enum SceneResolution3d {
        Preset = 0,
        Hd = 1,
        FullHd = 2,
        Full = 3,
        ThreeQuarter = 4,
        Half = 5,
    }
    default = Preset;
}

graphics_enum! {
    /// Material texture anisotropic filtering clamp (mirrors `sgl_3d::settings::AnisotropicFiltering`).
    pub enum AnisotropicFiltering3d {
        Off = 0,
        X2 = 1,
        X4 = 2,
        X8 = 3,
        X16 = 4,
        Preset = 5,
    }
    default = Preset;
}

graphics_enum! {
    /// Bloom pass toggle (mirrors `sgl_3d::settings::Bloom`).
    pub enum BloomMode3d {
        Preset = 0,
        Off = 1,
        On = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Shadow map atlas sizes and filtering tier (mirrors `sgl_3d::settings::ShadowQuality`).
    pub enum ShadowQuality3d {
        Low = 0,
        High = 1,
        Preset = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Contact-hardening soft shadows (mirrors `sgl_3d::settings::SoftShadows`).
    pub enum SoftShadows3d {
        Preset = 0,
        Off = 1,
        On = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Ray-traced shadow denoiser quality (mirrors `sgl_3d::settings::RayTracedShadowQuality`).
    pub enum RayTracedShadowQuality3d {
        Preset = 0,
        Low = 1,
        High = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Screen-space directional contact shadows (mirrors `sgl_3d::settings::ContactShadows`).
    pub enum ContactShadows3d {
        Off = 0,
        Short = 1,
        Medium = 2,
        Long = 3,
    }
    default = Off;
}

graphics_enum! {
    /// XeGTAO ambient occlusion sample tier (mirrors `sgl_3d::settings::AmbientOcclusionQuality`).
    pub enum AmbientOcclusionQuality3d {
        Off = 0,
        Low = 1,
        Medium = 2,
        High = 3,
        Ultra = 4,
        Preset = 5,
    }
    default = Off;
}

graphics_enum! {
    /// Screen-space reflection resolution (mirrors `sgl_3d::settings::ScreenSpaceReflections`).
    pub enum ScreenSpaceReflections3d {
        Off = 0,
        Half = 1,
        Full = 2,
        Preset = 3,
    }
    default = Off;
}

graphics_enum! {
    /// Reflection trace/filter algorithm (mirrors `sgl_3d::settings::ReflectionMethod`).
    pub enum ReflectionMethod3d {
        Crystal = 0,
        Velvet = 1,
    }
    default = Crystal;
}

graphics_enum! {
    /// World-space fallback reflections (mirrors `sgl_3d::settings::WorldSpaceReflections`).
    pub enum WorldSpaceReflections3d {
        Off = 0,
        Moving = 1,
        All = 2,
    }
    default = Off;
}

graphics_enum! {
    /// Planar reflector render scale (mirrors `sgl_3d::settings::PlanarReflections`).
    pub enum PlanarReflections3d {
        Off = 0,
        Quarter = 1,
        Half = 2,
        Full = 3,
    }
    default = Half;
}

graphics_enum! {
    /// Volumetric fog froxel grid resolution (mirrors `sgl_3d::settings::FogQuality`).
    pub enum FogQuality3d {
        Low = 0,
        High = 1,
        Preset = 2,
    }
    default = Preset;
}

graphics_enum! {
    /// Thin-lens depth-of-field ring quality (mirrors `sgl_3d::settings::DepthOfField`).
    pub enum DepthOfFieldQuality3d {
        Off = 0,
        Low = 1,
        Medium = 2,
        High = 3,
    }
    default = Off;
}

graphics_enum! {
    /// Shutter-angle motion blur quality (mirrors `sgl_3d::settings::MotionBlur`).
    pub enum MotionBlurQuality3d {
        Off = 0,
        Reduced = 1,
        Full = 2,
    }
    default = Off;
}

graphics_enum! {
    /// Live specular probe refresh pacing (mirrors `sgl_3d::ProbeRefreshPace`).
    pub enum ProbeRefreshPace3d {
        FacePerCall = 0,
        FacesThenFilter = 1,
        Whole = 2,
    }
    default = FacePerCall;
}

graphics_enum! {
    /// Transient additive 3D glow primitive shape expanded into `sgl_3d::effects::Glow` vertices.
    pub enum GlowShape3d {
        Billboard = 0,
        TaperedPlume = 1,
        TracerLine = 2,
    }
    default = Billboard;
}

/// Optional local presentation singleton for the resolved 3D view, before the HUD.
/// Use a WGSL shader whose `EffectParams` contains one `vec4<f32>`. Set the
/// asset at startup, even if disabled, to warm the pipeline in the loading gate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "hdr_effect3d")]
#[repr(C)]
pub struct HdrEffect3d {
    pub shader: AssetId,
    pub params: Vec4,
    pub enabled: bool,
}

/// Optional procedural WGSL sky layer for `FrameEnvironment::Sky` (`sgl_3d::Sky::layer`).
/// Renders identically across primary views, planar reflections, WSR misses, and IBL probes.
/// `params` holds up to 96 bytes (`SKY_LAYER_PARAMS_MAX_BYTES`), sliced to the shader's exact layout size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "sky_layer3d")]
#[repr(C)]
pub struct SkyLayer3d {
    pub shader: AssetId,
    pub params: [Vec4; 6],
    pub enabled: bool,
}

graphics_enum! {
    pub enum OceanQuality3d { Off = 0, Low = 1, Medium = 2, High = 3 }
    default = Off;
}
graphics_enum! {
    pub enum CausticsQuality3d { Off = 0, Low = 1, High = 2 }
    default = Off;
}

/// Complete `sgl_3d::settings::Settings` runtime quality and feature configuration (`REN-8`).
///
/// Local presentation state (not replicated across multiplayer peers). Tunable live via Director HUD or MCP.
#[derive(Clone, Copy, Debug, PartialEq, Component, Tune)]
#[component(slug = "graphics_settings3d", tuneable)]
#[tune_resource(slug = "graphics_settings3d")]
#[repr(C)]
pub struct GraphicsSettings3d {
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub ocean: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub water_caustics: u32,
    pub fog_fields: bool,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub preset: u32,
    #[tune(min = 0.0, max = 5.0, step = 1.0)]
    pub scene_resolution: u32,
    #[tune(min = 0.0, max = 1.0, step = 1.0)]
    pub upscaling: u32,
    #[tune(min = 0.0, max = 4.0, step = 1.0)]
    pub antialiasing: u32,
    #[tune(min = 0.0, max = 5.0, step = 1.0)]
    pub fsr_quality: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub sharpening: u32,
    #[tune(min = 0.0, max = 1.0, step = 0.05)]
    pub sharpness: f32,
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub smaa_quality: u32,
    #[tune(min = 0.0, max = 5.0, step = 1.0)]
    pub anisotropic_filtering: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub bloom: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub tone_mapping: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub shadow_quality: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub soft_shadows: u32,
    #[tune(min = 0.0, max = 5.0, step = 1.0)]
    pub ambient_occlusion: u32,
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub screen_space_reflections: u32,
    #[tune(min = 0.0, max = 1.0, step = 1.0)]
    pub reflection_method: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub world_space_reflections: u32,
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub planar_reflections: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub ray_traced_shadow_quality: u32,
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub contact_shadows: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub fog_quality: u32,
    #[tune(min = 0.0, max = 4.0, step = 1.0)]
    pub dynamic_gi: u32,
    #[tune(min = 0.0, max = 3.0, step = 1.0)]
    pub depth_of_field: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub motion_blur: u32,
    /// Prefer hardware ray queries when available. Set false to force portable traversal.
    pub hardware_ray_tracing: bool,
    pub ray_traced_shadows: bool,
    pub occlusion_culling: bool,
    pub atmosphere: bool,
    pub fog_filter: bool,
    pub volume_paths: bool,
    pub heat_distortion: bool,
}

impl GraphicsSettings3d {
    /// Maximum desktop visual fidelity preset.
    #[must_use]
    pub const fn ultra() -> Self {
        Self {
            preset: RenderPreset3d::High as u32,
            scene_resolution: SceneResolution3d::Full as u32,
            upscaling: Upscaling3d::Off as u32,
            antialiasing: Antialiasing3d::Taa as u32,
            fsr_quality: FsrQuality3d::Quality as u32,
            sharpening: Sharpening3d::On as u32,
            sharpness: 0.8,
            smaa_quality: SmaaQuality3d::Ultra as u32,
            anisotropic_filtering: AnisotropicFiltering3d::X16 as u32,
            bloom: BloomMode3d::On as u32,
            tone_mapping: ToneMapping3d::KhronosPbrNeutral as u32,
            shadow_quality: ShadowQuality3d::High as u32,
            soft_shadows: SoftShadows3d::On as u32,
            ambient_occlusion: AmbientOcclusionQuality3d::Ultra as u32,
            screen_space_reflections: ScreenSpaceReflections3d::Full as u32,
            reflection_method: ReflectionMethod3d::Velvet as u32,
            world_space_reflections: WorldSpaceReflections3d::Moving as u32,
            planar_reflections: PlanarReflections3d::Half as u32,
            ray_traced_shadow_quality: RayTracedShadowQuality3d::Preset as u32,
            contact_shadows: ContactShadows3d::Medium as u32,
            fog_quality: FogQuality3d::High as u32,
            ocean: OceanQuality3d::High as u32,
            water_caustics: CausticsQuality3d::High as u32,
            fog_fields: true,
            dynamic_gi: DynamicGiQuality3d::High as u32,
            depth_of_field: DepthOfFieldQuality3d::Off as u32,
            motion_blur: MotionBlurQuality3d::Off as u32,
            hardware_ray_tracing: true,
            ray_traced_shadows: false,
            occlusion_culling: false,
            atmosphere: true,
            fog_filter: true,
            volume_paths: true,
            heat_distortion: false,
        }
    }

    /// Balanced desktop default preset (`Default`).
    #[must_use]
    pub const fn high() -> Self {
        Self {
            preset: RenderPreset3d::High as u32,
            scene_resolution: SceneResolution3d::Preset as u32,
            upscaling: Upscaling3d::Off as u32,
            antialiasing: Antialiasing3d::Taa as u32,
            fsr_quality: FsrQuality3d::Quality as u32,
            sharpening: Sharpening3d::Preset as u32,
            sharpness: 0.8,
            smaa_quality: SmaaQuality3d::High as u32,
            anisotropic_filtering: AnisotropicFiltering3d::X8 as u32,
            bloom: BloomMode3d::On as u32,
            tone_mapping: ToneMapping3d::KhronosPbrNeutral as u32,
            shadow_quality: ShadowQuality3d::High as u32,
            soft_shadows: SoftShadows3d::On as u32,
            ambient_occlusion: AmbientOcclusionQuality3d::High as u32,
            screen_space_reflections: ScreenSpaceReflections3d::Half as u32,
            reflection_method: ReflectionMethod3d::Velvet as u32,
            world_space_reflections: WorldSpaceReflections3d::Off as u32,
            planar_reflections: PlanarReflections3d::Half as u32,
            ray_traced_shadow_quality: RayTracedShadowQuality3d::Preset as u32,
            contact_shadows: ContactShadows3d::Off as u32,
            fog_quality: FogQuality3d::High as u32,
            ocean: OceanQuality3d::Medium as u32,
            water_caustics: CausticsQuality3d::Low as u32,
            fog_fields: true,
            dynamic_gi: DynamicGiQuality3d::High as u32,
            depth_of_field: DepthOfFieldQuality3d::Off as u32,
            motion_blur: MotionBlurQuality3d::Off as u32,
            hardware_ray_tracing: true,
            ray_traced_shadows: false,
            occlusion_culling: false,
            atmosphere: true,
            fog_filter: true,
            volume_paths: true,
            heat_distortion: false,
        }
    }

    /// Mid-tier preset targeting integrated GPUs and high-DPI laptops.
    #[must_use]
    pub const fn medium() -> Self {
        Self {
            preset: RenderPreset3d::Medium as u32,
            scene_resolution: SceneResolution3d::Preset as u32,
            upscaling: Upscaling3d::Off as u32,
            antialiasing: Antialiasing3d::Taa as u32,
            fsr_quality: FsrQuality3d::Preset as u32,
            sharpening: Sharpening3d::Preset as u32,
            sharpness: 0.8,
            smaa_quality: SmaaQuality3d::Medium as u32,
            anisotropic_filtering: AnisotropicFiltering3d::Preset as u32,
            bloom: BloomMode3d::Preset as u32,
            tone_mapping: ToneMapping3d::KhronosPbrNeutral as u32,
            shadow_quality: ShadowQuality3d::Preset as u32,
            soft_shadows: SoftShadows3d::Preset as u32,
            ambient_occlusion: AmbientOcclusionQuality3d::Preset as u32,
            screen_space_reflections: ScreenSpaceReflections3d::Preset as u32,
            reflection_method: ReflectionMethod3d::Velvet as u32,
            world_space_reflections: WorldSpaceReflections3d::Off as u32,
            planar_reflections: PlanarReflections3d::Quarter as u32,
            ray_traced_shadow_quality: RayTracedShadowQuality3d::Preset as u32,
            contact_shadows: ContactShadows3d::Off as u32,
            fog_quality: FogQuality3d::Preset as u32,
            ocean: OceanQuality3d::Low as u32,
            water_caustics: CausticsQuality3d::Low as u32,
            fog_fields: true,
            dynamic_gi: DynamicGiQuality3d::Preset as u32,
            depth_of_field: DepthOfFieldQuality3d::Off as u32,
            motion_blur: MotionBlurQuality3d::Off as u32,
            hardware_ray_tracing: true,
            ray_traced_shadows: false,
            occlusion_culling: false,
            atmosphere: true,
            fog_filter: true,
            volume_paths: true,
            heat_distortion: false,
        }
    }

    /// Low-overhead preset for mobile / entry WebGPU targets.
    #[must_use]
    pub const fn low() -> Self {
        Self {
            preset: RenderPreset3d::Low as u32,
            scene_resolution: SceneResolution3d::Hd as u32,
            upscaling: Upscaling3d::On as u32,
            antialiasing: Antialiasing3d::Smaa as u32,
            fsr_quality: FsrQuality3d::Performance as u32,
            sharpening: Sharpening3d::Preset as u32,
            sharpness: 0.8,
            smaa_quality: SmaaQuality3d::Medium as u32,
            anisotropic_filtering: AnisotropicFiltering3d::X2 as u32,
            bloom: BloomMode3d::Off as u32,
            tone_mapping: ToneMapping3d::KhronosPbrNeutral as u32,
            shadow_quality: ShadowQuality3d::Low as u32,
            soft_shadows: SoftShadows3d::Off as u32,
            ambient_occlusion: AmbientOcclusionQuality3d::Off as u32,
            screen_space_reflections: ScreenSpaceReflections3d::Off as u32,
            reflection_method: ReflectionMethod3d::Velvet as u32,
            world_space_reflections: WorldSpaceReflections3d::Off as u32,
            planar_reflections: PlanarReflections3d::Off as u32,
            ray_traced_shadow_quality: RayTracedShadowQuality3d::Preset as u32,
            contact_shadows: ContactShadows3d::Off as u32,
            fog_quality: FogQuality3d::Low as u32,
            ocean: OceanQuality3d::Off as u32,
            water_caustics: CausticsQuality3d::Off as u32,
            fog_fields: false,
            dynamic_gi: DynamicGiQuality3d::Off as u32,
            depth_of_field: DepthOfFieldQuality3d::Off as u32,
            motion_blur: MotionBlurQuality3d::Off as u32,
            hardware_ray_tracing: true,
            ray_traced_shadows: false,
            occlusion_culling: false,
            atmosphere: true,
            fog_filter: false,
            volume_paths: false,
            heat_distortion: false,
        }
    }
}

impl Default for GraphicsSettings3d {
    fn default() -> Self {
        Self::high()
    }
}

/// Box-projected PBR decal matching `sgl_3d::Decal` (`REN-7`).
/// Projects down the entity's local `-Y` across box extents `size` (`X` = U, `Z` = V).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "decal3d", replicated)]
#[repr(C)]
pub struct Decal3d {
    pub base_color_map: AssetId,
    pub normal_map: AssetId,
    pub metallic_roughness_map: AssetId,
    pub color: Vec4,
    pub size: Vec3,
    #[tune(min = 0.0, max = 1.0, step = 0.05)]
    pub base_color_mix: f32,
    #[tune(min = 0.0, max = 8.0, step = 0.05)]
    pub upper_fade: f32,
    #[tune(min = 0.0, max = 8.0, step = 0.05)]
    pub lower_fade: f32,
    #[tune(min = 0.0, max = 0.999, step = 0.05)]
    pub normal_fade: f32,
    pub visible: bool,
}

impl Default for Decal3d {
    fn default() -> Self {
        Self {
            base_color_map: AssetId::NONE,
            normal_map: AssetId::NONE,
            metallic_roughness_map: AssetId::NONE,
            color: Vec4::ONE,
            size: Vec3::splat(2.0),
            base_color_mix: 1.0,
            upper_fade: 0.3,
            lower_fade: 0.3,
            normal_fade: 0.0,
            visible: true,
        }
    }
}

/// GPU-captured specular reflection probe matching `sgl_3d::LiveSpecularProbe` (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "live_specular_probe3d", replicated)]
#[repr(C)]
pub struct LiveSpecularProbe3d {
    pub capture_offset: Vec3,
    pub influence_min: Vec3,
    pub influence_max: Vec3,
    pub blend: Vec3,
    pub proxy_min: Vec3,
    pub proxy_max: Vec3,
    pub face_size: u32,
    pub hidden_groups: u32,
    #[tune(min = 0.0, max = 2.0, step = 1.0)]
    pub refresh_pace: u32,
    /// Number of complete probe publications to run on spawn (`0` = disabled, `1` = bake once, `2` = 2-bounce warmup).
    pub warmup_refreshes: u32,
    /// Frames between periodic refreshes after warmup (`0` = static after warmup, `1` = continuous).
    pub refresh_interval_frames: u32,
    /// Increment after a change in the captured room. Multiple requests
    /// before the next capture are served by the same publication.
    pub refresh_revision: u32,
    pub use_box_proxy: bool,
    pub active: bool,
}

impl Default for LiveSpecularProbe3d {
    fn default() -> Self {
        Self {
            capture_offset: Vec3::ZERO,
            influence_min: Vec3::splat(-5.0),
            influence_max: Vec3::splat(5.0),
            blend: Vec3::splat(1.0),
            proxy_min: Vec3::splat(-5.0),
            proxy_max: Vec3::splat(5.0),
            face_size: 128,
            hidden_groups: 0,
            refresh_pace: ProbeRefreshPace3d::FacePerCall as u32,
            warmup_refreshes: 2,
            refresh_interval_frames: 0,
            refresh_revision: 0,
            use_box_proxy: true,
            active: true,
        }
    }
}

/// Additive world-space 3D glow primitive expanded into `sgl_3d::effects::Glow` vertices (`REN-7`).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
#[component(slug = "glow3d", replicated)]
#[repr(C)]
pub struct Glow3d {
    pub color: Vec4,
    /// For `Billboard`/`TaperedPlume`: `(width, length_or_height, 0)`.
    /// For `TracerLine`: local-space offset to the opposite line endpoint.
    pub extent_or_tail: Vec3,
    pub soft_distance: f32,
    pub taper: f32,
    pub ripple_frequency: Vec2,
    pub ripple_amplitude: f32,
    /// `0` = `Billboard`, `1` = `TaperedPlume`, `2` = `TracerLine`.
    pub shape: u32,
    pub visible: bool,
}

impl Default for Glow3d {
    fn default() -> Self {
        Self {
            color: Vec4::ONE,
            extent_or_tail: Vec3::new(0.5, 0.5, 0.0),
            soft_distance: 0.15,
            taper: 2.0,
            ripple_frequency: Vec2::new(62.83, 18.0),
            ripple_amplitude: 0.3,
            shape: GlowShape3d::Billboard as u32,
            visible: true,
        }
    }
}

/// Asset category requested by [`PreloadAsset3d`] for upfront level preloading (`REN-8`, `ARCH-4`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreloadAssetKind3d {
    /// `.glb` / `.gltf` model (optionally paired with a custom `.wgsl` surface shader).
    #[default]
    Model = 0,
    /// Decal or spotlight cookie image sampled in sRGB (`Sampling::Color`).
    DecalColor = 1,
    /// Decal normal or ORM image sampled linearly (`Sampling::Data`).
    DecalData = 2,
    /// Decal image sampled in both sRGB and linear modes.
    DecalColorAndData = 3,
    /// `.wav` audio clip decoded into the audio engine before first playback.
    Audio = 4,
    /// `.mat.ron` PBR kit material decoded and uploaded before chunk streaming.
    Material = 5,
}

impl PreloadAssetKind3d {
    #[must_use]
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::DecalColor,
            2 => Self::DecalData,
            3 => Self::DecalColorAndData,
            4 => Self::Audio,
            5 => Self::Material,
            _ => Self::Model,
        }
    }
}

/// Declarative scene-preload request processed during `LoadingGate` so dynamically spawned models,
/// custom shaders, decals, PBR materials, and audio clips never stall mid-gameplay (`REN-8`, `ARCH-4`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "preload_asset3d", replicated)]
#[repr(C)]
pub struct PreloadAsset3d {
    /// [`PreloadAssetKind3d`] discriminant.
    pub kind: u32,
    /// Primary asset path (`AssetId` of `.glb`, decal image, `.wav`, or `.mat.ron`).
    pub asset: AssetId,
    /// Optional custom `.wgsl` surface shader paired with a [`PreloadAssetKind3d::Model`] asset.
    pub shader: AssetId,
}

impl PreloadAsset3d {
    #[must_use]
    pub const fn model(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::Model as u32,
            asset,
            shader: AssetId::NONE,
        }
    }

    #[must_use]
    pub const fn model_with_shader(asset: AssetId, shader: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::Model as u32,
            asset,
            shader,
        }
    }

    #[must_use]
    pub const fn decal_color(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::DecalColor as u32,
            asset,
            shader: AssetId::NONE,
        }
    }

    #[must_use]
    pub const fn decal_data(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::DecalData as u32,
            asset,
            shader: AssetId::NONE,
        }
    }

    #[must_use]
    pub const fn decal_color_and_data(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::DecalColorAndData as u32,
            asset,
            shader: AssetId::NONE,
        }
    }

    #[must_use]
    pub const fn audio(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::Audio as u32,
            asset,
            shader: AssetId::NONE,
        }
    }

    #[must_use]
    pub const fn material(asset: AssetId) -> Self {
        Self {
            kind: PreloadAssetKind3d::Material as u32,
            asset,
            shader: AssetId::NONE,
        }
    }
}
