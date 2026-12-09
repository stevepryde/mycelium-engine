//! `.region.ron` schema types (`RegionDef`, `RegionStamp`, `StampShape`, `StampOp`,
//! `ChunkRange`) and SDF/AABB evaluation (`PG-2`).

use glam::{Quat, Vec2, Vec3};
use mycelium_schema::ChunkCoord;
use serde::{Deserialize, Serialize};

fn default_quat_identity() -> Quat {
    Quat::IDENTITY
}

/// Error returned when parsing or indexing a `.region.ron` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegionError {
    pub file: String,
    pub message: String,
}

impl std::fmt::Display for RegionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "region ({}): {}", self.file, self.message)
    }
}

impl std::error::Error for RegionError {}

/// Inclusive 3D chunk coordinate range (`PG-2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkRange {
    pub min: ChunkCoord,
    pub max: ChunkCoord,
}

impl ChunkRange {
    /// Compute the exact [`ChunkRange`] overlapped by world-space AABB `(aabb_min, aabb_max)`.
    #[must_use]
    pub fn from_world_aabb(aabb_min: Vec3, aabb_max: Vec3, chunk_size: f32) -> Self {
        let lo = aabb_min.min(aabb_max);
        let hi = aabb_min.max(aabb_max);
        let inv = if chunk_size > 0.0 {
            1.0 / chunk_size
        } else {
            1.0 / 32.0
        };
        let eps = 1e-4_f32;
        let max_adj = Vec3::new(
            if hi.x > lo.x {
                (hi.x - eps).max(lo.x)
            } else {
                hi.x
            },
            if hi.y > lo.y {
                (hi.y - eps).max(lo.y)
            } else {
                hi.y
            },
            if hi.z > lo.z {
                (hi.z - eps).max(lo.z)
            } else {
                hi.z
            },
        );
        Self {
            min: ChunkCoord::new(
                (lo.x * inv).floor() as i32,
                (lo.y * inv).floor() as i32,
                (lo.z * inv).floor() as i32,
            ),
            max: ChunkCoord::new(
                (max_adj.x * inv).floor() as i32,
                (max_adj.y * inv).floor() as i32,
                (max_adj.z * inv).floor() as i32,
            ),
        }
    }

    #[must_use]
    pub fn contains(&self, chunk: ChunkCoord) -> bool {
        chunk.x >= self.min.x
            && chunk.x <= self.max.x
            && chunk.y >= self.min.y
            && chunk.y <= self.max.y
            && chunk.z >= self.min.z
            && chunk.z <= self.max.z
    }

    /// Collect all [`ChunkCoord`]s in this range into `out`.
    pub fn collect_chunks(&self, out: &mut Vec<ChunkCoord>) {
        for y in self.min.y..=self.max.y {
            for z in self.min.z..=self.max.z {
                for x in self.min.x..=self.max.x {
                    out.push(ChunkCoord::new(x, y, z));
                }
            }
        }
    }
}

/// Spatial volume of a [`RegionStamp`] (`PG-2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StampShape {
    Box3d {
        center: Vec3,
        half_extents: Vec3,
    },
    Sphere {
        center: Vec3,
        radius: f32,
    },
    Cylinder {
        center: Vec3,
        radius: f32,
        half_height: f32,
    },
    Polygon2dExtruded {
        points: Vec<[f32; 2]>,
        min_y: f32,
        max_y: f32,
    },
    CatmullRomSpline3d {
        control_points: Vec<Vec3>,
        width: f32,
        #[serde(default)]
        falloff: f32,
    },
}

impl StampShape {
    /// Conservative world-space AABB `(min, max)` enclosing this shape.
    #[must_use]
    pub fn world_aabb(&self) -> (Vec3, Vec3) {
        match self {
            Self::Box3d {
                center,
                half_extents,
            } => {
                let h = half_extents.abs();
                (*center - h, *center + h)
            }
            Self::Sphere { center, radius } => {
                let r = radius.abs();
                (*center - Vec3::splat(r), *center + Vec3::splat(r))
            }
            Self::Cylinder {
                center,
                radius,
                half_height,
            } => {
                let r = radius.abs();
                let hh = half_height.abs();
                let h = Vec3::new(r, hh, r);
                (*center - h, *center + h)
            }
            Self::Polygon2dExtruded {
                points,
                min_y,
                max_y,
            } => {
                if points.is_empty() {
                    return (Vec3::ZERO, Vec3::ZERO);
                }
                let mut lo = Vec2::splat(f32::INFINITY);
                let mut hi = Vec2::splat(f32::NEG_INFINITY);
                for &[x, z] in points {
                    lo.x = lo.x.min(x);
                    lo.y = lo.y.min(z);
                    hi.x = hi.x.max(x);
                    hi.y = hi.y.max(z);
                }
                let y0 = min_y.min(*max_y);
                let y1 = min_y.max(*max_y);
                (Vec3::new(lo.x, y0, lo.y), Vec3::new(hi.x, y1, hi.y))
            }
            Self::CatmullRomSpline3d {
                control_points,
                width,
                falloff,
            } => {
                if control_points.is_empty() {
                    return (Vec3::ZERO, Vec3::ZERO);
                }
                let mut lo = Vec3::splat(f32::INFINITY);
                let mut hi = Vec3::splat(f32::NEG_INFINITY);
                for &p in control_points {
                    lo = lo.min(p);
                    hi = hi.max(p);
                }
                let pad = width.abs() * 0.5 + falloff.abs();
                (lo - Vec3::splat(pad), hi + Vec3::splat(pad))
            }
        }
    }

