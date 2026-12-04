//! The authored world as a retained SGL scene. The frame carries no GPU handles.

use std::cell::OnceCell;
use std::collections::{HashMap, hash_map::Entry};

use sgl_2d::assets::{Assets, Texture};
use sgl_2d::canvas::blit::SCENE_FORMAT;
use sgl_2d::canvas::sprite::SpritePass;
use sgl_2d::canvas::{Camera, DrawList, Gpu, LightingSpace, fit_fractional, srgb_to_linear};
use sgl_3d::glam::{Mat4, Vec3};
use sgl_3d::{
    Backdrop, DirectionalShadow, FrameEnvironment, FrameInput, HemisphereLight, InstanceId,
    InstanceState, LightId, LiveSpecularProbeId, MaterialId, ModelId, Outline, PlanarReflectorId,
    ProbeRefresh, SelectionId, ViewOutput,
};

pub use sgl_3d::settings::{
    AmbientOcclusionQuality, AnisotropicFiltering, Antialiasing, Bloom, ContactShadows,
    DepthOfField, DynamicGiQuality, FogQuality, FrameRate, FsrQuality, MotionBlur,
    PlanarReflections, RayTracedShadowQuality, ReflectionMethod, RenderPreset, SceneResolution,
    ScreenSpaceIndirect, ScreenSpaceReflections, Settings, ShadowQuality, Sharpening, SmaaQuality,
    SoftShadows, ToneMapping, Upscaling, WorldSpaceReflections,
};
pub use sgl_3d::{
    AgxLook, AutoExposure, ColorGrading, ColorGradingGlobal, ColorGradingSection,
    CompensationCurve, DepthOfFieldParameters, DynamicGiVolume, EnvironmentLight, Exposure, Fog,
    FogVolume, Light, LightShape, LiveSpecularProbe, LocalExposure, Mist, Mobility,
    MotionBlurParameters, PlanarReflector, ProbeRefreshPace, Sky, SpecularProbeBox,
};

use crate::models3d::Models3d;

mod particles;
mod primitive;

/// Default Mycelium 3D settings (Low preset, Full scene resolution, AA off)
/// preserving backward compatibility when no `graphics3d` entity overrides them.
pub fn default_graphics_settings() -> Settings {
    Settings {
        preset: RenderPreset::Low,
        scene_resolution: SceneResolution::Full,
        antialiasing: Antialiasing::Off,
        ..Default::default()
    }
}

/// Camera projection mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Projection3d {
    #[default]
    Perspective,
    Orthographic,
}

/// A right-handed 3D camera. Local forward is −Z, up is +Y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera3d {
    pub world: Mat4,
    pub projection: Projection3d,
    /// Vertical field of view in radians (perspective).
    pub fov_y: f32,
    /// Positive near clipping distance in metres.
    pub near: f32,
    /// Far clipping distance in metres (orthographic).
    pub far: f32,
    /// Vertical span in world metres (orthographic).
    pub ortho_height: f32,
    /// Camera jumped (cut/teleport): restarts temporal history.
    pub cut: bool,
    /// Enabled material visibility groups bitmask.
    pub visibility_mask: u32,
    /// Thin-lens parameters used while `Settings::depth_of_field` is enabled.
    pub depth_of_field: DepthOfFieldParameters,
    /// Motion blur shutter parameters used while `Settings::motion_blur` is enabled.
    pub motion_blur: MotionBlurParameters,
}

impl Default for Camera3d {
    fn default() -> Self {
        Self {
            world: Mat4::IDENTITY,
            projection: Projection3d::Perspective,
            fov_y: 60.0_f32.to_radians(),
            near: 0.1,
            far: 1000.0,
            ortho_height: 10.0,
            cut: false,
            visibility_mask: 0,
            depth_of_field: DepthOfFieldParameters::default(),
            motion_blur: MotionBlurParameters::default(),
        }
    }
}

impl Camera3d {
    fn render_camera(self, canvas: (u32, u32)) -> Option<sgl_3d::Camera> {
        let view = self.world.inverse();
        if !view.is_finite()
            || !self.near.is_finite()
            || self.near <= 0.
            || canvas.0 == 0
            || canvas.1 == 0
        {
            return None;
        }
        let aspect = canvas.0 as f32 / canvas.1 as f32;
        let projection = match self.projection {
            Projection3d::Perspective => {
                if !(self.fov_y > 0. && self.fov_y < std::f32::consts::PI) {
                    return None;
                }
                sgl_3d::perspective(self.fov_y, aspect, self.near)
            }
            Projection3d::Orthographic => {
                if !self.ortho_height.is_finite()
                    || self.ortho_height <= 0.
                    || !self.far.is_finite()
                    || self.far <= self.near
                {
                    return None;
                }
                let half_h = self.ortho_height * 0.5;
                let half_w = half_h * aspect;
                // Reversed-Z right-handed orthographic projection (near -> 1, far -> 0).
                sgl_3d::glam::camera::rh::proj::directx::orthographic(
                    -half_w, half_w, -half_h, half_h, self.far, self.near,
                )
            }
        };
        Some(sgl_3d::Camera {
            view,
            eye: self.world.transform_point3(Vec3::ZERO),
            projection,
        })
    }

    /// A world-space ray through a point on the logical canvas.
    /// The direction is unit length, including for a parented camera.
    pub fn ray(self, position: crate::Vec2, canvas: (u32, u32)) -> Option<(Vec3, Vec3)> {
        let camera = self.render_camera(canvas)?;
        // The near plane has depth 1 in SGL's reversed-Z projection.
        let near_clip = Vec3::new(
            2. * position.x / canvas.0 as f32 - 1.,
            1. - 2. * position.y / canvas.1 as f32,
            1.,
        );
        let near_eye = camera.projection.inverse().project_point3(near_clip);
        match self.projection {
            Projection3d::Perspective => {
                let direction = self.world.transform_vector3(near_eye).try_normalize()?;
                Some((camera.eye, direction))
            }
            Projection3d::Orthographic => {
                let origin = self.world.transform_point3(near_eye);
                let direction = self.world.transform_vector3(Vec3::NEG_Z).try_normalize()?;
                Some((origin, direction))
            }
        }
    }
}

/// Opaque primitives one metre across with an sRGB base colour, or a game-relative GLB.
#[derive(Clone, Debug)]
pub enum Mesh3d {
    Box([f32; 4]),
    Sphere([f32; 4]),
    Model(String),
}

/// Per-instance linear material multipliers and additive emission applied on top
/// of a mesh's base materials.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialOverride3d {
    pub tint: [f32; 3],
    pub alpha: f32,
    pub emissive: [f32; 3],
}

