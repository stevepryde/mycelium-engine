//! Collision geometry for axis-aligned boxes and circles, in `f64` world
//! units. Every normal points from the other shape towards the first one.

use std::ops::{Add, Mul, Neg, Sub};

use sgl_core::math::Vec2;
use sgl_physics::{ALL_LAYERS, Collider, Shape as PhysicsShape, cast};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct V {
    pub x: f64,
    pub y: f64,
}

impl V {
    pub const ZERO: V = V { x: 0.0, y: 0.0 };

    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn dot(self, other: V) -> f64 {
        self.x * other.x + self.y * other.y
    }

    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// The unit vector along this one. `None` when it is too short to have
    /// a direction.
    fn unit(self) -> Option<V> {
        let unit = self * (1.0 / self.length());
        unit.is_finite().then_some(unit)
    }

    /// Rotated anticlockwise by `angle` radians.
    pub fn rotated(self, angle: f64) -> V {
        if angle == 0.0 {
            return self;
        }
        let (sin, cos) = angle.sin_cos();
        V::new(self.x * cos - self.y * sin, self.x * sin + self.y * cos)
    }

    fn to_f32(self) -> Vec2 {
        Vec2::new(self.x as f32, self.y as f32)
    }
}

impl Add for V {
    type Output = V;
    fn add(self, other: V) -> V {
        V::new(self.x + other.x, self.y + other.y)
    }
}

impl Sub for V {
    type Output = V;
    fn sub(self, other: V) -> V {
        V::new(self.x - other.x, self.y - other.y)
    }
}

impl Mul<f64> for V {
    type Output = V;
    fn mul(self, factor: f64) -> V {
        V::new(self.x * factor, self.y * factor)
    }
}

impl Neg for V {
    type Output = V;
    fn neg(self) -> V {
        V::new(-self.x, -self.y)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Shape {
    Box { half: V },
    Circle { radius: f64 },
}

/// A shape placed in the world.
#[derive(Clone, Copy, Debug)]
pub(super) struct Body {
    pub center: V,
    pub shape: Shape,
}

/// Distance between the outlines of `a` and `b`; negative when they overlap.
pub(super) fn gap(a: &Body, b: &Body) -> f64 {
    let d = a.center - b.center;
    match (a.shape, b.shape) {
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            let gx = d.x.abs() - (ha.x + hb.x);
            let gy = d.y.abs() - (ha.y + hb.y);
            if gx > 0.0 && gy > 0.0 {
                gx.hypot(gy)
            } else {
                gx.max(gy)
            }
        }
        (Shape::Circle { radius }, Shape::Box { half }) => {
            let outside = d - clamp(d, half);
            if outside == V::ZERO {
                -(half.x - d.x.abs()).min(half.y - d.y.abs()) - radius
            } else {
                outside.length() - radius
            }
        }
        (Shape::Box { .. }, Shape::Circle { .. }) => gap(b, a),
        (Shape::Circle { radius: ra }, Shape::Circle { radius: rb }) => d.length() - ra - rb,
    }
}

/// The unit direction that separates `a` from `b`, pointing from `b`
/// towards `a`.
pub(super) fn normal(a: &Body, b: &Body) -> V {
    let d = a.center - b.center;
    match (a.shape, b.shape) {
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            least_penetration(d, V::new(ha.x + hb.x, ha.y + hb.y))
        }
        // With its centre inside the box, the circle leaves by the nearest
        // side.
        (Shape::Circle { .. }, Shape::Box { half }) => (d - clamp(d, half))
            .unit()
            .unwrap_or_else(|| least_penetration(d, half)),
        (Shape::Box { .. }, Shape::Circle { .. }) => -normal(b, a),
        (Shape::Circle { .. }, Shape::Circle { .. }) => d.unit().unwrap_or(V::new(0.0, 1.0)),
    }
}

/// If `a` and `b` are currently in contact (within `touch`), return the unit
/// normal pointing from `b` towards `a`. For two boxes, requires positive
/// overlap along at least one axis so diagonally separated corner neighbours
/// (or a ledge a box has walked past) do not report phantom contacts.
pub(super) fn resting_contact(a: &Body, b: &Body, touch: f64) -> Option<V> {
    match (a.shape, b.shape) {
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            let d = a.center - b.center;
            let reach = V::new(ha.x + hb.x, ha.y + hb.y);
            let gx = d.x.abs() - reach.x;
            let gy = d.y.abs() - reach.y;
            if gx <= touch && gy <= touch && (gx < 0.0 || gy < 0.0) {
                Some(least_penetration(d, reach))
            } else {
                None
            }
        }
        _ => (gap(a, b) <= touch).then(|| normal(a, b)),
    }
}

