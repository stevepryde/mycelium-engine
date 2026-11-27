//! The authored world as a retained SGL scene. The frame carries no GPU handles.

use std::cell::OnceCell;
use std::collections::{HashMap, hash_map::Entry};

use sgl_2d::assets::{Assets, Texture};
use sgl_2d::canvas::blit::SCENE_FORMAT;
use sgl_2d::canvas::sprite::SpritePass;
use sgl_2d::canvas::{Camera, DrawList, Gpu, LightingSpace, fit_fractional, srgb_to_linear};
use sgl_3d::glam::{Mat4, Vec3};
use sgl_3d::settings::{Antialiasing, Bloom, RenderPreset, SceneResolution, Settings};
use sgl_3d::{
    DirectionalShadow, Fog, FrameInput, HemisphereLight, InstanceId, InstanceState, LightId,
    MaterialId, Mobility, ModelId, ViewOutput,
};

pub use sgl_3d::{Light, LightShape};

pub use sgl_3d::settings::SmaaQuality;

use crate::models3d::Models3d;

mod particles;
mod primitive;

/// A right-handed perspective camera. Local forward is −Z, up is +Y.
#[derive(Clone, Copy, Debug)]
pub struct Camera3d {
    pub world: Mat4,
    /// Vertical field of view in radians.
    pub fov_y: f32,
    /// Positive near clipping distance in metres. The far plane is at infinity.
    pub near: f32,
}

impl Camera3d {
    fn render_camera(self, canvas: (u32, u32)) -> Option<sgl_3d::Camera> {
        let view = self.world.inverse();
        if !view.is_finite()
            || !(self.fov_y > 0. && self.fov_y < std::f32::consts::PI)
            || !self.near.is_finite()
            || self.near <= 0.
            || canvas.0 == 0
            || canvas.1 == 0
        {
            return None;
        }
        Some(sgl_3d::Camera {
            view,
            eye: self.world.transform_point3(Vec3::ZERO),
            projection: sgl_3d::perspective(
                self.fov_y,
                canvas.0 as f32 / canvas.1 as f32,
                self.near,
            ),
        })
    }

    /// A world-space ray through a point on the logical canvas, starting at
    /// the eye. The direction is unit length, including for a parented camera.
    pub fn ray(self, position: crate::Vec2, canvas: (u32, u32)) -> Option<(Vec3, Vec3)> {
        let camera = self.render_camera(canvas)?;
        // The near plane has depth 1 in SGL's reversed-Z projection.
        let near_clip = Vec3::new(
            2. * position.x / canvas.0 as f32 - 1.,
            1. - 2. * position.y / canvas.1 as f32,
            1.,
        );
        let near_eye = camera.projection.inverse().project_point3(near_clip);
        let direction = self.world.transform_vector3(near_eye).try_normalize()?;
        Some((camera.eye, direction))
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

#[derive(Clone, Copy, Debug)]
pub struct Sun3d {
    /// World-space direction that the light shines.
    pub direction: Vec3,
    pub color: [f32; 3],
    pub illuminance: f32,
    /// Maximum shadow depth in metres. Zero disables shadows.
    pub shadow_distance: f32,
}

/// Environment colors are sRGB. The renderer converts them to linear light.
#[derive(Clone, Copy, Debug)]
pub struct Environment3d {
    pub sky_color: [f32; 3],
    pub ground_color: [f32; 3],
    pub ambient: f32,
    pub fog_color: [f32; 3],
    pub fog_density: f32,
    pub bloom: f32,
}

/// Canvas uses authored pixels. Other modes fit the canvas aspect ratio to
/// the physical presentation area, with optional limits on scene resolution.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Resolution3d {
    #[default]
    Canvas,
    Hd,
    FullHd,
    Native,
}

/// With a camera, the 3D world draws beneath the frame's screen-space items.
#[derive(Clone, Debug, Default)]
pub struct SceneFrame3d {
    pub resolution: Resolution3d,
    /// SMAA quality for the 3D world. None disables antialiasing.
    pub smaa: Option<SmaaQuality>,
    /// Elapsed simulation time for this frame in seconds, used to advance
    /// client-side 3D VFX such as `particles3d`.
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
    pub background: [f32; 3],
}

impl SceneFrame3d {
    pub(crate) fn reset(&mut self) {
        self.resolution = Resolution3d::default();
        self.smaa = None;
        self.dt = 0.0;
        self.camera = None;
        self.meshes.clear();
        self.lights.clear();
        self.local_lights.clear();
        self.particles.clear();
        self.environment = None;
        self.background = [0.; 3];
    }

