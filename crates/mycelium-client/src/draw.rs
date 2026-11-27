//! The frame description the app fills each draw.
//!
//! Coordinates are y-down. World items are in world units seen through the
//! [`Camera2d`]; at zoom 1 one world unit is one canvas pixel. Screen items
//! are in canvas pixels with the origin at the top-left, unaffected by the
//! camera (HUDs). Rotations are radians, clockwise on screen.

use sgl_core::math::Vec2;

use crate::scene::TextureId;

/// Straight-alpha sRGB colour, each channel in `0..=1`.
pub type Color = [f32; 4];

/// The world camera: the world point at the centre of the canvas, a
/// magnification, and clockwise rotation in radians. The canvas shows
/// `canvas_size / zoom` world units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera2d {
    pub center: Vec2,
    pub zoom: f32,
    /// Clockwise rotation of the camera in radians (`0.0` is upright).
    pub rotation: f32,
}

/// Which coordinate space an item is drawn in. Every world item draws
/// beneath every screen item; `z` orders items within a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Space {
    #[default]
    World,
    Screen,
}

/// Horizontal placement of text relative to its position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    /// Position is the top-left of the line.
    #[default]
    Left,
    /// Position is the top-centre of the line.
    Center,
    /// Position is the top-right of the line.
    Right,
}

/// A sub-rectangle of a texture in texture pixels, from top-left `(x, y)`
/// spanning `(width, height)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SourceRect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// One thing to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum Drawable {
    /// A texture centred on `position`; `scale` multiplies its pixel size
    /// (or `src`'s pixel size when `src` is `Some`).
    Sprite {
        texture: TextureId,
        position: Vec2,
        rotation: f32,
        scale: Vec2,
        tint: Color,
        src: Option<SourceRect>,
    },
    /// A filled rectangle.
    Rect {
        center: Vec2,
        size: Vec2,
        rotation: f32,
        color: Color,
    },
    /// A filled, anti-aliased circle.
    Circle {
        center: Vec2,
        radius: f32,
        color: Color,
    },
    /// A segment `width` units thick.
    Line {
        from: Vec2,
        to: Vec2,
        width: f32,
        color: Color,
    },
    /// One line of text; `size` is the em size in units, rotated clockwise in
    /// radians around `position`.
    Text {
        text: String,
        position: Vec2,
        size: f32,
        rotation: f32,
        color: Color,
        align: Align,
    },
}

impl Drawable {
    /// An untinted, unrotated sprite at its texture's pixel size.
    pub fn sprite(texture: TextureId, position: Vec2) -> Self {
        Self::Sprite {
            texture,
            position,
            rotation: 0.0,
            scale: Vec2::ONE,
            tint: [1.0; 4],
            src: None,
        }
    }

    /// An unrotated filled rectangle.
    pub fn rect(center: Vec2, size: Vec2, color: Color) -> Self {
        Self::Rect {
            center,
            size,
            rotation: 0.0,
            color,
        }
    }

    pub fn circle(center: Vec2, radius: f32, color: Color) -> Self {
        Self::Circle {
            center,
            radius,
            color,
        }
    }

    pub fn line(from: Vec2, to: Vec2, width: f32, color: Color) -> Self {
        Self::Line {
            from,
            to,
            width,
            color,
        }
    }

    /// Left-aligned text with its top-left at `position`.
    pub fn text(text: impl Into<String>, position: Vec2, size: f32, color: Color) -> Self {
        Self::Text {
            text: text.into(),
            position,
            size,
            rotation: 0.0,
            color,
            align: Align::Left,
        }
    }
}

/// A [`Drawable`] with its draw order and space. Lower `z` draws first;
/// equal `z` keeps push order.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    pub z: f32,
    pub space: Space,
    pub drawable: Drawable,
}

/// Everything drawn in one rendered frame. The client clears the items and
/// recentres the camera before each [`App::draw`](crate::App::draw).
#[derive(Debug, Clone)]
pub struct Frame {
    pub camera: Camera2d,
    #[cfg(feature = "render-3d")]
    pub scene3d: crate::SceneFrame3d,
    pub items: Vec<DrawItem>,
    canvas: Vec2,
}

impl Frame {
    pub fn new(canvas: (u32, u32)) -> Self {
        let canvas = Vec2::new(canvas.0 as f32, canvas.1 as f32);
        Self {
            camera: Camera2d {
                center: canvas * 0.5,
                zoom: 1.0,
                rotation: 0.0,
            },
            #[cfg(feature = "render-3d")]
            scene3d: Default::default(),
            items: Vec::new(),
            canvas,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.items.clear();
        #[cfg(feature = "render-3d")]
        self.scene3d.reset();
        self.camera = Camera2d {
            center: self.canvas * 0.5,
            zoom: 1.0,
            rotation: 0.0,
        };
    }

    /// The logical canvas size in pixels (the screen space's extent).
    pub fn canvas_size(&self) -> Vec2 {
        self.canvas
    }

    /// Queue a world-space item.
    pub fn push(&mut self, z: f32, drawable: Drawable) {
        self.items.push(DrawItem {
            z,
            space: Space::World,
            drawable,
        });
    }

    /// Queue a screen-space item.
    pub fn push_screen(&mut self, z: f32, drawable: Drawable) {
        self.items.push(DrawItem {
            z,
            space: Space::Screen,
            drawable,
        });
    }
}
