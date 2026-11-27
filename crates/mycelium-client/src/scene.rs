//! Turns a [`Frame`] into an sgl-2d draw list, renders it, and reads it back.

use std::path::PathBuf;

use sgl_2d::assets::{Assets, Handle, Texture};
#[cfg(not(feature = "render-3d"))]
use sgl_2d::canvas::Context;
use sgl_2d::canvas::text::{TextChannel, TextRenderer, TextStyle};
use sgl_2d::canvas::{
    Camera, DrawList, Gpu, LightFrame, Overlay, Rect as SglRect, Renderer, Shape, SpriteInstance,
};
use sgl_core::math::Vec2;

use crate::Error;
use crate::draw::{Align, Drawable, Frame, Space};

/// The bundled font: IBM Plex Sans Regular, SIL Open Font License 1.1
/// (`assets/fonts/OFL.txt`).
const FONT: &[u8] = include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf");

/// A texture created with [`Ctx::load_texture`](crate::Ctx::load_texture).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureId(Handle<Texture>);

/// A rendered frame read back from the canvas render target: tightly packed
/// RGBA8 rows, top row first, sRGB-encoded, opaque. Its size is the logical
/// canvas, whatever the window size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Capture {
    /// The pixel at `(x, y)`, or `None` outside the capture.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = ((y * self.width + x) * 4) as usize;
        self.rgba[i..i + 4].try_into().ok()
    }

    /// The capture encoded as PNG bytes.
    pub fn to_png(&self) -> Result<Vec<u8>, Error> {
        use image::ImageEncoder;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(
                &self.rgba,
                self.width,
                self.height,
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| Error::Image(e.to_string()))?;
        Ok(png)
    }
}

/// The renderer and everything it draws with.
pub(crate) struct Scene {
    renderer: Renderer,
    #[cfg(feature = "render-3d")]
    world3d: Option<Box<crate::scene3d::World3d>>,
    #[cfg(feature = "render-3d")]
    pub(crate) presentation: (u32, u32),
    #[cfg(feature = "render-3d")]
    pub(crate) device_scale: f32,
    textures: Assets<Texture>,
    text: TextRenderer,
    white: Handle<Texture>,
    list: DrawList,
    camera: Camera,
    canvas: (u32, u32),
    loaded: usize,
}

impl Scene {
    pub(crate) fn new(gpu: &Gpu, mut renderer: Renderer) -> Self {
        let mut textures = Assets::new();
        let white = renderer.white_texture(gpu, &mut textures);
        let canvas = renderer.target_size();
        Self {
            renderer,
            #[cfg(feature = "render-3d")]
            world3d: None,
            #[cfg(feature = "render-3d")]
            presentation: canvas,
            #[cfg(feature = "render-3d")]
            device_scale: 1.0,
            textures,
            text: TextRenderer::new(FONT).expect("the bundled font parses"),
            white,
            list: DrawList::new(),
            camera: Camera::new(canvas.0, canvas.1),
            canvas,
            loaded: 0,
        }
    }

    /// Decode image bytes (PNG) and upload them as a new texture.
    pub(crate) fn load_texture(&mut self, gpu: &Gpu, bytes: &[u8]) -> Result<TextureId, Error> {
        let path = PathBuf::from(format!("mycelium://texture/{}", self.loaded));
        let texture = Texture::decode(&path, bytes).map_err(|e| Error::Image(e.to_string()))?;
        let handle = self.textures.insert(path, texture);
        let pixels = self
            .textures
            .get(handle)
            .expect("this cache issued the handle");
        self.renderer
            .upload_texture(gpu, handle, pixels)
            .map_err(|e| Error::Gpu(e.to_string()))?;
        self.loaded += 1;
        Ok(TextureId(handle))
    }

    /// A texture's size in pixels.
    pub(crate) fn texture_size(&self, id: TextureId) -> Option<(u32, u32)> {
        self.textures.get(id.0).map(|t| (t.width, t.height))
    }