    fn view_input(&self, canvas: (u32, u32)) -> Option<FrameInput> {
        let mut input = FrameInput::new(self.camera?.render_camera(canvas)?);
        input.backdrop = sgl_3d::Backdrop::Color(self.background.map(srgb_to_linear));
        input.hemisphere_light = HemisphereLight {
            sky_color: [1., 1., 1.],
            ground_color: [0.45, 0.45, 0.45],
            intensity: 0.45,
        };
        if let Some(environment) = self.environment {
            input.hemisphere_light = HemisphereLight {
                sky_color: environment.sky_color.map(srgb_to_linear),
                ground_color: environment.ground_color.map(srgb_to_linear),
                intensity: environment.ambient,
            };
            input.atmosphere = environment.fog_density > 0.;
            input.fog = Fog {
                albedo: environment.fog_color.map(srgb_to_linear),
                density: environment.fog_density,
                ambient: 0.3,
                ..Default::default()
            };
            input.bloom.intensity = environment.bloom;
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
                        cascades: 2,
                    }),
                    ..Default::default()
                });
        }
        Some(input)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FaultKey {
    Camera,
    Particles,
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
    /// The composed image when its physical dimensions differ from the canvas.
    output: Option<wgpu::TextureView>,
    capture_blitter: OnceCell<wgpu::util::TextureBlitter>,
    hud: SpritePass,
    input: Option<FrameInput>,
    instances: HashMap<u64, Placed>,
    primitives: HashMap<(primitive::Shape, [u32; 4]), Primitive>,
}