#[derive(Clone, Debug)]
pub struct MeshInstance3d {
    /// The stable Mycelium entity ID.
    pub entity: u64,
    pub mesh: Mesh3d,
    pub world: Mat4,
    /// A deforming model's pose. None shows it as bound.
    pub deformation: Option<Deformation3d>,
    /// Optional per-instance tint, alpha and emission override.
    pub material_override: Option<MaterialOverride3d>,
    /// Whether shadow views, rays and probe captures include this instance.
    pub casts_shadow: bool,
    /// Static or moving instance hint for SGL's bakes, probes, BVHs and motion vectors.
    pub mobility: Mobility,
    /// Whether this instance is included in the scene outline selection.
    pub outlined: bool,
}

impl MeshInstance3d {
    pub fn new(entity: u64, mesh: Mesh3d, world: Mat4) -> Self {
        Self {
            entity,
            mesh,
            world,
            deformation: None,
            material_override: None,
            casts_shadow: true,
            mobility: Mobility::Moving,
            outlined: false,
        }
    }
}

/// A 3D billboard particle emitter extracted from `particles3d`.
/// `color_start` and `color_end` are linear RGB plus straight alpha in `0..=1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleEmitter3d {
    pub entity: u64,
    pub world: Mat4,
    pub rate: f32,
    pub burst: u32,
    pub lifetime: f32,
    pub speed: f32,
    pub spread: f32,
    pub gravity: Vec3,
    pub size_start: f32,
    pub size_end: f32,
    pub color_start: [f32; 4],
    pub color_end: [f32; 4],
    pub emissive: f32,
    pub active: bool,
    pub visible: bool,
}

/// A rig's joint matrices (`Rig::joint_matrices`) and morph weights.
#[derive(Clone, Debug, Default)]
pub struct Deformation3d {
    pub joints: Vec<Mat4>,
    pub morph_weights: Vec<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun3d {
    /// World-space direction that the light shines.
    pub direction: Vec3,
    /// sRGB color, converted to linear by the renderer.
    pub color: [f32; 3],
    pub illuminance: f32,
    /// Maximum shadow depth in metres. Zero disables shadows.
    pub shadow_distance: f32,
    /// Number of directional shadow cascades (1..=4).
    pub shadow_cascades: u32,
    /// How dark the shadow is (0..=1).
    pub shadow_opacity: f32,
    /// Volumetric fog scattering energy multiplier (>= 0).
    pub fog_energy: f32,
    /// Angular diameter of the light disc in radians.
    pub angular_diameter: f32,
}

impl Default for Sun3d {
    fn default() -> Self {
        Self {
            direction: Vec3::NEG_Z,
            color: [1.0; 3],
            illuminance: std::f32::consts::PI,
            shadow_distance: 0.0,
            shadow_cascades: 2,
            shadow_opacity: 1.0,
            fog_energy: 1.0,
            angular_diameter: sgl_3d::DirectionalLight::SUN_ANGULAR_DIAMETER,
        }
    }
}

/// What surrounds the 3D scene.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SkyMode3d {
    #[default]
    None,
    Procedural(Sky),
}

/// What the camera sees where no geometry is present.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BackdropMode3d {
    /// Uses `Environment` when `sky_mode` is `Procedural`, otherwise solid `background` color.
    #[default]
    Auto,
    Color([f32; 3]),
    Environment {
        yaw: f32,
        brightness: f32,
    },
}

/// Full environment, atmosphere, exposure, grading and outline description.
/// Colors (`sky_color`, `ground_color`, `fog_color`, `mist_*_color`, `backdrop_color`)
/// are sRGB; `outline_*_color` are sRGB RGBA; the renderer linearizes lighting colors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment3d {
    pub sky_color: [f32; 3],
    pub ground_color: [f32; 3],
    pub ambient: f32,
    pub fog_color: [f32; 3],
    pub fog_density: f32,
    pub fog_anisotropy: f32,
    pub fog_ambient: f32,
    pub fog_height: f32,
    pub fog_height_falloff: f32,
    pub fog_length: f32,
    pub fog_start: f32,
    pub fog_sky_affect: f32,
    pub atmosphere: bool,
    pub bloom: f32,
    pub sky_mode: SkyMode3d,
    pub backdrop: BackdropMode3d,
    pub backdrop_yaw: f32,
    pub backdrop_brightness: f32,
    pub diffuse_environment: EnvironmentLight,
    pub reflection_environment: EnvironmentLight,
    pub baked_lighting: bool,
    pub mist: Mist,
    pub exposure: Exposure,
    pub local_exposure: LocalExposure,
    pub color_grading: ColorGrading,
    pub ambient_occlusion_radius: f32,
    pub screen_space_indirect_radius: f32,
    pub shadow_softness: f32,
    pub outline_width: f32,
    pub outline_visible_color: [f32; 4],
    pub outline_hidden_color: [f32; 4],
}

impl Default for Environment3d {
    fn default() -> Self {
        Self {
            sky_color: [1.0; 3],
            ground_color: [0.7, 0.7, 0.7],
            ambient: 0.45,
            fog_color: [1.0; 3],
            fog_density: 0.0,
            fog_anisotropy: 0.2,
            fog_ambient: 0.3,
            fog_height: 0.0,
            fog_height_falloff: 0.0,
            fog_length: 64.0,
            fog_start: 0.0,
            fog_sky_affect: 1.0,
            atmosphere: false,
            bloom: 0.0,
            sky_mode: SkyMode3d::None,
            backdrop: BackdropMode3d::Auto,
            backdrop_yaw: 0.0,
            backdrop_brightness: 1.0,
            diffuse_environment: EnvironmentLight::default(),
            reflection_environment: EnvironmentLight::default(),
            baked_lighting: true,
            mist: Mist::default(),
            exposure: Exposure::default(),
            local_exposure: LocalExposure::default(),
            color_grading: ColorGrading::default(),
            ambient_occlusion_radius: 0.5,
            screen_space_indirect_radius: 5.0,
            shadow_softness: 1.0,
            outline_width: 0.0,
            outline_visible_color: [1.0, 1.0, 1.0, 1.0],
            outline_hidden_color: [1.0, 1.0, 1.0, 0.4],
        }
    }
}

/// How often a live specular reflection probe refreshes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReflectionProbeRefresh {
    #[default]
    Once,
    Always,
    FacePerFrame,
}

/// A live specular reflection probe keyed by Mycelium entity ID.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReflectionProbe3d {
    pub entity: u64,
    pub probe: LiveSpecularProbe,
    pub refresh: ReflectionProbeRefresh,
}

/// A planar reflector attached to a mesh entity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlanarReflector3d {
    pub entity: u64,
    pub reflector: PlanarReflector,
}

/// Canvas uses authored pixels. Other modes fit the canvas aspect ratio to
/// the physical presentation area, with optional limits on scene resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution3d {
    #[default]
    Canvas,
    Preset,
    Hd,
    FullHd,
    Native,
    ThreeQuarter,
    Half,
}

