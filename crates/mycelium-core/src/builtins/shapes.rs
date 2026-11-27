//! Collision geometry for axis-aligned boxes, oriented boxes (OBBs), and
//! circles, in `f64` world units. Every normal points from the other shape
//! towards the first one.

use std::ops::{Add, Mul, Neg, Sub};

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

    /// Rotated by `angle` radians (clockwise on screen with +x right, +y down).
    pub fn rotated(self, angle: f64) -> V {
        if angle == 0.0 {
            return self;
        }
        let (sin, cos) = angle.sin_cos();
        V::new(self.x * cos - self.y * sin, self.x * sin + self.y * cos)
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
    Box {
        half: V,
        rotation: f64,
        cos: f64,
        sin: f64,
    },
    Circle {
        radius: f64,
    },
}

impl Shape {
    pub fn box_with_rotation(half: V, rotation: f64) -> Self {
        let rotation = if rotation.is_finite() { rotation } else { 0.0 };
        if rotation == 0.0 {
            Self::Box {
                half,
                rotation: 0.0,
                cos: 1.0,
                sin: 0.0,
            }
        } else {
            let (sin, cos) = rotation.sin_cos();
            Self::Box {
                half,
                rotation,
                cos,
                sin,
            }
        }
    }
}

/// A shape placed in the world.
#[derive(Clone, Copy, Debug)]
pub(super) struct Body {
    pub center: V,
    pub shape: Shape,
}

/// Tight world-space axis-aligned bounding box for broadphase pruning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Aabb {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Aabb {
    pub fn from_body(body: &Body) -> Self {
        let (ex, ey) = match body.shape {
            Shape::Circle { radius } => (radius, radius),
            Shape::Box {
                half,
                rotation,
                cos,
                sin,
            } => {
                if rotation == 0.0 {
                    (half.x, half.y)
                } else {
                    (
                        half.x * cos.abs() + half.y * sin.abs(),
                        half.x * sin.abs() + half.y * cos.abs(),
                    )
                }
            }
        };
        Self {
            min_x: body.center.x - ex,
            min_y: body.center.y - ey,
            max_x: body.center.x + ex,
            max_y: body.center.y + ey,
        }
    }

    pub fn translated(self, delta: V) -> Self {
        Self {
            min_x: self.min_x + delta.x,
            min_y: self.min_y + delta.y,
            max_x: self.max_x + delta.x,
            max_y: self.max_y + delta.y,
        }
    }

    pub fn expanded(self, margin: f64) -> Self {
        Self {
            min_x: self.min_x - margin,
            min_y: self.min_y - margin,
            max_x: self.max_x + margin,
            max_y: self.max_y + margin,
        }
    }

    pub fn swept(self, delta: V) -> Self {
        Self {
            min_x: self.min_x.min(self.min_x + delta.x),
            min_y: self.min_y.min(self.min_y + delta.y),
            max_x: self.max_x.max(self.max_x + delta.x),
            max_y: self.max_y.max(self.max_y + delta.y),
        }
    }

    pub fn is_finite(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
    }
}