/// The first contact as `a` moves by `delta` past a still `b`: the fraction
/// of `delta` travelled before contact, in `[0, 1]`, and the normal. `None`
/// when `a` never reaches `b`, moves away from it, or starts inside it, and
/// when they meet at a point that gives the contact no direction.
pub(super) fn sweep(a: &Body, delta: V, b: &Body) -> Option<(f64, V)> {
    if delta == V::ZERO || !delta.is_finite() {
        return None;
    }
    let p = a.center - b.center;
    match (a.shape, b.shape) {
        (Shape::Box { half: ha }, Shape::Box { half: hb }) => {
            // Relative to `a`, so the f32 sweep works with small numbers.
            let body = PhysicsShape::Box { half: ha.to_f32() };
            let target = Collider::new(0, PhysicsShape::Box { half: hb.to_f32() }, (-p).to_f32());
            let hit = cast(&body, Vec2::ZERO, delta.to_f32(), &[target][..], ALL_LAYERS)
                .ok()
                .flatten()?;
            Some((
                f64::from(hit.t),
                V::new(f64::from(hit.normal.x), f64::from(hit.normal.y)),
            ))
        }
        (Shape::Circle { radius }, Shape::Box { half }) => sweep_circle_box(p, delta, radius, half),
        (Shape::Box { .. }, Shape::Circle { .. }) => {
            sweep(b, -delta, a).map(|(t, normal)| (t, -normal))
        }
        (Shape::Circle { radius: ra }, Shape::Circle { radius: rb }) => {
            let t = ray_circle(p, delta, ra + rb)?;
            Some((t, (p + delta * t).unit()?))
        }
    }
}

/// A circle of `radius` centred at `p` moving by `delta` against a box of
/// `half` extents centred at the origin. The box grown by the radius is a
/// rounded box: two rectangles and four corner circles. The earliest entry
/// into any of them is the contact.
fn sweep_circle_box(p: V, delta: V, radius: f64, half: V) -> Option<(f64, V)> {
    let mut best: Option<(f64, V)> = None;
    let mut consider = |t: f64, normal: V| {
        if best.is_none_or(|(first, _)| t < first) {
            best = Some((t, normal));
        }
    };
    for side in [1.0, -1.0] {
        // Faces at x = ±(half.x + radius), spanning the box's height.
        let face = side * (half.x + radius);
        if delta.x * side < 0.0 && p.x * side >= face * side {
            let t = (face - p.x) / delta.x;
            if (0.0..=1.0).contains(&t) && (p.y + delta.y * t).abs() <= half.y {
                consider(t, V::new(side, 0.0));
            }
        }
        let face = side * (half.y + radius);
        if delta.y * side < 0.0 && p.y * side >= face * side {
            let t = (face - p.y) / delta.y;
            if (0.0..=1.0).contains(&t) && (p.x + delta.x * t).abs() <= half.x {
                consider(t, V::new(0.0, side));
            }
        }
    }
    for corner in [
        V::new(half.x, half.y),
        V::new(-half.x, half.y),
        V::new(half.x, -half.y),
        V::new(-half.x, -half.y),
    ] {
        let from = p - corner;
        if let Some(t) = ray_circle(from, delta, radius)
            && let Some(normal) = (from + delta * t).unit()
        {
            consider(t, normal);
        }
    }
    best
}

/// When a point at `p` moving by `delta` enters the circle of `radius` at
/// the origin, as a fraction of `delta`. `None` if it starts inside, moves
/// away, or misses.
fn ray_circle(p: V, delta: V, radius: f64) -> Option<f64> {
    let a = delta.dot(delta);
    let b = p.dot(delta);
    let c = p.dot(p) - radius * radius;
    if a == 0.0 || c < 0.0 || b >= 0.0 {
        return None;
    }
    let discriminant = b * b - a * c;
    if discriminant < 0.0 {
        return None;
    }
    let t = (-b - discriminant.sqrt()) / a;
    (0.0..=1.0).contains(&t).then_some(t.max(0.0))
}

fn clamp(p: V, half: V) -> V {
    V::new(p.x.clamp(-half.x, half.x), p.y.clamp(-half.y, half.y))
}

/// The axis along which `d`, the offset between two boxes whose half
/// extents sum to `reach`, is least deep (or most apart), signed along `d`.
fn least_penetration(d: V, reach: V) -> V {
    let sign = |value: f64| if value < 0.0 { -1.0 } else { 1.0 };
    if reach.x - d.x.abs() < reach.y - d.y.abs() {
        V::new(sign(d.x), 0.0)
    } else {
        V::new(0.0, sign(d.y))
    }
}
