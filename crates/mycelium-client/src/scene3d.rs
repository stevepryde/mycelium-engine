//! The authored world as a retained SGL scene. The frame carries no GPU handles.

use std::collections::{HashMap, hash_map::Entry};

use sgl_2d::assets::{Assets, Texture};
use sgl_2d::canvas::blit::SCENE_FORMAT;
use sgl_2d::canvas::sprite::SpritePass;
use sgl_2d::canvas::{Camera, DrawList, Gpu, LightingSpace, srgb_to_linear};
use sgl_3d::glam::{Mat4, Vec3};
use sgl_3d::settings::{Antialiasing, RenderPreset, SceneResolution, Settings};
use sgl_3d::{FrameInput, InstanceId, InstanceState, MaterialId, Mobility, ModelId, ViewOutput};

use crate::models3d::Models3d;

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

/// Opaque primitives one metre across with an sRGB base colour, or a game-relative GLB.
#[derive(Clone, Debug)]
pub enum Mesh3d {
    Box([f32; 4]),
    Sphere([f32; 4]),
    Model(String),
}

#[derive(Clone, Debug)]
pub struct MeshInstance3d {
    /// The stable Mycelium entity ID.
    pub entity: u64,
    pub mesh: Mesh3d,
    pub world: Mat4,
}

#[derive(Clone, Copy, Debug)]
pub struct Sun3d {
    /// World-space direction that the light shines.
    pub direction: Vec3,
    pub color: [f32; 3],
    pub illuminance: f32,
}

/// With a camera, the 3D world draws beneath the frame's screen-space items.
#[derive(Clone, Debug, Default)]
pub struct SceneFrame3d {
    pub camera: Option<Camera3d>,
    pub meshes: Vec<MeshInstance3d>,
    /// SGL draws the first two directional lights.
    pub lights: Vec<Sun3d>,
    pub background: [f32; 3],
}

impl SceneFrame3d {
    pub(crate) fn reset(&mut self) {
        self.camera = None;
        self.meshes.clear();
        self.lights.clear();
        self.background = [0.; 3];
    }

    fn view_input(&self, canvas: (u32, u32)) -> Option<FrameInput> {
        let camera = self.camera?;
        let view = camera.world.inverse();
        if !view.is_finite()
            || !(camera.fov_y > 0. && camera.fov_y < std::f32::consts::PI)
            || !camera.near.is_finite()
            || camera.near <= 0.
        {
            return None;
        }
        let mut input = FrameInput::new(sgl_3d::Camera {
            view,
            eye: camera.world.transform_point3(Vec3::ZERO),
            projection: sgl_3d::perspective(
                camera.fov_y,
                canvas.0 as f32 / canvas.1 as f32,
                camera.near,
            ),
        });
        input.backdrop = sgl_3d::Backdrop::Color(self.background.map(srgb_to_linear));
        input.hemisphere_light = sgl_3d::HemisphereLight {
            sky_color: [1., 1., 1.],
            ground_color: [0.45, 0.45, 0.45],
            intensity: 0.45,
        };
        for (slot, sun) in input.directional_lights.iter_mut().zip(&self.lights) {
            *slot = sun
                .direction
                .try_normalize()
                .map(|direction| sgl_3d::DirectionalLight {
                    direction,
                    color: sun.color.map(srgb_to_linear),
                    illuminance: sun.illuminance,
                    ..Default::default()
                });
        }
        Some(input)
    }
}

pub(crate) struct World3d {
    pub(crate) scene: sgl_3d::Scene,
    pub(crate) models: Models3d,
    pub(crate) reports: Vec<String>,
    faults: HashMap<Option<u64>, String>,
    renderer: sgl_3d::Renderer,
    view: sgl_3d::View,
    settings: Settings,
    hud: SpritePass,
    input: Option<FrameInput>,
    instances: HashMap<u64, Placed>,
    primitives: HashMap<(primitive::Shape, [u32; 4]), Primitive>,
}

struct Placed {
    id: InstanceId,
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
        Self {
            scene: sgl_3d::Scene::with_options(
                &gpu.device,
                &gpu.queue,
                sgl_3d::SceneOptions {
                    ray_data: sgl_3d::RayData::Disabled,
                },
            ),
            models: Models3d::default(),
            reports: Vec::new(),
            faults: HashMap::new(),
            renderer,
            view,
            settings,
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
        self.input = frame.view_input(canvas);
        let previous_faults = std::mem::take(&mut self.faults);
        if frame.camera.is_some() && self.input.is_none() {
            self.faults.insert(
                None,
                "active 3D camera needs an invertible world transform, a positive near plane \
                 and a vertical field of view between 0 and π"
                    .into(),
            );
        }
        for item in &frame.meshes {
            if let Err(error) = self.place(gpu, item) {
                self.faults.insert(
                    Some(item.entity),
                    format!("entity {} mesh3d: {error}", item.entity),
                );
            }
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
            self.scene
                .remove_instance(placed.id)
                .expect("live instance");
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

    fn place(&mut self, gpu: &Gpu, item: &MeshInstance3d) -> Result<(), sgl_3d::SceneError> {
        let model = match &item.mesh {
            Mesh3d::Model(path) => {
                let Some(model) = self.models.get(path) else {
                    return Ok(());
                };
                model
            }
            Mesh3d::Box(color) => self.primitive(gpu, primitive::Shape::Box, *color)?,
            Mesh3d::Sphere(color) => self.primitive(gpu, primitive::Shape::Sphere, *color)?,
        };
        let state = InstanceState {
            pose: item.world,
            ..InstanceState::new(model)
        };
        match self.instances.entry(item.entity) {
            Entry::Occupied(mut entry) => {
                let placed = entry.get_mut();
                if self.scene.instance(placed.id)? != &state {
                    self.scene.set_instance(&gpu.queue, placed.id, state)?;
                }
                placed.visible_this_frame = true;
            }
            Entry::Vacant(entry) => {
                let id =
                    self.scene
                        .add_instance(&gpu.device, &gpu.queue, state, Mobility::Moving)?;
                entry.insert(Placed {
                    id,
                    visible_this_frame: true,
                });
            }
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

    /// Draw into the canvas that SGL2D also presents and reads back.
    pub(crate) fn render(
        &mut self,
        gpu: &Gpu,
        target: &wgpu::TextureView,
        list: &mut DrawList,
        textures: &Assets<Texture>,
    ) -> bool {
        let Some(input) = self.input.as_ref() else {
            return false;
        };
        let size = (target.texture().width(), target.texture().height());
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
        let screen = Camera::screen_view_proj(size.0, size.1);
        self.hud.prepare(
            &gpu.device,
            &gpu.queue,
            list,
            screen,
            Default::default(),
            screen,
            size,
            1.,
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