/// Distance between the outlines of `a` and `b`; negative when they overlap.
pub(super) fn gap(a: &Body, b: &Body) -> f64 {
    let d = a.center - b.center;
    match (a.shape, b.shape) {
        (
            Shape::Box {
                half: ha,
                rotation: ra,
                cos: ca,
                sin: sa,
            },
            Shape::Box {
                half: hb,
                rotation: rb,
                cos: cb,
                sin: sb,
            },
        ) => {
            if ra == 0.0 && rb == 0.0 {
                let gx = d.x.abs() - (ha.x + hb.x);
                let gy = d.y.abs() - (ha.y + hb.y);
                if gx > 0.0 && gy > 0.0 {
                    gx.hypot(gy)
                } else {
                    gx.max(gy)
                }
            } else {
                obb_gap(d, Obb::new(ha, ca, sa), Obb::new(hb, cb, sb))
            }
        }
        (
            Shape::Circle { radius },
            Shape::Box {
                half,
                rotation,
                cos,
                sin,
            },
        ) => {
            let local = if rotation == 0.0 {
                d
            } else {
                world_to_local(d, cos, sin)
            };
            let outside = local - clamp(local, half);
            if outside == V::ZERO {
                -(half.x - local.x.abs()).min(half.y - local.y.abs()) - radius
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
        (
            Shape::Box {
                half: ha,
                rotation: ra,
                cos: ca,
                sin: sa,
            },
            Shape::Box {
                half: hb,
                rotation: rb,
                cos: cb,
                sin: sb,
            },
        ) => {
            if ra == 0.0 && rb == 0.0 {
                least_penetration(d, V::new(ha.x + hb.x, ha.y + hb.y))
            } else {
                obb_normal(d, Obb::new(ha, ca, sa), Obb::new(hb, cb, sb))
            }
        }
        // With its centre inside the box, the circle leaves by the nearest
        // side.
        (
            Shape::Circle { .. },
            Shape::Box {
                half,
                rotation,
                cos,
                sin,
            },
        ) => {
            if rotation == 0.0 {
                (d - clamp(d, half))
                    .unit()
                    .unwrap_or_else(|| least_penetration(d, half))
            } else {
                let local = world_to_local(d, cos, sin);
                let n_local = (local - clamp(local, half))
                    .unit()
                    .unwrap_or_else(|| least_penetration(local, half));
                local_to_world(n_local, cos, sin)
            }
        }
        (Shape::Box { .. }, Shape::Circle { .. }) => -normal(b, a),
        (Shape::Circle { .. }, Shape::Circle { .. }) => d.unit().unwrap_or(V::new(0.0, 1.0)),
    }
}

/// If `a` and `b` are currently in contact (within `touch`), return the unit
/// normal pointing from `b` towards `a`. For two boxes, requires positive
/// overlap along at least one face tangent so diagonally separated corner
/// neighbours (or a ledge a box has walked past) do not report phantom
/// contacts.
pub(super) fn resting_contact(a: &Body, b: &Body, touch: f64) -> Option<V> {
    match (a.shape, b.shape) {
        (
            Shape::Box {
                half: ha,
                rotation: ra,
                cos: ca,
                sin: sa,
            },
            Shape::Box {
                half: hb,
                rotation: rb,
                cos: cb,
                sin: sb,
            },
        ) => {
            let d = a.center - b.center;
            if ra == 0.0 && rb == 0.0 {
                let reach = V::new(ha.x + hb.x, ha.y + hb.y);
                let gx = d.x.abs() - reach.x;
                let gy = d.y.abs() - reach.y;
                if gx <= touch && gy <= touch && (gx < 0.0 || gy < 0.0) {
                    Some(least_penetration(d, reach))
                } else {
                    None
                }
            } else {
                obb_resting_contact(d, Obb::new(ha, ca, sa), Obb::new(hb, cb, sb), touch)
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
        (
            Shape::Box {
                half: ha,
                rotation: ra,
                cos: ca,
                sin: sa,
            },
            Shape::Box {
                half: hb,
                rotation: rb,
                cos: cb,
                sin: sb,
            },
        ) => {
            if ra == 0.0 && rb == 0.0 {
                sweep_aabb(p, delta, V::new(ha.x + hb.x, ha.y + hb.y))
            } else {
                sweep_obb(p, delta, Obb::new(ha, ca, sa), Obb::new(hb, cb, sb))
            }
        }
        (
            Shape::Circle { radius },
            Shape::Box {
                half,
                rotation,
                cos,
                sin,
            },
        ) => {
            if rotation == 0.0 {
                sweep_circle_box(p, delta, radius, half)
            } else {
                let p_local = world_to_local(p, cos, sin);
                let delta_local = world_to_local(delta, cos, sin);
                sweep_circle_box(p_local, delta_local, radius, half)
                    .map(|(t, n_local)| (t, local_to_world(n_local, cos, sin)))
            }
        }
        (Shape::Box { .. }, Shape::Circle { .. }) => {
            sweep(b, -delta, a).map(|(t, normal)| (t, -normal))
        }
        (Shape::Circle { radius: ra }, Shape::Circle { radius: rb }) => {
            let t = ray_circle(p, delta, ra + rb)?;
            Some((t, (p + delta * t).unit()?))
        }
    }
}

#[inline]
fn local_to_world(v: V, cos: f64, sin: f64) -> V {
    V::new(v.x * cos - v.y * sin, v.x * sin + v.y * cos)
}

#[inline]
fn world_to_local(v: V, cos: f64, sin: f64) -> V {
    V::new(v.x * cos + v.y * sin, -v.x * sin + v.y * cos)
}

#[derive(Clone, Copy)]
struct Obb {
    half: V,
    cos: f64,
    sin: f64,
}

impl Obb {
    #[inline]
    fn new(half: V, cos: f64, sin: f64) -> Self {
        Self { half, cos, sin }
    }

    #[inline]
    fn axes(self) -> (V, V) {
        (V::new(self.cos, self.sin), V::new(-self.sin, self.cos))
    }
}

struct ObbSat {
    gaps: [f64; 4],
    best_index: usize,
    max_gap: f64,
    normal: V,
}

#[inline]
fn obb_combined_radius(a: Obb, a0: V, a1: V, b: Obb, b0: V, b1: V, u: V) -> f64 {
    let ra = a.half.x * a0.dot(u).abs() + a.half.y * a1.dot(u).abs();
    let rb = b.half.x * b0.dot(u).abs() + b.half.y * b1.dot(u).abs();
    ra + rb
}

/// Evaluate the 4 SAT face-normal axes for two OBBs with centre offset
/// `d = a.center - b.center`.
fn obb_sat(d: V, a: Obb, b: Obb) -> ObbSat {
    let (a0, a1) = a.axes();
    let (b0, b1) = b.axes();
    let axes = [a0, a1, b0, b1];

    let mut gaps = [0.0; 4];
    let mut best_index = 0;
    let mut max_gap = f64::NEG_INFINITY;
    let mut normal = V::new(0.0, 1.0);

    for (k, &u) in axes.iter().enumerate() {
        let s = d.dot(u);
        let r = obb_combined_radius(a, a0, a1, b, b0, b1, u);
        let g = s.abs() - r;
        gaps[k] = g;
        if g > max_gap {
            max_gap = g;
            best_index = k;
            normal = if s < 0.0 { -u } else { u };
        }
    }

    ObbSat {
        gaps,
        best_index,
        max_gap,
        normal,
    }
}

/// Exact closest distance and separating vector (from `b` towards `a`) between
/// two disjoint OBBs, checking each vertex of one against the clamped local
/// box of the other.
fn obb_closest_separated(d: V, a: Obb, b: Obb) -> (f64, V) {
    let (a0, a1) = a.axes();
    let (b0, b1) = b.axes();

    let mut best_dist_sq = f64::INFINITY;
    let mut best_vec = V::ZERO;

    // Corners of A relative to B's centre, transformed into B's local frame.
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            let corner_rel_b = d + a0 * (sx * a.half.x) + a1 * (sy * a.half.y);
            let local = world_to_local(corner_rel_b, b.cos, b.sin);
            let diff_local = local - clamp(local, b.half);
            let dist_sq = diff_local.dot(diff_local);
            if dist_sq < best_dist_sq {
                best_dist_sq = dist_sq;
                best_vec = local_to_world(diff_local, b.cos, b.sin);
            }
        }
    }

    // Corners of B relative to A's centre, transformed into A's local frame.
    let neg_d = -d;
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            let corner_rel_a = neg_d + b0 * (sx * b.half.x) + b1 * (sy * b.half.y);
            let local = world_to_local(corner_rel_a, a.cos, a.sin);
            let diff_local = clamp(local, a.half) - local;
            let dist_sq = diff_local.dot(diff_local);
            if dist_sq < best_dist_sq {
                best_dist_sq = dist_sq;
                best_vec = local_to_world(diff_local, a.cos, a.sin);
            }
        }
    }

    (best_dist_sq.sqrt(), best_vec)
}