    /// Canonical anchor point in world space (used to pick a single owner chunk for `SpawnPrefab`).
    #[must_use]
    pub fn anchor_point(&self) -> Vec3 {
        match self {
            Self::Box3d { center, .. }
            | Self::Sphere { center, .. }
            | Self::Cylinder { center, .. } => *center,
            Self::Polygon2dExtruded {
                points,
                min_y,
                max_y,
            } => {
                if points.is_empty() {
                    return Vec3::new(0.0, (*min_y + *max_y) * 0.5, 0.0);
                }
                let sum = points
                    .iter()
                    .fold(Vec2::ZERO, |acc, &[x, z]| acc + Vec2::new(x, z));
                let c = sum / (points.len() as f32);
                Vec3::new(c.x, (*min_y + *max_y) * 0.5, c.y)
            }
            Self::CatmullRomSpline3d { control_points, .. } => {
                control_points.first().copied().unwrap_or(Vec3::ZERO)
            }
        }
    }

    /// Evaluate normalized XZ influence weight in `[0.0, 1.0]` with `falloff` metres.
    #[must_use]
    pub fn weight_xz(&self, x: f32, z: f32, falloff: f32) -> f32 {
        let dist = self.signed_distance_xz(Vec2::new(x, z));
        if dist <= 0.0 {
            1.0
        } else if falloff > 0.0 && dist < falloff {
            let t = 1.0 - (dist / falloff);
            t * t * (3.0 - 2.0 * t)
        } else {
            0.0
        }
    }

    /// Signed distance on the XZ plane (`<= 0` inside).
    #[must_use]
    pub fn signed_distance_xz(&self, p: Vec2) -> f32 {
        match self {
            Self::Box3d {
                center,
                half_extents,
            } => {
                let d = (p - Vec2::new(center.x, center.z)).abs()
                    - Vec2::new(half_extents.x.abs(), half_extents.z.abs());
                d.max(Vec2::ZERO).length() + d.x.max(d.y).min(0.0)
            }
            Self::Sphere { center, radius } | Self::Cylinder { center, radius, .. } => {
                (p - Vec2::new(center.x, center.z)).length() - radius.abs()
            }
            Self::Polygon2dExtruded { points, .. } => signed_distance_polygon_2d(p, points),
            Self::CatmullRomSpline3d {
                control_points,
                width,
                ..
            } => distance_to_polyline_xz(p, control_points) - width.abs() * 0.5,
        }
    }

    /// Signed distance in 3D (`<= 0` inside).
    #[must_use]
    pub fn signed_distance_3d(&self, p: Vec3) -> f32 {
        match self {
            Self::Box3d {
                center,
                half_extents,
            } => {
                let d = (p - *center).abs() - half_extents.abs();
                d.max(Vec3::ZERO).length() + d.x.max(d.y).max(d.z).min(0.0)
            }
            Self::Sphere { center, radius } => (p - *center).length() - radius.abs(),
            Self::Cylinder {
                center,
                radius,
                half_height,
            } => {
                let dxz = Vec2::new(p.x - center.x, p.z - center.z).length() - radius.abs();
                let dy = (p.y - center.y).abs() - half_height.abs();
                Vec2::new(dxz.max(0.0), dy.max(0.0)).length() + dxz.max(dy).min(0.0)
            }
            Self::Polygon2dExtruded {
                points,
                min_y,
                max_y,
            } => {
                let dxz = signed_distance_polygon_2d(Vec2::new(p.x, p.z), points);
                let y0 = min_y.min(*max_y);
                let y1 = min_y.max(*max_y);
                let dy = if p.y < y0 {
                    y0 - p.y
                } else if p.y > y1 {
                    p.y - y1
                } else {
                    -(p.y - y0).min(y1 - p.y)
                };
                if dxz > 0.0 && dy > 0.0 {
                    Vec2::new(dxz, dy).length()
                } else {
                    dxz.max(dy)
                }
            }
            Self::CatmullRomSpline3d {
                control_points,
                width,
                ..
            } => distance_to_polyline_3d(p, control_points) - width.abs() * 0.5,
        }
    }
}