/// With a camera, the 3D world draws beneath the frame's screen-space items.
#[derive(Clone, Debug)]
pub struct SceneFrame3d {
    pub resolution: Resolution3d,
    /// Full SGL3D rendering settings resolved for this frame.
    pub settings: Settings,
    /// Presentation frame-rate target.
    pub frame_rate: FrameRate,
    /// Elapsed simulation time for this frame in seconds, used to advance
    /// client-side 3D VFX such as `particles3d`, scrolling normals and auto-exposure.
    pub dt: f32,
    pub camera: Option<Camera3d>,
    pub meshes: Vec<MeshInstance3d>,
    /// SGL draws the first two directional lights.
    pub lights: Vec<Sun3d>,
    /// Local SGL lights keyed by Mycelium entity id, with linear RGB colors.
    pub local_lights: Vec<(u64, Light)>,
    /// Active 3D particle emitters keyed by Mycelium entity id.
    pub particles: Vec<ParticleEmitter3d>,
    pub environment: Option<Environment3d>,
    /// Optional dynamic diffuse GI probe lattice (DDGI).
    pub dynamic_gi_volume: Option<DynamicGiVolume>,
    /// Localized volumetric fog boxes.
    pub fog_volumes: Vec<FogVolume>,
    /// Ground mist billboard positions in world space.
    pub mist_positions: Vec<[f32; 3]>,
    /// Planar reflectors attached to mesh entities.
    pub planar_reflectors: Vec<PlanarReflector3d>,
    /// Live GPU-captured specular reflection probes.
    pub reflection_probes: Vec<ReflectionProbe3d>,
    pub background: [f32; 3],
}

impl Default for SceneFrame3d {
    fn default() -> Self {
        Self {
            resolution: Resolution3d::default(),
            settings: default_graphics_settings(),
            frame_rate: FrameRate::default(),
            dt: 0.0,
            camera: None,
            meshes: Vec::new(),
            lights: Vec::new(),
            local_lights: Vec::new(),
            particles: Vec::new(),
            environment: None,
            dynamic_gi_volume: None,
            fog_volumes: Vec::new(),
            mist_positions: Vec::new(),
            planar_reflectors: Vec::new(),
            reflection_probes: Vec::new(),
            background: [0.; 3],
        }
    }
}

impl SceneFrame3d {
    pub(crate) fn reset(&mut self) {
        self.resolution = Resolution3d::default();
        self.settings = default_graphics_settings();
        self.frame_rate = FrameRate::default();
        self.dt = 0.0;
        self.camera = None;
        self.meshes.clear();
        self.lights.clear();
        self.local_lights.clear();
        self.particles.clear();
        self.environment = None;
        self.dynamic_gi_volume = None;
        self.fog_volumes.clear();
        self.mist_positions.clear();
        self.planar_reflectors.clear();
        self.reflection_probes.clear();
        self.background = [0.; 3];
    }

