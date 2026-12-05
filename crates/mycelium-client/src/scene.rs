//! Turns a [`Frame`] into an sgl-2d draw list, renders it, and reads it back.

use std::path::PathBuf;

use sgl_2d::assets::{Assets, Handle, Texture};
#[cfg(not(feature = "render-3d"))]
use sgl_2d::canvas::Context;
use sgl_2d::canvas::text::{TextChannel, TextRenderer, TextStyle};
use sgl_2d::canvas::{
    Camera, DrawList, Gpu, LightFrame, Overlay, Rect as SglRect, Renderer, Shape, SpriteInstance,
    fit_fractional,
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
        camera.rotation = frame.camera.rotation;
        self.camera = camera;
        self.list.clear();

        #[cfg(feature = "render-3d")]
        let active_3d = frame.scene3d.camera.is_some();
        #[cfg(not(feature = "render-3d"))]
        let active_3d = false;

        let (screen_text_scale, world_text_scale) = if active_3d {
            // 3D renders into World3d's own high-res output target and copies
            // down into `self.renderer.scene_view()` at the logical canvas size
            // for captures.
            self.renderer
                .set_target_size(gpu, self.canvas.0, self.canvas.1);
            self.renderer.set_ui_scale(1.0);
            #[cfg(feature = "render-3d")]
            let hud_scale = {
                let size = self.canvas;
                self.world3d(gpu).prepare(gpu, size, &frame.scene3d);
                let output = crate::scene3d::World3d::output_size(
                    frame.scene3d.resolution,
                    self.presentation,
                    self.canvas,
                );
                (output.0 as f32 / self.canvas.0.max(1) as f32).clamp(1.0, 4.0)
            };
            #[cfg(not(feature = "render-3d"))]
            let hud_scale = 1.0;
            (hud_scale, hud_scale)
        } else {
            #[cfg(feature = "render-3d")]
            if self.world3d.is_some() {
                let size = self.canvas;
                self.world3d(gpu).prepare(gpu, size, &frame.scene3d);
            }
            let target = target_size_2d(self.presentation, self.canvas);
            self.renderer.set_target_size(gpu, target.0, target.1);
            let requested_scale = (target.0 as f32 / self.canvas.0.max(1) as f32).max(1.0);
            self.renderer.set_ui_scale(requested_scale);
            let screen_scale = self.renderer.ui_pixel_scale().clamp(1.0, 8.0);
            let zoom = if frame.camera.zoom.is_finite() && frame.camera.zoom > 0.0 {
                frame.camera.zoom
            } else {
                1.0
            };
            let world_scale = (screen_scale * zoom).clamp(0.25, 16.0);
            (screen_scale, world_scale)
        };
        self.text.set_pixel_scale(screen_text_scale);

        for item in &frame.items {
            if active_3d && item.space == Space::World {
                continue;
            }
            let (out, channel, text_scale) = match item.space {
                Space::World => (&mut self.list.world, TextChannel::World, world_text_scale),
                Space::Screen => (&mut self.list.screen, TextChannel::Screen, screen_text_scale),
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
                    rotation,
                    color,
                    align,
                } => {
                    self.text.set_pixel_scale(text_scale);
                    let width = match align {
                        Align::Left => 0.0,
                        Align::Center => self.text.measure(text, *size).x * 0.5,
                        Align::Right => self.text.measure(text, *size).x,
                    };
                    let top_left = *position - Vec2::new(width, 0.0);
                    let style = TextStyle::new(*size, *color);
                    if *rotation == 0.0 {
                        self.text.draw(text, top_left, &style, z, channel);
                    } else {
                        self.text
                            .draw_rotated(text, top_left, *position, *rotation, &style, z, channel);
                    }
                }
            }
        }
        for &page in self.text.end_frame(&mut self.textures, &mut self.list) {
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
        let target = self.renderer.target_size();
        let (width, height) = self.canvas;
        let rgba = self
            .renderer
            .read_scene(gpu)
            .map_err(|e| Error::Image(e.to_string()))?;
        let rgba = if target == self.canvas {
            rgba
        } else {
            downsample_rgba(&rgba, target, self.canvas)
        };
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
        let target = self.renderer.target_size();
        let (width, height) = self.canvas;
        let rgba = self
            .renderer
            .read_scene_async(gpu)
            .await
            .map_err(|e| Error::Image(e.to_string()))?;
        let rgba = if target == self.canvas {
            rgba
        } else {
            downsample_rgba(&rgba, target, self.canvas)
        };
        Ok(Capture {
            width,
            height,
            rgba,
        })
    }
}