fn obb_gap(d: V, a: Obb, b: Obb) -> f64 {
    let sat = obb_sat(d, a, b);
    if sat.max_gap <= 0.0 {
        sat.max_gap
    } else {
        obb_closest_separated(d, a, b).0
    }
}

fn obb_normal(d: V, a: Obb, b: Obb) -> V {
    let sat = obb_sat(d, a, b);
    if sat.max_gap <= 0.0 {
        sat.normal
    } else {
        let (_, vec) = obb_closest_separated(d, a, b);
        vec.unit().unwrap_or(sat.normal)
    }
}

fn obb_resting_contact(d: V, a: Obb, b: Obb, touch: f64) -> Option<V> {
    let sat = obb_sat(d, a, b);
    if sat.max_gap > touch {
        return None;
    }
    if sat.max_gap < 0.0 {
        return Some(sat.normal);
    }
    let (dist, _) = obb_closest_separated(d, a, b);
    if dist <= touch && sat.gaps[sat.best_index ^ 1] < 0.0 {
        Some(sat.normal)
    } else {
        None
    }
}

/// Exact `f64` swept axis-aligned box test against the Minkowski sum box of
/// half-extents `reach`.
fn sweep_aabb(p: V, delta: V, reach: V) -> Option<(f64, V)> {
    let mut t_enter = f64::NEG_INFINITY;
    let mut t_exit = f64::INFINITY;
    let mut hit_normal = V::ZERO;

    if delta.x == 0.0 {
        if p.x.abs() >= reach.x {
            return None;
        }
    } else {
        let (t0, t1, n) = if delta.x > 0.0 {
            (
                (-reach.x - p.x) / delta.x,
                (reach.x - p.x) / delta.x,
                V::new(-1.0, 0.0),
            )
        } else {
            (
                (reach.x - p.x) / delta.x,
                (-reach.x - p.x) / delta.x,
                V::new(1.0, 0.0),
            )
        };
        if t0 > t_enter {
            t_enter = t0;
            hit_normal = n;
        }
        if t1 < t_exit {
            t_exit = t1;
        }
        if t_enter >= t_exit {
            return None;
        }
    }

    if delta.y == 0.0 {
        if p.y.abs() >= reach.y {
            return None;
        }
    } else {
        let (t0, t1, n) = if delta.y > 0.0 {
            (
                (-reach.y - p.y) / delta.y,
                (reach.y - p.y) / delta.y,
                V::new(0.0, -1.0),
            )
        } else {
            (
                (reach.y - p.y) / delta.y,
                (-reach.y - p.y) / delta.y,
                V::new(0.0, 1.0),
            )
        };
        if t0 > t_enter {
            t_enter = t0;
            hit_normal = n;
        }
        if t1 < t_exit {
            t_exit = t1;
        }
        if t_enter >= t_exit {
            return None;
        }
    }

    if t_enter < 0.0 || t_enter > 1.0 || hit_normal == V::ZERO {
        return None;
    }
    Some((t_enter.max(0.0), hit_normal))
}