/// Operation applied by a [`RegionStamp`] (`PG-2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StampOp {
    Flatten {
        target_y: f32,
        #[serde(default)]
        falloff: f32,
    },
    AddHeight {
        delta: f32,
        #[serde(default)]
        falloff: f32,
    },
    Ramp {
        start: Vec3,
        end: Vec3,
        width: f32,
    },
    SdfCarve,
    SdfUnion,
    PaintMaterial {
        material_id: u16,
    },
    ClearScatter {
        #[serde(default)]
        tags: Vec<String>,
    },
    OverrideDensity {
        tag: String,
        multiplier: f32,
    },
    SpawnPrefab {
        prefab: String,
        #[serde(default)]
        local_offset: Vec3,
        #[serde(default = "default_quat_identity")]
        rotation: Quat,
    },
    RunGenerator {
        generator_slug: String,
        #[serde(default)]
        seed_offset: u64,
    },
}

/// One spatial modifier entry in a `.region.ron` file (`PG-2`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionStamp {
    pub key: String,
    #[serde(default)]
    pub priority: i32,
    pub shape: StampShape,
    pub op: StampOp,
}

impl RegionStamp {
    /// Conservative world AABB including operation falloff / ramp endpoints.
    #[must_use]
    pub fn world_aabb(&self) -> (Vec3, Vec3) {
        let (mut lo, mut hi) = self.shape.world_aabb();
        match &self.op {
            StampOp::Flatten { falloff, .. } | StampOp::AddHeight { falloff, .. } => {
                let f = falloff.abs();
                lo.x -= f;
                lo.z -= f;
                hi.x += f;
                hi.z += f;
            }
            StampOp::Ramp { start, end, width } => {
                let hw = width.abs() * 0.5;
                lo = lo.min(start.min(*end) - Vec3::new(hw, 0.0, hw));
                hi = hi.max(start.max(*end) + Vec3::new(hw, 0.0, hw));
            }
            _ => {}
        }
        (lo, hi)
    }

    #[must_use]
    pub fn chunk_range(&self, chunk_size: f32) -> ChunkRange {
        let (lo, hi) = self.world_aabb();
        ChunkRange::from_world_aabb(lo, hi, chunk_size)
    }
}

/// Top-level `.region.ron` definition (`PG-2`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RegionDef {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub stamps: Vec<RegionStamp>,
}

fn signed_distance_polygon_2d(p: Vec2, pts: &[[f32; 2]]) -> f32 {
    if pts.len() < 3 {
        return f32::INFINITY;
    }
    let mut d2 = f32::INFINITY;
    let mut inside = false;
    let n = pts.len();
    for i in 0..n {
        let a = Vec2::from_array(pts[i]);
        let b = Vec2::from_array(pts[(i + 1) % n]);
        let e = b - a;
        let w = p - a;
        let len_sq = e.length_squared();
        let proj = if len_sq > 0.0 {
            (w.dot(e) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let closest = w - e * proj;
        d2 = d2.min(closest.length_squared());

        let cond_y = (a.y > p.y) != (b.y > p.y);
        if cond_y {
            let x_cross = a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y);
            if p.x < x_cross {
                inside = !inside;
            }
        }
    }
    let dist = d2.sqrt();
    if inside { -dist } else { dist }
}

fn distance_to_polyline_xz(p: Vec2, pts: &[Vec3]) -> f32 {
    if pts.is_empty() {
        return f32::INFINITY;
    }
    if pts.len() == 1 {
        return p.distance(Vec2::new(pts[0].x, pts[0].z));
    }
    let mut best = f32::INFINITY;
    for w in pts.windows(2) {
        let a = Vec2::new(w[0].x, w[0].z);
        let b = Vec2::new(w[1].x, w[1].z);
        let ab = b - a;
        let len_sq = ab.length_squared();
        let t = if len_sq > 0.0 {
            ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        best = best.min(p.distance(a + ab * t));
    }
    best
}

fn distance_to_polyline_3d(p: Vec3, pts: &[Vec3]) -> f32 {
    if pts.is_empty() {
        return f32::INFINITY;
    }
    if pts.len() == 1 {
        return p.distance(pts[0]);
    }
    let mut best = f32::INFINITY;
    for w in pts.windows(2) {
        let a = w[0];
        let b = w[1];
        let ab = b - a;
        let len_sq = ab.length_squared();
        let t = if len_sq > 0.0 {
            ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        best = best.min(p.distance(a + ab * t));
    }
    best
}