/// Fitted physical target size for sharp 2D presentation, never smaller than
/// the logical canvas.
pub(crate) fn target_size_2d(presentation: (u32, u32), logical: (u32, u32)) -> (u32, u32) {
    if presentation.0 == 0 || presentation.1 == 0 {
        return logical;
    }
    let rect = fit_fractional(presentation.0, presentation.1, logical.0, logical.1);
    (
        (rect.width.round() as u32).max(logical.0),
        (rect.height.round() as u32).max(logical.1),
    )
}

/// Bilinearly resample tightly packed RGBA8 pixels from `src_size` to
/// `dst_size`, keeping captures at the logical canvas size even when the
/// live window renders at higher physical resolution.
fn downsample_rgba(src: &[u8], src_size: (u32, u32), dst_size: (u32, u32)) -> Vec<u8> {
    let (sw, sh) = (src_size.0 as usize, src_size.1 as usize);
    let (dw, dh) = (dst_size.0 as usize, dst_size.1 as usize);
    let mut out = vec![0u8; dw * dh * 4];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return out;
    }
    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    for dy in 0..dh {
        let sy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for dx in 0..dw {
            let sx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;

            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            let dst = (dy * dw + dx) * 4;
            for c in 0..4 {
                let top =
                    f32::from(src[i00 + c]) * (1.0 - fx) + f32::from(src[i10 + c]) * fx;
                let bot =
                    f32::from(src[i01 + c]) * (1.0 - fx) + f32::from(src[i11 + c]) * fx;
                let val = top * (1.0 - fy) + bot * fy;
                out[dst + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn target_size_2d_scales_to_fitted_window_and_never_shrinks_below_canvas() {
        assert_eq!(target_size_2d((1920, 1080), (960, 540)), (1920, 1080));
        assert_eq!(target_size_2d((800, 600), (320, 180)), (800, 450));
        assert_eq!(target_size_2d((160, 90), (320, 180)), (320, 180));
        assert_eq!(target_size_2d((0, 0), (320, 180)), (320, 180));
    }

    #[test]
    fn sharp_2d_scaling_uses_physical_target_and_captures_at_logical_size() {
        let Ok(gpu) = sgl_2d::canvas::Gpu::headless() else {
            return;
        };
        let canvas = (160, 90);
        let renderer = Renderer::headless(
            &gpu,
            canvas.0,
            canvas.1,
            [0.0, 0.0, 0.0],
            sgl_2d::canvas::LightingSpace::Gamma,
        );
        let mut scene = Scene::new(&gpu, renderer);
        scene.presentation = (320, 180);

        let mut frame = Frame::new(canvas);
        frame.push(
            0.0,
            Drawable::rect(Vec2::new(40.0, 45.0), Vec2::splat(30.0), [1.0, 0.0, 0.0, 1.0]),
        );
        frame.push_screen(
            1.0,
            Drawable::text("HI", Vec2::new(10.0, 10.0), 16.0, [1.0; 4]),
        );

        scene.prepare(&gpu, &frame);
        scene.render_offscreen(&gpu);

        assert_eq!(
            scene.renderer.target_size(),
            (320, 180),
            "2D scene renders at the 2x physical presentation resolution"
        );
        let raw_hi = scene.renderer.read_scene(&gpu).unwrap();
        assert_eq!(raw_hi.len(), 320 * 180 * 4);
        // Logical (40, 45) maps to physical (80, 90) inside the red rect.
        let i = (90 * 320 + 80) * 4;
        assert_eq!(&raw_hi[i..i + 4], &[255, 0, 0, 255]);

        let cap = scene.capture(&gpu).unwrap();
        assert_eq!((cap.width, cap.height), canvas);
        assert_eq!(cap.pixel(40, 45), Some([255, 0, 0, 255]));
        assert_eq!(cap.pixel(120, 45), Some([0, 0, 0, 255]));
    }
}