    fn view_input(
        &self,
        canvas: (u32, u32),
        elapsed_seconds: f64,
        outline_selection: Option<SelectionId>,
    ) -> Option<FrameInput> {
        let camera = self.camera?;
        let mut input = FrameInput::new(camera.render_camera(canvas)?);
        input.camera_cut = camera.cut;
        input.elapsed_seconds = elapsed_seconds;
        input.frame_time_ms = if self.dt.is_finite() && self.dt > 0.0 {
            self.dt * 1000.0
        } else {
            1000.0 / 60.0
        };
        input.visibility_mask = camera.visibility_mask;
        input.depth_of_field = camera.depth_of_field;
        input.motion_blur = camera.motion_blur;
        input.backdrop = Backdrop::Color(self.background.map(srgb_to_linear));
        input.hemisphere_light = HemisphereLight {
            sky_color: [1., 1., 1.],
            ground_color: [0.45, 0.45, 0.45],
            intensity: 0.45,
        };
        let has_fog_volumes = !self.fog_volumes.is_empty();
        if let Some(environment) = self.environment {
            input.hemisphere_light = HemisphereLight {
                sky_color: environment.sky_color.map(srgb_to_linear),
                ground_color: environment.ground_color.map(srgb_to_linear),
                intensity: environment.ambient,
            };
            input.environment = match environment.sky_mode {
                SkyMode3d::None => FrameEnvironment::None,
                SkyMode3d::Procedural(sky) => FrameEnvironment::Sky(sky),
            };
            input.backdrop = match environment.backdrop {
                BackdropMode3d::Auto => match environment.sky_mode {
                    SkyMode3d::Procedural(_) => Backdrop::Environment {
                        yaw: environment.backdrop_yaw,
                        brightness: environment.backdrop_brightness,
                    },
                    SkyMode3d::None => Backdrop::Color(self.background.map(srgb_to_linear)),
                },
                BackdropMode3d::Color(color) => Backdrop::Color(color.map(srgb_to_linear)),
                BackdropMode3d::Environment { yaw, brightness } => {
                    Backdrop::Environment { yaw, brightness }
                }
            };
            input.diffuse_environment = environment.diffuse_environment;
            input.reflection_environment = environment.reflection_environment;
            input.baked_lighting = environment.baked_lighting;
            input.atmosphere = environment.atmosphere
                || environment.fog_density > 0.
                || environment.mist.opacity > 0.
                || has_fog_volumes;
            input.fog = Fog {
                albedo: environment.fog_color.map(srgb_to_linear),
                density: environment.fog_density,
                anisotropy: environment.fog_anisotropy,
                ambient: environment.fog_ambient,
                height: environment.fog_height,
                height_falloff: environment.fog_height_falloff,
                length: environment.fog_length,
                start: environment.fog_start,
                sky_affect: environment.fog_sky_affect,
            };
            input.mist = environment.mist;
            input.exposure = environment.exposure;
            input.local_exposure = environment.local_exposure;
            input.bloom.intensity = environment.bloom;
            input.color_grading = environment.color_grading;
            input.ambient_occlusion_radius = environment.ambient_occlusion_radius;
            input.screen_space_indirect_radius = environment.screen_space_indirect_radius;
            input.shadow_softness = environment.shadow_softness;
            if environment.outline_width > 0.0
                && let Some(selection) = outline_selection
            {
                input.outline = Some(Outline {
                    selection,
                    width: environment.outline_width,
                    visible_color: environment.outline_visible_color,
                    hidden_color: environment.outline_hidden_color,
                });
            }
        } else if has_fog_volumes {
            input.atmosphere = true;
        }
        for (slot, sun) in input.directional_lights.iter_mut().zip(&self.lights) {
            *slot = sun
                .direction
                .try_normalize()
                .map(|direction| sgl_3d::DirectionalLight {
                    direction,
                    color: sun.color.map(srgb_to_linear),
                    illuminance: sun.illuminance,
                    shadow: (sun.shadow_distance > 0.).then_some(DirectionalShadow {
                        distance: sun.shadow_distance,
                        cascades: sun.shadow_cascades.clamp(1, 4),
                    }),
                    fog_energy: sun.fog_energy,
                    shadow_opacity: sun.shadow_opacity,
                    angular_diameter: sun.angular_diameter,
                });
        }
        Some(input)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FaultKey {
    Camera,
    Particles,
    DynamicGi,
    FogVolumes,
    Mist,
    PlanarReflector(u64),
    ReflectionProbe(u64),
    Entity(u64),
}

pub(crate) struct World3d {
    pub(crate) scene: sgl_3d::Scene,
    pub(crate) models: Models3d,
    pub(crate) reports: Vec<String>,
    faults: HashMap<FaultKey, String>,
    lights: HashMap<u64, LightId>,
    particles: particles::ParticleSystem3d,
    renderer: sgl_3d::Renderer,
    view: sgl_3d::View,
    settings: Settings,
    resolution: Resolution3d,
    pub(crate) frame_rate: FrameRate,
    elapsed_seconds: f64,
    /// The composed image when its physical dimensions differ from the canvas.
    output: Option<wgpu::TextureView>,
    capture_blitter: OnceCell<wgpu::util::TextureBlitter>,
    hud: SpritePass,
    input: Option<FrameInput>,
    instances: HashMap<u64, Placed>,
    primitives: HashMap<(primitive::Shape, [u32; 4], Option<u64>), Primitive>,
    dynamic_gi_volume: Option<DynamicGiVolume>,
    fog_volumes: Vec<FogVolume>,
    mist_positions: Vec<[f32; 3]>,
    planar_reflectors: HashMap<u64, PlanarReflectorEntry>,
    reflection_probes: HashMap<u64, LiveProbeEntry>,
    outline_selection: Option<SelectionId>,
    outlined_instances: Vec<InstanceId>,
}

struct Placed {
    id: InstanceId,
    mobility: Mobility,
    /// Primary material(s) used by this entity (for planar reflector binding).
    materials: Vec<MaterialId>,
    /// Instances of the model's instanced meshes, in transform order.
    extras: Vec<InstanceId>,
    /// The model's point and spot lights, in its order.
    lights: Vec<LightId>,
    /// Last applied per-instance material override (`None` = base materials).
    material_override: Option<sgl_3d::MaterialOverride>,
    visible_this_frame: bool,
}

struct Primitive {
    model: ModelId,
    material: MaterialId,
    used_this_frame: bool,
}

struct PlanarReflectorEntry {
    id: PlanarReflectorId,
    materials: Vec<MaterialId>,
}

struct LiveProbeEntry {
    id: LiveSpecularProbeId,
    face_size: u32,
    refresh: ReflectionProbeRefresh,
    published: bool,
}

impl World3d {
    /// Physical output size of the 3D render target for `resolution`.
    pub(crate) fn output_size(
        resolution: Resolution3d,
        presentation: (u32, u32),
        logical: (u32, u32),
    ) -> (u32, u32) {
        match resolution {
            Resolution3d::Canvas => logical,
            _ => {
                let rect = fit_fractional(presentation.0, presentation.1, logical.0, logical.1);
                (
                    rect.width.round().max(1.) as u32,
                    rect.height.round().max(1.) as u32,
                )
            }
        }
    }

    pub(crate) fn new(gpu: &Gpu, canvas: (u32, u32)) -> Self {
        let settings = default_graphics_settings();
        let renderer = sgl_3d::Renderer::new(&gpu.device);
        let view = sgl_3d::View::new(
            &renderer,
            &gpu.device,
            &gpu.queue,
            SCENE_FORMAT,
            [canvas.0, canvas.1],
            1.,
            &settings,
        )
        .expect("SGL accepts the logical canvas as an offscreen output");
        let mut scene = sgl_3d::Scene::with_options(
            &gpu.device,
            &gpu.queue,
            sgl_3d::SceneOptions {
                ray_data: sgl_3d::RayData::Enabled,
            },
        );
        let particles = particles::ParticleSystem3d::new(gpu, &mut scene)
            .expect("SGL accepts the procedural 3D particle sprite");
        Self {
            scene,
            models: Models3d::default(),
            reports: Vec::new(),
            faults: HashMap::new(),
            lights: HashMap::new(),
            particles,
            renderer,
            view,
            settings,
            resolution: Resolution3d::Canvas,
            frame_rate: FrameRate::Display,
            elapsed_seconds: 0.0,
            output: None,
            capture_blitter: OnceCell::new(),
            hud: SpritePass::new(
                &gpu.device,
                &gpu.queue,
                SCENE_FORMAT,
                SCENE_FORMAT,
                LightingSpace::Gamma,
            ),
            input: None,
            instances: HashMap::new(),
            primitives: HashMap::new(),
            dynamic_gi_volume: None,
            fog_volumes: Vec::new(),
            mist_positions: Vec::new(),
            planar_reflectors: HashMap::new(),
            reflection_probes: HashMap::new(),
            outline_selection: None,
            outlined_instances: Vec::new(),
        }
    }

    pub(crate) fn update_glyph_page(
        &mut self,
        gpu: &Gpu,
        page: sgl_2d::assets::Handle<Texture>,
        pixels: &Texture,
    ) {
        if self.hud.has_texture(page) {
            let _ = self.hud.upload(&gpu.device, &gpu.queue, page, pixels);
        }
    }

    pub(crate) fn prepare(&mut self, gpu: &Gpu, canvas: (u32, u32), frame: &SceneFrame3d) {
        self.resolution = frame.resolution;
        self.frame_rate = frame.frame_rate;
        self.settings = frame.settings;
        self.settings.scene_resolution = match frame.resolution {
            Resolution3d::Canvas | Resolution3d::Native => SceneResolution::Full,
            Resolution3d::Preset => SceneResolution::Preset,
            Resolution3d::Hd => SceneResolution::Hd,
            Resolution3d::FullHd => SceneResolution::FullHd,
            Resolution3d::ThreeQuarter => SceneResolution::ThreeQuarter,
            Resolution3d::Half => SceneResolution::Half,
        };
        if self.settings.bloom == Bloom::Preset {
            self.settings.bloom = if frame
                .environment
                .as_ref()
                .is_some_and(|environment| environment.bloom > 0.)
            {
                Bloom::On
            } else {
                Bloom::Off
            };
        }
        if frame.dt.is_finite() && frame.dt > 0.0 {
            self.elapsed_seconds += f64::from(frame.dt);
        }

        let previous_faults = std::mem::take(&mut self.faults);
        let reflector_entities: HashMap<u64, PlanarReflector> = frame
            .planar_reflectors
            .iter()
            .map(|r| (r.entity, r.reflector))
            .collect();

        let mut suns = Vec::new();
        let mut outlined = Vec::new();
        for item in &frame.meshes {
            let has_reflector = reflector_entities.contains_key(&item.entity);
            match self.place(gpu, item, has_reflector, &mut suns) {
                Ok(Some((id, extras))) => {
                    if item.outlined {
                        outlined.push(id);
                        outlined.extend(extras);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    self.faults.insert(
                        FaultKey::Entity(item.entity),
                        format!("entity {} mesh3d: {error}", item.entity),
                    );
                }
            }
        }
        self.sync_outline(outlined);
        self.sync_planar_reflectors(gpu, &frame.planar_reflectors);
        self.sync_lights(gpu, &frame.local_lights);
        self.sync_dynamic_gi(gpu, frame.dynamic_gi_volume);
        self.sync_fog_volumes(gpu, &frame.fog_volumes);
        self.sync_mist(gpu, &frame.mist_positions);
        self.sync_reflection_probes(gpu, &frame.reflection_probes);

        self.input = frame.view_input(canvas, self.elapsed_seconds, self.outline_selection);
        if frame.camera.is_some() && self.input.is_none() {
            self.faults.insert(
                FaultKey::Camera,
                "active 3D camera needs an invertible world transform, a positive near plane \
                 and valid perspective FOV or orthographic bounds"
                    .into(),
            );
        }
        // A model's directional lights take the slots the scene left free.
        if let Some(input) = &mut self.input {
            let free = input
                .directional_lights
                .iter_mut()
                .skip(frame.lights.len())
                .filter(|slot| slot.is_none());
            for (slot, sun) in free.zip(suns) {
                *slot = Some(sun);
            }
        }
        if let Err(error) = self
            .particles
            .step(gpu, &mut self.scene, frame.dt, &frame.particles)
        {
            self.faults
                .insert(FaultKey::Particles, format!("particles3d: {error}"));
        }
        for (source, error) in &self.faults {
            if previous_faults.get(source) != Some(error) {
                self.reports.push(error.clone());
            }
        }
        self.instances.retain(|_, placed| {
            if std::mem::take(&mut placed.visible_this_frame) {
                return true;
            }
            for id in std::iter::once(placed.id).chain(placed.extras.drain(..)) {
                self.scene.remove_instance(id).expect("live instance");
            }
            for light in placed.lights.drain(..) {
                self.scene.remove_light(light).expect("live model light");
            }
            false
        });
        self.models.release_unused(&mut self.scene);
        self.primitives.retain(|_, primitive| {
            if std::mem::take(&mut primitive.used_this_frame) {
                return true;
            }
            self.scene
                .remove_model(primitive.model)
                .expect("unused primitive");
            self.scene
                .remove_material(primitive.material)
                .expect("unused primitive material");
            false
        });
    }

    fn sync_outline(&mut self, mut instances: Vec<InstanceId>) {
        instances.sort_unstable_by_key(|id| format!("{id:?}"));
        instances.dedup();
        if instances.is_empty() {
            if let Some(selection) = self.outline_selection.take() {
                let _ = self.scene.remove_selection(selection);
            }
            self.outlined_instances.clear();
            return;
        }
        if self.outlined_instances == instances && self.outline_selection.is_some() {
            return;
        }
        match self.outline_selection {
            Some(selection) => {
                if self.scene.set_selection(selection, &instances).is_ok() {
                    self.outlined_instances = instances;
                }
            }
            None => {
                if let Ok(selection) = self.scene.add_selection(&instances) {
                    self.outline_selection = Some(selection);
                    self.outlined_instances = instances;
                }
            }
        }
    }

    fn sync_dynamic_gi(&mut self, gpu: &Gpu, volume: Option<DynamicGiVolume>) {
        if self.dynamic_gi_volume == volume {
            return;
        }
        match self.scene.set_dynamic_gi_volume(&gpu.device, volume) {
            Ok(()) => self.dynamic_gi_volume = volume,
            Err(error) => {
                self.faults
                    .insert(FaultKey::DynamicGi, format!("dynamic_gi_volume3d: {error}"));
            }
        }
    }

    fn sync_fog_volumes(&mut self, gpu: &Gpu, volumes: &[FogVolume]) {
        if self.fog_volumes == volumes {
            return;
        }
        match self
            .scene
            .update_fog_volumes(&gpu.device, &gpu.queue, volumes)
        {
            Ok(()) => {
                self.fog_volumes.clear();
                self.fog_volumes.extend_from_slice(volumes);
            }
            Err(error) => {
                self.faults
                    .insert(FaultKey::FogVolumes, format!("fog_volume3d: {error}"));
            }
        }
    }

    fn sync_mist(&mut self, gpu: &Gpu, positions: &[[f32; 3]]) {
        if self.mist_positions == positions {
            return;
        }
        match self.scene.update_mist(&gpu.device, positions) {
            Ok(()) => {
                self.mist_positions.clear();
                self.mist_positions.extend_from_slice(positions);
            }
            Err(error) => {
                self.faults
                    .insert(FaultKey::Mist, format!("mist3d: {error}"));
            }
        }
    }

    fn detach_reflector_materials(
        scene: &mut sgl_3d::Scene,
        gpu: &Gpu,
        id: PlanarReflectorId,
        materials: &[MaterialId],
    ) {
        for &mat_id in materials {
            if let Ok(mut mat) = scene.material(mat_id)
                && mat.planar_reflector == Some(id)
            {
                mat.planar_reflector = None;
                let _ = scene.set_material(&gpu.queue, mat_id, mat);
            }
        }
    }

    fn sync_planar_reflectors(&mut self, gpu: &Gpu, reflectors: &[PlanarReflector3d]) {
        let mut stale = Vec::new();
        for (&entity, _) in &self.planar_reflectors {
            if !reflectors.iter().any(|r| r.entity == entity) {
                stale.push(entity);
            }
        }
        for entity in stale {
            if let Some(entry) = self.planar_reflectors.remove(&entity) {
                Self::detach_reflector_materials(&mut self.scene, gpu, entry.id, &entry.materials);
                let _ = self.scene.remove_planar_reflector(entry.id);
            }
        }
        for item in reflectors {
            let id = match self.planar_reflectors.entry(item.entity) {
                Entry::Occupied(entry) => {
                    let id = entry.get().id;
                    if self
                        .scene
                        .planar_reflector(id)
                        .is_ok_and(|current| current != item.reflector)
                        && let Err(error) = self.scene.set_planar_reflector(id, item.reflector)
                    {
                        self.faults.insert(
                            FaultKey::PlanarReflector(item.entity),
                            format!("entity {} planar_reflector3d: {error}", item.entity),
                        );
                    }
                    id
                }
                Entry::Vacant(entry) => match self.scene.add_planar_reflector(item.reflector) {
                    Ok(id) => {
                        entry.insert(PlanarReflectorEntry {
                            id,
                            materials: Vec::new(),
                        });
                        id
                    }
                    Err(error) => {
                        self.faults.insert(
                            FaultKey::PlanarReflector(item.entity),
                            format!("entity {} planar_reflector3d: {error}", item.entity),
                        );
                        continue;
                    }
                },
            };
            let desired_materials: Vec<MaterialId> = self
                .instances
                .get(&item.entity)
                .map(|placed| placed.materials.clone())
                .unwrap_or_default();
            let entry = self
                .planar_reflectors
                .get_mut(&item.entity)
                .expect("reflector entry");
            if entry.materials != desired_materials {
                Self::detach_reflector_materials(&mut self.scene, gpu, id, &entry.materials);
                let mut bound = Vec::new();
                for mat_id in desired_materials {
                    if let Ok(mut mat) = self.scene.material(mat_id) {
                        // Planar reflectors apply only to opaque and masked materials.
                        if matches!(
                            mat.alpha,
                            sgl_3d::AlphaMode::Opaque | sgl_3d::AlphaMode::Mask { .. }
                        ) && mat.transmission == 0.0
                        {
                            mat.planar_reflector = Some(id);
                            if self.scene.set_material(&gpu.queue, mat_id, mat).is_ok() {
                                bound.push(mat_id);
                            }
                        }
                    }
                }
                entry.materials = bound;
            }
        }
    }

    fn sync_reflection_probes(&mut self, gpu: &Gpu, probes: &[ReflectionProbe3d]) {
        let mut stale = Vec::new();
        for (&entity, entry) in &self.reflection_probes {
            match probes.iter().find(|p| p.entity == entity) {
                Some(current) if current.probe.face_size == entry.face_size => {}
                _ => stale.push(entity),
            }
        }
        for entity in stale {
            if let Some(entry) = self.reflection_probes.remove(&entity) {
                let _ = self
                    .scene
                    .remove_live_specular_probe(&gpu.device, &gpu.queue, entry.id);
            }
        }
        for item in probes {
            match self.reflection_probes.entry(item.entity) {
                Entry::Occupied(mut entry) => {
                    let state = entry.get_mut();
                    state.refresh = item.refresh;
                    if let Err(error) = self
                        .scene
                        .set_live_specular_probe(&gpu.queue, state.id, item.probe)
                    {
                        self.faults.insert(
                            FaultKey::ReflectionProbe(item.entity),
                            format!("entity {} reflection_probe3d: {error}", item.entity),
                        );
                    }
                }
                Entry::Vacant(entry) => {
                    match self
                        .scene
                        .add_live_specular_probe(&gpu.device, &gpu.queue, item.probe)
                    {
                        Ok(id) => {
                            entry.insert(LiveProbeEntry {
                                id,
                                face_size: item.probe.face_size,
                                refresh: item.refresh,
                                published: false,
                            });
                        }
                        Err(error) => {
                            self.faults.insert(
                                FaultKey::ReflectionProbe(item.entity),
                                format!("entity {} reflection_probe3d: {error}", item.entity),
                            );
                        }
                    }
                }
            }
        }
    }

    fn sync_lights(&mut self, gpu: &Gpu, lights: &[(u64, Light)]) {
        self.lights.retain(|entity, id| {
            if lights.iter().any(|(current, _)| current == entity) {
                return true;
            }
            self.scene.remove_light(*id).expect("live light");
            false
        });
        for &(entity, light) in lights {
            let result = match self.lights.entry(entity) {
                Entry::Occupied(entry) => {
                    let id = *entry.get();
                    if self.scene.light(id).is_ok_and(|current| *current == light) {
                        continue;
                    }
                    self.scene.set_light(&gpu.queue, id, light)
                }
                Entry::Vacant(entry) => {
                    self.scene
                        .add_light(&gpu.device, &gpu.queue, light)
                        .map(|id| {
                            entry.insert(id);
                        })
                }
            };
            if let Err(error) = result {
                self.faults.insert(
                    FaultKey::Entity(entity),
                    format!("entity {entity} light3d: {error}"),
                );
            }
        }
    }

    fn place(
        &mut self,
        gpu: &Gpu,
        item: &MeshInstance3d,
        has_reflector: bool,
        suns: &mut Vec<sgl_3d::DirectionalLight>,
    ) -> Result<Option<(InstanceId, Vec<InstanceId>)>, sgl_3d::SceneError> {
        let mut parts = None;
        let mut deforms = false;
        let (model, materials) = match &item.mesh {
            Mesh3d::Model(path) => {
                let Some(model) = self.models.get(path) else {
                    return Ok(None);
                };
                parts = self.models.parts(path);
                deforms = self.models.deforms(path);
                (model, self.models.materials(path).to_vec())
            }
            Mesh3d::Box(color) => {
                let (model, mat) = self.primitive(
                    gpu,
                    primitive::Shape::Box,
                    *color,
                    has_reflector.then_some(item.entity),
                )?;
                (model, vec![mat])
            }
            Mesh3d::Sphere(color) => {
                let (model, mat) = self.primitive(
                    gpu,
                    primitive::Shape::Sphere,
                    *color,
                    has_reflector.then_some(item.entity),
                )?;
                (model, vec![mat])
            }
        };
        let state = InstanceState {
            pose: item.world,
            visible: true,
            capture_visible: item.casts_shadow,
            ..InstanceState::new(model)
        };
        // If mobility changed, recreate the instance so SGL switches Static/Moving cleanly.
        if self
            .instances
            .get(&item.entity)
            .is_some_and(|placed| placed.mobility != item.mobility)
            && let Some(mut old) = self.instances.remove(&item.entity)
        {
            for id in std::iter::once(old.id).chain(old.extras.drain(..)) {
                self.scene.remove_instance(id)?;
            }
            for light in old.lights.drain(..) {
                self.scene.remove_light(light)?;
            }
        }
        let id = match self.instances.entry(item.entity) {
            Entry::Occupied(mut entry) => {
                let placed = entry.get_mut();
                if self.scene.instance(placed.id)? != &state {
                    self.scene.set_instance(&gpu.queue, placed.id, state)?;
                }
                placed.materials = materials;
                placed.visible_this_frame = true;
                placed.id
            }
            Entry::Vacant(entry) => {
                let id = self
                    .scene
                    .add_instance(&gpu.device, &gpu.queue, state, item.mobility)?;
                entry.insert(Placed {
                    id,
                    mobility: item.mobility,
                    materials,
                    extras: Vec::new(),
                    lights: Vec::new(),
                    material_override: None,
                    visible_this_frame: true,
                });
                id
            }
        };
        let placed = self.instances.get_mut(&item.entity).expect("just placed");
        let desired_override = item
            .material_override
            .map(|ov| sgl_3d::MaterialOverride {
                tint: ov.tint,
                alpha: ov.alpha.clamp(0.0, 1.0),
                emissive: ov.emissive,
            })
            .filter(|ov| !ov.is_identity());
        let override_changed = placed.material_override != desired_override;
        if override_changed {
            self.scene.set_instance_material_override(
                &gpu.device,
                &gpu.queue,
                id,
                desired_override,
            )?;
        }
        let parts = parts.unwrap_or_default();
        let wanted = parts.instanced.iter().flat_map(|(model, transforms)| {
            transforms.iter().map(|transform| InstanceState {
                pose: item.world * *transform,
                visible: true,
                capture_visible: item.casts_shadow,
                ..InstanceState::new(*model)
            })
        });
        let mut kept = 0;
        for state in wanted {
            match placed.extras.get(kept) {
                Some(&extra) => {
                    if self.scene.instance(extra)? != &state {
                        self.scene.set_instance(&gpu.queue, extra, state)?;
                    }
                    if override_changed {
                        self.scene.set_instance_material_override(
                            &gpu.device,
                            &gpu.queue,
                            extra,
                            desired_override,
                        )?;
                    }
                }
                None => {
                    let extra =
                        self.scene
                            .add_instance(&gpu.device, &gpu.queue, state, item.mobility)?;
                    placed.extras.push(extra);
                    if desired_override.is_some() {
                        self.scene.set_instance_material_override(
                            &gpu.device,
                            &gpu.queue,
                            extra,
                            desired_override,
                        )?;
                    }
                }
            }
            kept += 1;
        }
        for extra in placed.extras.drain(kept..) {
            self.scene.remove_instance(extra)?;
        }
        placed.material_override = desired_override;
        let mut lit = 0;
        for (light, transform) in &parts.lights {
            match light.place(item.world * *transform) {
                sgl_3d::asset::PlacedLight::Directional(sun) => suns.push(sun),
                sgl_3d::asset::PlacedLight::Local(light) => {
                    match placed.lights.get(lit) {
                        Some(&id) => {
                            if self.scene.light(id)? != &light {
                                self.scene.set_light(&gpu.queue, id, light)?;
                            }
                        }
                        None => placed.lights.push(self.scene.add_light(
                            &gpu.device,
                            &gpu.queue,
                            light,
                        )?),
                    }
                    lit += 1;
                }
            }
        }
        for light in placed.lights.drain(lit..) {
            self.scene.remove_light(light)?;
        }
        if let Some(deformation) = item.deformation.as_ref().filter(|_| deforms) {
            self.scene.set_instance_deformation(
                &gpu.queue,
                id,
                &deformation.joints,
                &deformation.morph_weights,
            )?;
        }
        Ok(Some((id, placed.extras.clone())))
    }

    fn primitive(
        &mut self,
        gpu: &Gpu,
        shape: primitive::Shape,
        color: [f32; 4],
        owner: Option<u64>,
    ) -> Result<(ModelId, MaterialId), sgl_3d::SceneError> {
        let primitive = match self
            .primitives
            .entry((shape, color.map(f32::to_bits), owner))
        {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let (model, material) = primitive::upload(gpu, &mut self.scene, shape, color)?;
                entry.insert(Primitive {
                    model,
                    material,
                    used_this_frame: true,
                })
            }
        };
        primitive.used_this_frame = true;
        Ok((primitive.model, primitive.material))
    }

    pub(crate) fn output(&self) -> Option<&wgpu::TextureView> {
        self.output.as_ref()
    }

    pub(crate) fn copy_to_canvas(&self, gpu: &Gpu, canvas: &wgpu::TextureView) {
        if let Some(output) = &self.output {
            let blitter = self.capture_blitter.get_or_init(|| {
                wgpu::util::TextureBlitterBuilder::new(&gpu.device, SCENE_FORMAT)
                    .sample_type(wgpu::FilterMode::Linear)
                    .build()
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            blitter.copy(&gpu.device, &mut encoder, output, canvas);
            gpu.queue.submit([encoder.finish()]);
        }
    }

    /// Draw the world and HUD into a single image for presentation and capture.
    pub(crate) fn render(
        &mut self,
        gpu: &Gpu,
        canvas: &wgpu::TextureView,
        presentation: (u32, u32),
        device_scale: f32,
        list: &mut DrawList,
        textures: &Assets<Texture>,
    ) -> bool {
        let Some(input) = self.input else {
            self.output = None;
            return false;
        };
        let logical = (canvas.texture().width(), canvas.texture().height());
        let size = Self::output_size(self.resolution, presentation, logical);
        if size == logical {
            self.output = None;
        } else if self
            .output
            .as_ref()
            .is_none_or(|view| (view.texture().width(), view.texture().height()) != size)
        {
            self.output = Some(
                gpu.device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("3D presentation image"),
                        size: wgpu::Extent3d {
                            width: size.0,
                            height: size.1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: SCENE_FORMAT,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                    .create_view(&Default::default()),
            );
        }
        let target = self.output.as_ref().unwrap_or(canvas);
        let scale = if device_scale.is_finite() && device_scale > 0.0 {
            device_scale
        } else {
            1.0
        };
        self.view
            .resize(&gpu.device, [size.0, size.1], scale, &self.settings);
        list.sort();
        for sprite in &list.screen {
            if !self.hud.has_texture(sprite.texture)
                && let Some(pixels) = textures.get(sprite.texture)
            {
                let _ = self
                    .hud
                    .upload(&gpu.device, &gpu.queue, sprite.texture, pixels);
            }
        }
        let screen = Camera::screen_view_proj(logical.0, logical.1);
        self.hud.prepare(
            &gpu.device,
            &gpu.queue,
            list,
            screen,
            Default::default(),
            screen,
            size,
            size.0 as f32 / logical.0 as f32,
        );
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        self.renderer.render(
            &gpu.device,
            &gpu.queue,
            &mut encoder,
            &mut self.scene,
            &mut [sgl_3d::ViewFrame {
                view: &mut self.view,
                input: &input,
                settings: &self.settings,
                output: ViewOutput::Texture(target),
                timing: None,
            }],
        );
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Mycelium screen HUD over 3D"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.hud.draw_screen(&mut pass);
        }
        gpu.queue.submit([encoder.finish()]);
        self.renderer.finish_frame(&mut self.scene);

        // Advance one live specular probe refresh between frames if any need updating.
        if let Some((&entity, entry)) = self
            .reflection_probes
            .iter_mut()
            .find(|(_, entry)| !entry.published || entry.refresh != ReflectionProbeRefresh::Once)
        {
            let pace = match entry.refresh {
                ReflectionProbeRefresh::Once | ReflectionProbeRefresh::Always => {
                    ProbeRefreshPace::Whole
                }
                ReflectionProbeRefresh::FacePerFrame => ProbeRefreshPace::FacePerCall,
            };
            match self.renderer.refresh_specular_probe(
                &gpu.device,
                &gpu.queue,
                &mut self.scene,
                &mut self.view,
                &input,
                &self.settings,
                None,
                entry.id,
                pace,
            ) {
                Ok(ProbeRefresh::Published) => entry.published = true,
                Ok(ProbeRefresh::InFlight | ProbeRefresh::Waiting) => {}
                Err(error) => {
                    self.reports
                        .push(format!("entity {entity} reflection_probe3d: {error}"));
                }
            }
        }
        true
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::{Drawable, Frame, Vec2, present3d, scene::Scene};
    use sgl_2d::canvas::Renderer;
    use sgl_3d::glam::Quat;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn pointer_ray_hits_the_ground_under_a_rotated_camera() {
        let camera = Camera3d {
            world: Mat4::from_rotation_translation(
                Quat::from_rotation_x(-FRAC_PI_2),
                Vec3::new(5., 10., 3.),
            ),
            fov_y: FRAC_PI_2,
            near: 0.1,
            ..Default::default()
        };
        // Looking straight down from 10 metres, a 90° vertical view spans
        // 20 metres over 100 pixels. Right ten pixels and up ten moves by
        // two metres east and two north.
        let (origin, direction) = camera.ray(crate::Vec2::new(110., 40.), (200, 100)).unwrap();
        let hit = origin - direction * (origin.y / direction.y);
        assert!(hit.distance(Vec3::new(7., 0., 1.)) < 0.0001);
        assert!((direction.length() - 1.).abs() < 0.0001);
    }

    #[test]
    fn orthographic_pointer_ray_is_parallel_to_camera_forward() {
        let camera = Camera3d {
            world: Mat4::from_translation(Vec3::new(0., 0., 10.)),
            projection: Projection3d::Orthographic,
            ortho_height: 10.,
            near: 0.1,
            far: 100.,
            ..Default::default()
        };
        let (origin, direction) = camera.ray(Vec2::new(150., 25.), (200, 100)).unwrap();
        assert!((direction - Vec3::NEG_Z).length() < 0.0001);
        assert!((origin.x - 5.0).abs() < 0.001, "origin={origin:?}");
        assert!((origin.y - 2.5).abs() < 0.001, "origin={origin:?}");
    }

    #[test]
    fn changing_resolution_resizes_geometry_and_keeps_the_composed_capture_in_canvas_units() {
        let gpu = present3d::headless().expect("3D integration requires a GPU");
        let renderer = Renderer::headless(&gpu, 200, 40, [0.; 3], LightingSpace::Gamma);
        let mut scene = Scene::new(&gpu, renderer);
        let mut frame = Frame::new((200, 40));
        frame.scene3d.camera = Some(Camera3d {
            world: Mat4::IDENTITY,
            fov_y: 1.,
            near: 0.1,
            ..Default::default()
        });
        frame.scene3d.meshes.push(MeshInstance3d::new(
            1,
            Mesh3d::Box([1., 0., 0., 1.]),
            Mat4::from_translation(Vec3::new(0., 0., -3.)),
        ));
        frame.push_screen(
            0.,
            Drawable::rect(Vec2::new(182., 30.), Vec2::new(6., 6.), [0., 1., 0., 1.]),
        );
        for (resolution, window, geometry) in [
            (Resolution3d::Hd, (2400, 700), [1280, 256]),
            (Resolution3d::FullHd, (2400, 700), [1920, 384]),
            (Resolution3d::Native, (2400, 700), [2400, 480]),
            (Resolution3d::ThreeQuarter, (2400, 700), [1800, 360]),
            (Resolution3d::Half, (2400, 700), [1200, 240]),
            (Resolution3d::Native, (600, 800), [600, 120]),
            (Resolution3d::Canvas, (600, 800), [200, 40]),
        ] {
            frame.scene3d.resolution = resolution;
            scene.presentation = window;
            scene.prepare(&gpu, &frame);
            scene.render_offscreen(&gpu);
            let view = &scene.loaded_world3d().unwrap().view;
            assert_eq!(view.render_size(), geometry, "{resolution:?} in {window:?}");
            let screenshot = scene.capture(&gpu).unwrap();
            assert_eq!((screenshot.width, screenshot.height), (200, 40));
            assert_eq!(screenshot.pixel(182, 30), Some([0, 255, 0, 255]));
            let [r, g, b, _] = screenshot.pixel(100, 20).unwrap();
            assert!(
                r > 30 && g < r / 2 && b < r / 2,
                "missing box at {resolution:?}"
            );
        }
    }

    #[test]
    fn device_negotiation_and_scene_ray_data_enable_fsr_and_ray_features() {
        let gpu = present3d::headless().expect("3D integration requires a GPU");
        let renderer = Renderer::headless(&gpu, 160, 90, [0.; 3], LightingSpace::Gamma);
        let mut scene = Scene::new(&gpu, renderer);
        let mut frame = Frame::new((160, 90));
        frame.scene3d.camera = Some(Camera3d {
            world: Mat4::from_translation(Vec3::new(0., 0., 4.)),
            ..Default::default()
        });
        frame.scene3d.meshes.push(MeshInstance3d::new(
            1,
            Mesh3d::Box([1., 1., 1., 1.]),
            Mat4::IDENTITY,
        ));
        frame.scene3d.settings.preset = RenderPreset::High;
        frame.scene3d.settings.antialiasing = Antialiasing::Fsr3;
        frame.scene3d.settings.fsr_quality = FsrQuality::Quality;
        scene.prepare(&gpu, &frame);
        scene.render_offscreen(&gpu);
        let world = scene.loaded_world3d().unwrap();
        assert_eq!(world.scene.ray_data(), sgl_3d::RayData::Enabled);
        // On adapters supporting FSR features, FSR3 runs without falling back to TAA.
        let aa = world.view.antialiasing_in_effect(&world.settings);
        assert!(
            matches!(aa, Antialiasing::Fsr3 | Antialiasing::Taa),
            "unexpected effective AA: {aa:?}"
        );
    }

    #[test]
    fn hidpi_3d_presentation_rasterizes_crisp_hud_text() {
        let gpu = present3d::headless().expect("3D integration requires a GPU");
        let renderer = Renderer::headless(&gpu, 200, 100, [0.; 3], LightingSpace::Gamma);
        let mut scene = Scene::new(&gpu, renderer);
        let mut frame = Frame::new((200, 100));
        frame.scene3d.camera = Some(Camera3d {
            world: Mat4::from_translation(Vec3::new(0., 0., 4.)),
            ..Default::default()
        });
        frame.scene3d.resolution = Resolution3d::Native;
        frame.push_screen(
            0.,
            Drawable::text("HI", Vec2::new(10., 10.), 24., [1.0, 1.0, 1.0, 1.0]),
        );
        // Simulate a 2x HiDPI window (400x200 physical pixels for a 200x100 logical canvas).
        scene.presentation = (400, 200);
        scene.device_scale = 2.0;
        scene.prepare(&gpu, &frame);
        scene.render_offscreen(&gpu);
        let capture = scene.capture(&gpu).unwrap();
        let ink = (10..55)
            .flat_map(|x| (10..42).map(move |y| (x, y)))
            .filter(|&(x, y)| capture.pixel(x, y).unwrap()[0] > 180)
            .count();
        assert!(
            ink > 35,
            "expected crisp HiDPI HUD glyphs, got {ink} bright pixels"
        );
    }
}
