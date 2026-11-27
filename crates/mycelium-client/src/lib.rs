//! Window or canvas, 2D rendering, input and the frame loop.
//!
//! The app implements [`App`]; [`run`] opens a window and drives it, and
//! [`Headless`] drives it with no window (and optionally no GPU). Each frame
//! the app describes what to draw in a [`Frame`]; input reaches it as named
//! actions ([`ActionState`]) mapped through a [`Bindings`] table.

mod app;
mod draw;
mod headless;
mod input;
#[cfg(feature = "render-3d")]
mod models3d;
#[cfg(feature = "render-3d")]
mod present3d;
mod scene;
#[cfg(feature = "render-3d")]
mod scene3d;
#[cfg(target_arch = "wasm32")]
mod web;
mod window;

pub use app::{App, ClientConfig, Ctx, Stepping};
pub use draw::{Align, Camera2d, Color, DrawItem, Drawable, Frame, SourceRect, Space};
pub use headless::Headless;
pub use input::{Action, ActionState, AxisDir, Binding, Bindings, Input};
pub use scene::{Capture, TextureId};
#[cfg(feature = "render-3d")]
pub use scene3d::{
    Camera3d, Deformation3d, Environment3d, Light, LightShape, MaterialOverride3d, Mesh3d,
    MeshInstance3d, ParticleEmitter3d, Resolution3d, SceneFrame3d, SmaaQuality, Sun3d,
};
#[cfg(feature = "render-3d")]
pub use sgl_2d::canvas::srgb_to_linear;
#[cfg(feature = "render-3d")]
pub use sgl_3d::glam::{EulerRot, Mat4, Quat, Vec3};
/// Rigs, clips and their CPU sampling and blending, for posing deforming models.
#[cfg(feature = "render-3d")]
pub use sgl_3d::{animation, asset, deformation};
#[cfg(target_arch = "wasm32")]
pub use web::show_failure;
pub use window::run;

pub use sgl_core::math::Vec2;
pub use sgl_input::{Axis as PadAxis, Button as PadButton};
pub use winit::event::MouseButton;
pub use winit::keyboard::KeyCode;

/// A client failure: platform (event loop, window), GPU, or image data.
#[derive(Debug)]
pub enum Error {
    /// The event loop or window could not be created.
    Platform(String),
    /// No GPU adapter or device, or the renderer refused a resource.
    Gpu(String),
    /// Image bytes could not be decoded, read back, or encoded.
    Image(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Platform(m) => write!(f, "platform: {m}"),
            Self::Gpu(m) => write!(f, "gpu: {m}"),
            Self::Image(m) => write!(f, "image: {m}"),
        }
    }
}

impl std::error::Error for Error {}