/// Exact 2D swept SAT for OBB `a` translating by `delta` against still OBB `b`.
/// For linear translation of two 2D convex polygons, the Minkowski difference's
/// face normals are a subset of the union of both polygons' edge normals.
fn sweep_obb(p: V, delta: V, a: Obb, b: Obb) -> Option<(f64, V)> {
    let (a0, a1) = a.axes();
    let (b0, b1) = b.axes();
    let axes = [a0, a1, b0, b1];

    let eps = 1e-12 * delta.length();
    let mut t_enter = f64::NEG_INFINITY;
    let mut t_exit = f64::INFINITY;
    let mut hit_normal = V::ZERO;

    for u in axes {
        let s0 = p.dot(u);
        let v = delta.dot(u);
        let r = obb_combined_radius(a, a0, a1, b, b0, b1, u);

        if v.abs() <= eps {
            if s0.abs() >= r {
                return None;
            }
            continue;
        }

        let (t0, t1, n) = if v > 0.0 {
            ((-r - s0) / v, (r - s0) / v, -u)
        } else {
            ((r - s0) / v, (-r - s0) / v, u)
        };
        if t0 > t_enter {
            t_enter = t0;
            hit_normal = n;
        }
        if t1 < t_exit {
            t_exit = t1;
        }
        if t_enter >= t_exit {
            return None;
        }
    }

    if t_enter < 0.0 || t_enter > 1.0 || hit_normal == V::ZERO {
        return None;
    }
    Some((t_enter.max(0.0), hit_normal))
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

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_PI_4;

    use super::*;

    fn box_body(x: f64, y: f64, hx: f64, hy: f64, rot: f64) -> Body {
        Body {
            center: V::new(x, y),
            shape: Shape::box_with_rotation(V::new(hx, hy), rot),
        }
    }

    fn circle_body(x: f64, y: f64, radius: f64) -> Body {
        Body {
            center: V::new(x, y),
            shape: Shape::Circle { radius },
        }
    }

    #[test]
    fn rotated_box_aabb_matches_projected_extents() {
        let b = box_body(10.0, -5.0, 20.0, 10.0, FRAC_PI_4);
        let bounds = Aabb::from_body(&b);
        let expected = 30.0 * FRAC_PI_4.cos();
        assert!((bounds.min_x - (10.0 - expected)).abs() < 1e-9);
        assert!((bounds.max_x - (10.0 + expected)).abs() < 1e-9);
        assert!((bounds.min_y - (-5.0 - expected)).abs() < 1e-9);
        assert!((bounds.max_y - (-5.0 + expected)).abs() < 1e-9);
    }

    #[test]
    fn circle_misses_empty_aabb_corner_of_rotated_box_and_hits_tilted_face() {
        // 45°-rotated 20x20 square centred at origin: its AABB extends to
        // ±10*sqrt(2) ≈ ±14.14, while its faces are at distance 10 from origin.
        let ramp = box_body(0.0, 0.0, 10.0, 10.0, FRAC_PI_4);
        let corner_ball = circle_body(11.0, 11.0, 2.0);
        // Distance from (11, 11) to the (+1/√2, +1/√2) face at d=10 is
        // 11*sqrt(2) - 10 ≈ 5.556, minus radius 2 = 3.556 > 0!
        assert!(gap(&corner_ball, &ramp) > 3.0);

        // Sweep straight down towards the top-right tilted face (normal = (1/√2, -1/√2)).
        let ball = circle_body(5.0, -20.0, 2.0);
        let (t, n) = sweep(&ball, V::new(0.0, 30.0), &ramp).expect("should hit tilted face");
        let s = std::f64::consts::FRAC_1_SQRT_2;
        assert!((n.x - s).abs() < 1e-9 && (n.y + s).abs() < 1e-9, "normal={n:?}");
        // At contact, gap between ball and ramp must be 0.
        let hit_ball = circle_body(ball.center.x, ball.center.y + 30.0 * t, 2.0);
        assert!(gap(&hit_ball, &ramp).abs() < 1e-9);
    }

    #[test]
    fn obb_vs_obb_sweep_and_gap_are_exact() {
        // Long thin ramp tilted 45° (half = 40 x 4) at origin.
        let ramp = box_body(0.0, 0.0, 40.0, 4.0, FRAC_PI_4);
        // Axis-aligned square falling straight down onto the ramp.
        let crate_a = box_body(0.0, -30.0, 5.0, 5.0, 0.0);
        let (t, n) = sweep(&crate_a, V::new(0.0, 40.0), &ramp).expect("should hit tilted ramp");
        let s = std::f64::consts::FRAC_1_SQRT_2;
        assert!((n.x - s).abs() < 1e-9 && (n.y + s).abs() < 1e-9, "normal={n:?}");
        let landed = box_body(0.0, -30.0 + 40.0 * t, 5.0, 5.0, 0.0);
        assert!(gap(&landed, &ramp).abs() < 1e-9, "gap={}", gap(&landed, &ramp));

        // Slightly above the surface (SKIN = 0.01 along normal): resting_contact finds it.
        let resting = box_body(
            landed.center.x + n.x * 0.01,
            landed.center.y + n.y * 0.01,
            5.0,
            5.0,
            0.0,
        );
        let rn = resting_contact(&resting, &ramp, 0.02).expect("resting on ramp");
        assert!((rn.x - s).abs() < 1e-9 && (rn.y + s).abs() < 1e-9);

        // Moving box passing through the empty AABB corner of a 45° square misses it.
        let diamond = box_body(0.0, 0.0, 10.0, 10.0, FRAC_PI_4);
        let passer = box_body(12.0, -20.0, 1.0, 1.0, 0.0);
        // At x=12, diamond's top-right edge y = x - 10*sqrt(2) ≈ -2.14, so y in [-20, -5] is clear.
        assert!(sweep(&passer, V::new(0.0, 15.0), &diamond).is_none());
    }

    #[test]
    fn obb_vs_obb_overlap_separation_is_symmetric() {
        let a = box_body(0.0, 0.0, 10.0, 10.0, FRAC_PI_4);
        let b = box_body(10.0, -10.0, 10.0, 10.0, FRAC_PI_4);
        let g_ab = gap(&a, &b);
        let g_ba = gap(&b, &a);
        assert!(g_ab < 0.0);
        assert!((g_ab - g_ba).abs() < 1e-9);
        let n_ab = normal(&a, &b);
        let n_ba = normal(&b, &a);
        assert!((n_ab.x + n_ba.x).abs() < 1e-9 && (n_ab.y + n_ba.y).abs() < 1e-9);
        // Moving a by n_ab * (-g_ab) makes gap == 0.
        let sep_a = box_body(
            a.center.x + n_ab.x * (-g_ab),
            a.center.y + n_ab.y * (-g_ab),
            10.0,
            10.0,
            FRAC_PI_4,
        );
        assert!(gap(&sep_a, &b).abs() < 1e-9);
    }

    #[test]
    fn obb_resting_contact_rejects_diagonal_corner_touch_at_zero_and_small_gap() {
        // Two 45°-rotated 20x20 squares placed diagonally corner-to-corner along
        // their rotated axes (local offset (20, 20) -> world offset (0, 20*sqrt(2))).
        let a = box_body(0.0, 0.0, 10.0, 10.0, FRAC_PI_4);
        let diag_zero = V::new(20.0, 20.0).rotated(FRAC_PI_4);
        let b_zero = box_body(diag_zero.x, diag_zero.y, 10.0, 10.0, FRAC_PI_4);
        assert!(
            resting_contact(&a, &b_zero, 0.02).is_none(),
            "exact 0.0 diagonal corner touch must not report resting contact"
        );

        let diag_small = V::new(20.005, 20.005).rotated(FRAC_PI_4);
        let b_small = box_body(diag_small.x, diag_small.y, 10.0, 10.0, FRAC_PI_4);
        assert!(
            resting_contact(&a, &b_small, 0.02).is_none(),
            "small-gap diagonal corner neighbour must not report resting contact"
        );

        // Edge-to-edge touch at exact 0.0 gap along local +X must still report contact.
        let face_offset = V::new(20.0, 0.0).rotated(FRAC_PI_4);
        let b_face = box_body(face_offset.x, face_offset.y, 10.0, 10.0, FRAC_PI_4);
        let rn = resting_contact(&a, &b_face, 0.02).expect("exact face touch reports contact");
        let s = std::f64::consts::FRAC_1_SQRT_2;
        assert!((rn.x + s).abs() < 1e-9 && (rn.y + s).abs() < 1e-9, "rn={rn:?}");
    }
}