    pub(crate) fn canvas(&self) -> (u32, u32) {
        self.canvas
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn world3d(&mut self, gpu: &Gpu) -> &mut crate::scene3d::World3d {
        self.world3d
            .get_or_insert_with(|| Box::new(crate::scene3d::World3d::new(gpu, self.canvas)))
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn loaded_world3d(&mut self) -> Option<&mut crate::scene3d::World3d> {
        self.world3d.as_deref_mut()
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn model_updates(&mut self, gpu: &Gpu) -> Vec<(String, Result<(), String>)> {
        let Some(world) = self.world3d.as_mut() else {
            return Vec::new();
        };
        world.models.poll(&mut world.scene, &gpu.device, &gpu.queue)
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn presentation_view(&self) -> &wgpu::TextureView {
        self.world3d
            .as_ref()
            .and_then(|world| world.output())
            .unwrap_or_else(|| self.renderer.scene_view())
    }

    #[cfg(feature = "render-3d")]
    pub(crate) fn frame_rate_limit(&self) -> Option<u32> {
        self.world3d
            .as_ref()
            .and_then(|world| world.frame_rate.limit())
    }

    /// Translate `frame` into the draw list and upload any glyph pages it
    /// needed.
    pub(crate) fn prepare(&mut self, gpu: &Gpu, frame: &Frame) {
        let mut camera = Camera::new(self.canvas.0, self.canvas.1);
        camera.center = frame.camera.center;
        camera.zoom = frame.camera.zoom;
        self.camera = camera;
        self.list.clear();
        #[cfg(feature = "render-3d")]
        {
            if self.world3d.is_some() || frame.scene3d.camera.is_some() {
                let size = self.canvas;
                self.world3d(gpu).prepare(gpu, size, &frame.scene3d);
            }
            let hud_scale = if frame.scene3d.camera.is_some() {
                let output = crate::scene3d::World3d::output_size(
                    frame.scene3d.resolution,
                    self.presentation,
                    self.canvas,
                );
                (output.0 as f32 / self.canvas.0.max(1) as f32).clamp(1.0, 4.0)
            } else {
                1.0
            };
            self.text.set_pixel_scale(hud_scale);
        }
        for item in &frame.items {
            #[cfg(feature = "render-3d")]
            if frame.scene3d.camera.is_some() && item.space == Space::World {
                continue;
            }
            let (out, channel) = match item.space {
                Space::World => (&mut self.list.world, TextChannel::World),
                Space::Screen => (&mut self.list.screen, TextChannel::Screen),
            };
            let z = item.z;
            match &item.drawable {
                Drawable::Sprite {
                    texture,
                    position,
                    rotation,
                    scale,
                    tint,
                    src,
                } => out.push(SpriteInstance {
                    src: src.map(|r| SglRect::new(r.x, r.y, r.width, r.height)),
                    rot: *rotation,
                    scale: *scale,
                    color: *tint,
                    z,
                    ..SpriteInstance::new(texture.0, *position)
                }),
                Drawable::Rect {
                    center,
                    size,
                    rotation,
                    color,
                } => out.push(SpriteInstance {
                    rot: *rotation,
                    scale: *size,
                    color: *color,
                    z,
                    ..SpriteInstance::new(self.white, *center)
                }),
                Drawable::Circle {
                    center,
                    radius,
                    color,
                } => out.push(SpriteInstance {
                    scale: Vec2::splat(radius * 2.0),
                    color: *color,
                    z,
                    shape: Some(Shape {
                        radius: *radius,
                        ..Shape::default()
                    }),
                    ..SpriteInstance::new(self.white, *center)
                }),
                Drawable::Line {
                    from,
                    to,
                    width,
                    color,
                } => Overlay {
                    color: *color,
                    z,
                    ..Overlay::new(self.white)
                }
                .line(out, *from, *to, *width),
                Drawable::Text {
                    text,
                    position,
                    size,
                    color,
                    align,
                } => {
                    let width = match align {
                        Align::Left => 0.0,
                        Align::Center => self.text.measure(text, *size).x * 0.5,
                        Align::Right => self.text.measure(text, *size).x,
                    };
                    self.text.draw(
                        text,
                        *position - Vec2::new(width, 0.0),
                        &TextStyle::new(*size, *color),
                        z,
                        channel,
                    );
                }
            }
        }
        for page in self.text.end_frame(&mut self.textures, &mut self.list) {
            let Some(pixels) = self.textures.get(page) else {
                continue;
            };
            // A glyph page the device refuses leaves only its glyphs undrawn.
            let _ = self.renderer.upload_texture(gpu, page, pixels);
            #[cfg(feature = "render-3d")]
            if let Some(world) = &mut self.world3d {
                world.update_glyph_page(gpu, page, pixels);
            }
        }
    }

    /// Render the prepared list into the canvas target and, when the window
    /// has a swapchain frame, letterbox it into the window.
    #[cfg(not(feature = "render-3d"))]
    pub(crate) fn render_window(
        &mut self,
        context: &Context,
        surface: Option<&sgl_2d::canvas::Frame>,
    ) {
        self.renderer.render_lit(
            context,
            surface,
            &mut self.list,
            &self.camera,
            &LightFrame::default(),
        );
    }

    /// Render the prepared list into the canvas target only.
    pub(crate) fn render_offscreen(&mut self, gpu: &Gpu) {
        #[cfg(feature = "render-3d")]
        if let Some(world) = &mut self.world3d
            && world.render(
                gpu,
                self.renderer.scene_view(),
                self.presentation,
                self.device_scale,
                &mut self.list,
                &self.textures,
            )
        {
            return;
        }
        self.renderer
            .render_scene(gpu, &mut self.list, &self.camera, &LightFrame::default());
    }

    /// Read the most recently rendered canvas back.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn capture(&self, gpu: &Gpu) -> Result<Capture, Error> {
        #[cfg(feature = "render-3d")]
        if let Some(world) = &self.world3d {
            world.copy_to_canvas(gpu, self.renderer.scene_view());
        }
        let (width, height) = self.canvas;
        let rgba = self
            .renderer
            .read_scene(gpu)
            .map_err(|e| Error::Image(e.to_string()))?;
        Ok(Capture {
            width,
            height,
            rgba,
        })
    }

    /// Read the most recently rendered canvas back without blocking: the
    /// browser maps the copy once control returns to it.
    #[cfg(target_arch = "wasm32")]
    pub(crate) async fn capture_async(&self, gpu: &Gpu) -> Result<Capture, Error> {
        #[cfg(feature = "render-3d")]
        if let Some(world) = &self.world3d {
            world.copy_to_canvas(gpu, self.renderer.scene_view());
        }
        let (width, height) = self.canvas;
        let rgba = self
            .renderer
            .read_scene_async(gpu)
            .await
            .map_err(|e| Error::Image(e.to_string()))?;
        Ok(Capture {
            width,
            height,
            rgba,
        })
    }
}