struct Placed {
    id: InstanceId,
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

impl World3d {
    pub(crate) fn new(gpu: &Gpu, canvas: (u32, u32)) -> Self {
        let settings = Settings {
            preset: RenderPreset::Low,
            scene_resolution: SceneResolution::Full,
            antialiasing: Antialiasing::Off,
            ..Default::default()
        };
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
                ray_data: sgl_3d::RayData::Disabled,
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
        self.settings.scene_resolution = match frame.resolution {
            Resolution3d::Hd => SceneResolution::Hd,
            Resolution3d::FullHd => SceneResolution::FullHd,
            Resolution3d::Canvas | Resolution3d::Native => SceneResolution::Full,
        };
        self.settings.antialiasing = match frame.smaa {
            Some(quality) => {
                self.settings.smaa_quality = quality;
                Antialiasing::Smaa
            }
            None => Antialiasing::Off,
        };
        self.settings.bloom = if frame
            .environment
            .is_some_and(|environment| environment.bloom > 0.)
        {
            Bloom::On
        } else {
            Bloom::Off
        };
        self.input = frame.view_input(canvas);
        let previous_faults = std::mem::take(&mut self.faults);
        if frame.camera.is_some() && self.input.is_none() {
            self.faults.insert(
                FaultKey::Camera,
                "active 3D camera needs an invertible world transform, a positive near plane \
                 and a vertical field of view between 0 and π"
                    .into(),
            );
        }
        let mut suns = Vec::new();
        for item in &frame.meshes {
            if let Err(error) = self.place(gpu, item, &mut suns) {
                self.faults.insert(
                    FaultKey::Entity(item.entity),
                    format!("entity {} mesh3d: {error}", item.entity),
                );
            }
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
        self.sync_lights(gpu, &frame.local_lights);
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
        suns: &mut Vec<sgl_3d::DirectionalLight>,
    ) -> Result<(), sgl_3d::SceneError> {
        let mut parts = None;
        let mut deforms = false;
        let model = match &item.mesh {
            Mesh3d::Model(path) => {
                let Some(model) = self.models.get(path) else {
                    return Ok(());
                };
                parts = self.models.parts(path);
                deforms = self.models.deforms(path);
                model
            }
            Mesh3d::Box(color) => self.primitive(gpu, primitive::Shape::Box, *color)?,
            Mesh3d::Sphere(color) => self.primitive(gpu, primitive::Shape::Sphere, *color)?,
        };
        let state = InstanceState {
            pose: item.world,
            ..InstanceState::new(model)
        };
        let id = match self.instances.entry(item.entity) {
            Entry::Occupied(mut entry) => {
                let placed = entry.get_mut();
                if self.scene.instance(placed.id)? != &state {
                    self.scene.set_instance(&gpu.queue, placed.id, state)?;
                }
                placed.visible_this_frame = true;
                placed.id
            }
            Entry::Vacant(entry) => {
                let id =
                    self.scene
                        .add_instance(&gpu.device, &gpu.queue, state, Mobility::Moving)?;
                entry.insert(Placed {
                    id,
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
                    let extra = self.scene.add_instance(
                        &gpu.device,
                        &gpu.queue,
                        state,
                        Mobility::Moving,
                    )?;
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
        Ok(())
    }

    fn primitive(
        &mut self,
        gpu: &Gpu,
        shape: primitive::Shape,
        color: [f32; 4],
    ) -> Result<ModelId, sgl_3d::SceneError> {
        let primitive = match self.primitives.entry((shape, color.map(f32::to_bits))) {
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
        Ok(primitive.model)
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
        list: &mut DrawList,
        textures: &Assets<Texture>,
    ) -> bool {
        let Some(input) = self.input.as_ref() else {
            self.output = None;
            return false;
        };
        let logical = (canvas.texture().width(), canvas.texture().height());
        let size = match self.resolution {
            Resolution3d::Canvas => logical,
            _ => {
                let rect = fit_fractional(presentation.0, presentation.1, logical.0, logical.1);
                (
                    rect.width.round().max(1.) as u32,
                    rect.height.round().max(1.) as u32,
                )
            }
        };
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
        self.view
            .resize(&gpu.device, [size.0, size.1], 1., &self.settings);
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
                input,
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
    fn changing_resolution_resizes_geometry_and_keeps_the_composed_capture_in_canvas_units() {
        let gpu = present3d::headless().expect("3D integration requires a GPU");
        let renderer = Renderer::headless(&gpu, 200, 40, [0.; 3], LightingSpace::Gamma);
        let mut scene = Scene::new(&gpu, renderer);
        let mut frame = Frame::new((200, 40));
        frame.scene3d.camera = Some(Camera3d {
            world: Mat4::IDENTITY,
            fov_y: 1.,
            near: 0.1,
        });
        frame.scene3d.meshes.push(MeshInstance3d {
            entity: 1,
            mesh: Mesh3d::Box([1., 0., 0., 1.]),
            world: Mat4::from_translation(Vec3::new(0., 0., -3.)),
            deformation: None,
            material_override: None,
        });
        frame.push_screen(
            0.,
            Drawable::rect(Vec2::new(182., 30.), Vec2::new(6., 6.), [0., 1., 0., 1.]),
        );
        for (resolution, window, geometry) in [
            (Resolution3d::Hd, (2400, 700), [1280, 256]),
            (Resolution3d::FullHd, (2400, 700), [1920, 384]),
            (Resolution3d::Native, (2400, 700), [2400, 480]),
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
}
