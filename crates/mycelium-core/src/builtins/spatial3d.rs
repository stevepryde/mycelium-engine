//! Built-in 3D spatial collision (`collider3d`) and walkable floor
//! (`walk_surface`) components, plus the derived Rust spatial broadphase
//! backing `raycast3d`, `ground_height`, `move_capsule` and `overlap_sphere`.

use std::collections::HashMap;

use sgl_core::math::{Mat4, Quat, Vec3};
use sgl_physics::{
    ALL_LAYERS, Collider, ColliderKind, ColliderSet, Convex, MoverConfig, MoverSettings, Shape,
    World as PhysicsWorld, overlaps, ray, slide,
};

use crate::value::{EntityId, FieldType, Value};
use crate::world::{State, TransformCache, World};
use crate::RecordDef;

/// Built-in 3D collision shape component name.
pub const COLLIDER3D: &str = "collider3d";
/// Built-in 3D walkable surface component name.
pub const WALK_SURFACE: &str = "walk_surface";

/// Spatial hash cell size in metres for the 3D broadphase grids.
const BROADPHASE_CELL_SIZE: f32 = 4.0;
/// Skin width left between a sliding capsule and solid surfaces (metres).
const CAPSULE_SKIN: f32 = 0.005;
/// Binary search iterations used when clamping horizontal motion against
/// `walk_surface.ceiling_y` passages.
const CEILING_CLAMP_STEPS: usize = 16;

/// Result of [`World::raycast3d`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Raycast3dHit {
    pub hit: bool,
    pub entity: Option<EntityId>,
    pub point: (f64, f64, f64),
    pub normal: (f64, f64, f64),
    pub distance: f64,
}

impl Raycast3dHit {
    pub const MISS: Self = Self {
        hit: false,
        entity: None,
        point: (0.0, 0.0, 0.0),
        normal: (0.0, 0.0, 0.0),
        distance: 0.0,
    };
}

/// Result of [`World::ground_height`].
#[derive(Clone, Debug, PartialEq)]
pub struct GroundHit {
    pub supported: bool,
    pub y: f64,
    pub normal: (f64, f64, f64),
    pub material: String,
    pub entity: Option<EntityId>,
    pub ceiling_y: f64,
}

impl GroundHit {
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            y: 0.0,
            normal: (0.0, 1.0, 0.0),
            material: String::new(),
            entity: None,
            ceiling_y: 0.0,
        }
    }
}

/// Result of [`World::move_capsule`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveCapsuleResult {
    pub position: (f64, f64, f64),
    pub hit_wall: bool,
    pub hit_floor: bool,
    pub hit_ceiling: bool,
    pub blocker: Option<EntityId>,
}

/// Declare the built-in `collider3d` and `walk_surface` components.
pub(crate) fn declare(world: &mut World) {
    let defs = [
        RecordDef::builtin(
            COLLIDER3D,
            "A 3D collision volume placed by the entity's world `transform3d`. `shape` is \"box\", \"sphere\", \"capsule\", or \"convex\" (1..=16 local `Vec3` vertices in `points`). A `trigger` reports overlaps without blocking movement or raycasts.",
            vec![
                ("shape", FieldType::Str, Value::Str("box".into())),
                ("size", FieldType::Vec3, Value::Vec3(1.0, 1.0, 1.0)),
                ("radius", FieldType::Float, Value::Float(0.5)),
                ("height", FieldType::Float, Value::Float(1.8)),
                ("offset", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("layer", FieldType::Int, Value::Int(1)),
                ("trigger", FieldType::Bool, Value::Bool(false)),
                ("active", FieldType::Bool, Value::Bool(true)),
                (
                    "points",
                    FieldType::List(Box::new(FieldType::Vec3)),
                    Value::List(Vec::new()),
                ),
            ],
        ),
        RecordDef::builtin(
            WALK_SURFACE,
            "A 3D walkable surface for `ground_height`, `raycast3d`, `overlap_sphere`, and crouch ceiling clearance checks. `shape` is \"box\", \"circle\", or \"ramp\".",
            vec![
                ("shape", FieldType::Str, Value::Str("box".into())),
                ("size", FieldType::Vec3, Value::Vec3(4.0, 0.2, 4.0)),
                ("radius", FieldType::Float, Value::Float(2.0)),
                ("offset", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("slope_normal", FieldType::Vec3, Value::Vec3(0.0, 1.0, 0.0)),
                ("ceiling_y", FieldType::Float, Value::Float(0.0)),
                ("material", FieldType::Str, Value::Str("stone".into())),
                ("layer", FieldType::Int, Value::Int(1)),
                ("active", FieldType::Bool, Value::Bool(true)),
            ],
        ),
    ];
    for def in defs {
        world
            .declare_component(def.with_replicated(true))
            .expect("built-in 3D spatial components are valid and declared once");
    }
}

/// Convert a signed Nybl bitmask argument to an `sgl_physics` layer mask.
/// `mask <= 0` means all layers (`!0u32`).
#[inline]
pub(crate) fn query_mask(mask: i64) -> u32 {
    if mask <= 0 {
        ALL_LAYERS
    } else {
        mask as u32
    }
}

#[inline]
fn entity_layer(layer: i64) -> u32 {
    if layer <= 0 { 0 } else { layer as u32 }
}

/// An oriented box kept for exact local-space ray intersection.
#[derive(Clone, Copy, Debug)]
struct OrientedBox {
    inv_mat: Mat4,
    normal_mat: Mat4,
    local_half: Vec3,
}

impl OrientedBox {
    fn from_transform(mat: Mat4, offset: Vec3, local_half: Vec3) -> Option<Self> {
        let box_mat = mat * Mat4::from_translation(offset);
        let det = box_mat.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_mat = box_mat.inverse();
        let normal_mat = inv_mat.transpose();
        Some(Self {
            inv_mat,
            normal_mat,
            local_half,
        })
    }

    /// Exact ray-vs-OBB intersection along `origin + t * motion`, `t in [0, 1]`.
    /// Returns `(t, unit_world_normal)` when approaching a face from outside or on it.
    fn raycast(&self, origin: Vec3, motion: Vec3) -> Option<(f32, Vec3)> {
        let lo = self.inv_mat.transform_point3(origin);
        let ld = self.inv_mat.transform_vector3(motion);
        let h = self.local_half;
        let eps = 1e-5 * h.x.max(h.y).max(h.z).max(1.0);

        // Strictly inside (deeper than surface rounding) passes through, matching `sgl_physics::ray`.
        if lo.x.abs() < h.x - eps && lo.y.abs() < h.y - eps && lo.z.abs() < h.z - eps {
            return None;
        }

        let mut t_min = 0.0f32;
        let mut t_max = 1.0f32;
        let mut hit_axis: Option<usize> = None;
        let mut hit_sign = 0.0f32;

        // Tie order: y, x, z (matches sgl_physics::TIE_ORDER).
        for axis in [1usize, 0, 2] {
            let o = vec3_axis(lo, axis);
            let d = vec3_axis(ld, axis);
            let extent = vec3_axis(h, axis);
            if d == 0.0 {
                if o < -extent || o > extent {
                    return None;
                }
                continue;
            }
            let inv_d = 1.0 / d;
            let (t_enter, t_exit, sign) = if d > 0.0 {
                ((-extent - o) * inv_d, (extent - o) * inv_d, -1.0f32)
            } else {
                ((extent - o) * inv_d, (-extent - o) * inv_d, 1.0f32)
            };
            if t_enter > t_min || (t_enter == t_min && hit_axis.is_none() && t_enter >= -eps) {
                t_min = t_enter;
                hit_axis = Some(axis);
                hit_sign = sign;
            }
            if t_exit < t_max {
                t_max = t_exit;
            }
            if t_min > t_max {
                return None;
            }
        }

        let axis = hit_axis?;
        if t_min < -eps || t_min > 1.0 {
            return None;
        }
        let local_normal = match axis {
            0 => Vec3::new(hit_sign, 0.0, 0.0),
            1 => Vec3::new(0.0, hit_sign, 0.0),
            _ => Vec3::new(0.0, 0.0, hit_sign),
        };
        let world_normal = self.normal_mat.transform_vector3(local_normal).normalize_or_zero();
        if world_normal == Vec3::ZERO || world_normal.dot(motion) >= 0.0 {
            return None;
        }
        Some((t_min.clamp(0.0, 1.0), world_normal))
    }
}

#[derive(Clone, Copy, Debug)]
enum WalkSurfaceKind {
    /// Axis-aligned horizontal box top face.
    AxisBox { center: Vec3, half: Vec3 },
    /// Rotated/sheared box top face.
    OrientedBox {
        box_mat: Mat4,
        inv_mat: Mat4,
        normal_mat: Mat4,
        local_half: Vec3,
        world_normal: Vec3,
    },
    /// Horizontal circular disc / cylindrical pad.
    Circle {
        center: Vec3,
        radius: f32,
        half_y: f32,
    },
    /// Sloped ramp plane over a local box XZ footprint.
    Ramp {
        box_mat: Mat4,
        inv_mat: Mat4,
        normal_mat: Mat4,
        local_half_x: f32,
        local_half_z: f32,
        local_thickness: f32,
        local_normal: Vec3,
        world_normal: Vec3,
    },
}

#[derive(Clone, Debug)]
struct WalkSurfaceEntry {
    entity: EntityId,
    layers: u32,
    material: String,
    ceiling_y: f64,
    kind: WalkSurfaceKind,
}

impl WalkSurfaceEntry {
    /// Evaluate surface height and unit normal at `(x, z)` if `(x, z)` lies within `radius`
    /// of this surface's horizontal footprint.
    fn support_at(&self, x: f64, z: f64, radius: f64) -> Option<(f64, Vec3)> {
        let r = radius.max(0.0);
        match self.kind {
            WalkSurfaceKind::AxisBox { center, half } => {
                let dx = ((x - f64::from(center.x)).abs() - f64::from(half.x)).max(0.0);
                let dz = ((z - f64::from(center.z)).abs() - f64::from(half.z)).max(0.0);
                if dx * dx + dz * dz <= r * r {
                    Some((f64::from(center.y) + f64::from(half.y), Vec3::Y))
                } else {
                    None
                }
            }
            WalkSurfaceKind::OrientedBox {
                box_mat,
                inv_mat,
                local_half,
                world_normal,
                ..
            } => {
                // Solve the exact intersection of the world vertical line (x, t, z)
                // with the box's local top face plane y = local_half.y.
                let o = inv_mat.transform_point3(Vec3::new(x as f32, 0.0, z as f32));
                let d = inv_mat.transform_vector3(Vec3::Y);
                if world_normal.y <= 1e-4 || d.y.abs() <= 1e-6 {
                    return None;
                }
                let t = (local_half.y - o.y) / d.y;
                let p = o + d * t;
                let cx = p.x.clamp(-local_half.x, local_half.x);
                let cz = p.z.clamp(-local_half.z, local_half.z);
                let wp = box_mat.transform_point3(Vec3::new(cx, local_half.y, cz));
                let inside = p.x.abs() <= local_half.x + 1e-5 && p.z.abs() <= local_half.z + 1e-5;
                if !inside {
                    let dx = x - f64::from(wp.x);
                    let dz = z - f64::from(wp.z);
                    if dx * dx + dz * dz > r * r {
                        return None;
                    }
                }
                Some((f64::from(wp.y), world_normal))
            }
            WalkSurfaceKind::Circle {
                center,
                radius: surf_r,
                half_y,
            } => {
                let dx = x - f64::from(center.x);
                let dz = z - f64::from(center.z);
                let reach = f64::from(surf_r) + r;
                if dx * dx + dz * dz <= reach * reach {
                    Some((f64::from(center.y) + f64::from(half_y), Vec3::Y))
                } else {
                    None
                }
            }
            WalkSurfaceKind::Ramp {
                box_mat,
                inv_mat,
                local_half_x,
                local_half_z,
                local_normal,
                world_normal,
                ..
            } => {
                // Solve the exact intersection of the world vertical line (x, t, z)
                // with the ramp's local plane dot(local_normal, L(t)) = 0.
                let o = inv_mat.transform_point3(Vec3::new(x as f32, 0.0, z as f32));
                let d = inv_mat.transform_vector3(Vec3::Y);
                let denom = local_normal.dot(d);
                if world_normal.y <= 1e-4 || denom.abs() <= 1e-6 || local_normal.y.abs() <= 1e-6 {
                    return None;
                }
                let t = -local_normal.dot(o) / denom;
                let p = o + d * t;
                let cx = p.x.clamp(-local_half_x, local_half_x);
                let cz = p.z.clamp(-local_half_z, local_half_z);
                let cy = -(local_normal.x * cx + local_normal.z * cz) / local_normal.y;
                let wp = box_mat.transform_point3(Vec3::new(cx, cy, cz));
                let inside =
                    p.x.abs() <= local_half_x + 1e-5 && p.z.abs() <= local_half_z + 1e-5;
                if !inside {
                    let dx = x - f64::from(wp.x);
                    let dz = z - f64::from(wp.z);
                    if dx * dx + dz * dz > r * r {
                        return None;
                    }
                }
                Some((f64::from(wp.y), world_normal))
            }
        }
    }

    /// Exact raycast along `origin + t * motion`, `t in [0, 1]`.
    fn raycast(&self, origin: Vec3, motion: Vec3) -> Option<(f32, Vec3)> {
        match self.kind {
            WalkSurfaceKind::AxisBox { center, half } => {
                let col = [Collider::new(self.entity.0, Shape::Box { half }, center)];
                let hit = ray(origin, motion, &col[..], ALL_LAYERS).ok().flatten()?;
                Some((hit.t, hit.normal))
            }
            WalkSurfaceKind::OrientedBox {
                inv_mat,
                normal_mat,
                local_half,
                ..
            } => OrientedBox {
                inv_mat,
                normal_mat,
                local_half,
            }
            .raycast(origin, motion),
            WalkSurfaceKind::Circle {
                center,
                radius,
                half_y,
            } => raycast_capped_cylinder(origin, motion, center, radius, half_y),
            WalkSurfaceKind::Ramp {
                inv_mat,
                normal_mat,
                local_half_x,
                local_half_z,
                local_thickness,
                local_normal,
                ..
            } => raycast_ramp_prism(
                origin,
                motion,
                inv_mat,
                normal_mat,
                local_half_x,
                local_half_z,
                local_thickness,
                local_normal,
            ),
        }
    }

    /// Exact sphere overlap for `"circle"` walk surfaces (other shapes use `surfaces_broadphase`).
    fn overlaps_sphere_circle(&self, center: Vec3, radius: f32) -> Option<bool> {
        let WalkSurfaceKind::Circle {
            center: cyl_center,
            radius: cyl_r,
            half_y,
        } = self.kind
        else {
            return None;
        };
        let clamped_y = center.y.clamp(cyl_center.y - half_y, cyl_center.y + half_y);
        let dy = center.y - clamped_y;
        let dx = center.x - cyl_center.x;
        let dz = center.z - cyl_center.z;
        let dist_xz = (dx * dx + dz * dz).sqrt();
        let radial = (dist_xz - cyl_r).max(0.0);
        let dist_sq = radial * radial + dy * dy;
        Some(dist_sq < radius * radius)
    }
}

/// Derived 3D spatial broadphase cache on [`World`]. Never serialized;
/// invalidated whenever 3D transforms, `collider3d`, `walk_surface`, `enabled`,
/// or entity lifetimes change, and rebuilt lazily on the next spatial query.
pub(crate) struct Spatial3dCache {
    dirty: bool,
    /// Broadphase for active `collider3d` entities (keyed by `EntityId.0`).
    colliders: ColliderSet<Vec3>,
    /// Exact OBB metadata for rotated `collider3d` boxes (keyed by `EntityId.0`).
    oriented_boxes: HashMap<u64, OrientedBox>,
    /// Broadphase for active `walk_surface` entities (keyed by index into `surfaces`).
    surfaces_broadphase: ColliderSet<Vec3>,
    /// Metadata for active `walk_surface` entities, in ascending `EntityId` order.
    surfaces: Vec<WalkSurfaceEntry>,
    surfaces_min_y: f32,
    surfaces_max_y: f32,
}

impl Default for Spatial3dCache {
    fn default() -> Self {
        Self {
            dirty: true,
            colliders: ColliderSet::new(BROADPHASE_CELL_SIZE),
            oriented_boxes: HashMap::new(),
            surfaces_broadphase: ColliderSet::new(BROADPHASE_CELL_SIZE),
            surfaces: Vec::new(),
            surfaces_min_y: 0.0,
            surfaces_max_y: 0.0,
        }
    }
}

impl Spatial3dCache {
    pub(crate) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(crate) fn clear(&mut self) {
        self.dirty = true;
        self.colliders.clear();
        self.oriented_boxes.clear();
        self.surfaces_broadphase.clear();
        self.surfaces.clear();
        self.surfaces_min_y = 0.0;
        self.surfaces_max_y = 0.0;
    }

    /// Rebuild the derived broadphase indices if marked dirty.
    pub(crate) fn ensure_fresh(
        &mut self,
        state: &State,
        transforms: &mut TransformCache,
        effective_flags: &mut HashMap<EntityId, (bool, bool)>,
    ) {
        if !self.dirty {
            return;
        }
        self.colliders.clear();
        self.oriented_boxes.clear();
        self.surfaces_broadphase.clear();
        self.surfaces.clear();
        self.surfaces_min_y = f32::INFINITY;
        self.surfaces_max_y = f32::NEG_INFINITY;

        // `state.entities` is a `BTreeMap<EntityId, Entity>`, so iteration is
        // strictly deterministic in ascending `EntityId` order.
        for (&id, entity) in &state.entities {
            if entity.removing {
                continue;
            }
            let has_col = entity.components.contains_key(COLLIDER3D);
            let has_surf = entity.components.contains_key(WALK_SURFACE);
            if !has_col && !has_surf {
                continue;
            }
            if !effective_enabled_cached(state, effective_flags, id) {
                continue;
            }
            let (mat, _) = transforms.world_3d(state, id);

            if has_col
                && let Some(values) = entity.components.get(COLLIDER3D)
                && let Some((collider, obb)) = build_collider3d(id, values, mat)
            {
                if let Some(obb) = obb {
                    self.oriented_boxes.insert(id.0, obb);
                }
                self.colliders.insert(collider);
            }

            if has_surf
                && let Some(values) = entity.components.get(WALK_SURFACE)
                && let Some((entry, broadphase_shape, broadphase_center)) =
                    build_walk_surface(id, values, mat)
            {
                let index = self.surfaces.len() as u64;
                let half = broadphase_shape.half_extents();
                self.surfaces_min_y = self.surfaces_min_y.min(broadphase_center.y - half.y);
                self.surfaces_max_y = self.surfaces_max_y.max(broadphase_center.y + half.y);
                let col = Collider::new(index, broadphase_shape, broadphase_center)
                    .with_layers(entry.layers);
                self.surfaces_broadphase.insert(col);
                self.surfaces.push(entry);
            }
        }

        if self.surfaces.is_empty() {
            self.surfaces_min_y = 0.0;
            self.surfaces_max_y = 0.0;
        }
        self.dirty = false;
    }

    pub(crate) fn raycast3d(
        &self,
        origin: (f64, f64, f64),
        dir: (f64, f64, f64),
        max_dist: f64,
        mask: i64,
    ) -> Raycast3dHit {
        if !max_dist.is_finite() || max_dist <= 0.0 {
            return Raycast3dHit::MISS;
        }
        let Some((dx, dy, dz)) = normalize3(dir) else {
            return Raycast3dHit::MISS;
        };
        let mask_bits = query_mask(mask);
        let origin_f = Vec3::new(origin.0 as f32, origin.1 as f32, origin.2 as f32);
        let dir_f = Vec3::new(dx as f32, dy as f32, dz as f32);
        let motion_f = dir_f * (max_dist as f32);
        if !origin_f.is_finite() || !motion_f.is_finite() || motion_f == Vec3::ZERO {
            return Raycast3dHit::MISS;
        }

        let pad = ray_broadphase_pad(origin_f, motion_f);
        let mut best: Option<(f32, EntityId, Vec3)> = None;
        let mut consider = |t: f32, entity: EntityId, normal: Vec3| {
            if !t.is_finite() || !(0.0..=1.0).contains(&t) || !normal.is_finite() {
                return;
            }
            let better = match best {
                None => true,
                Some((best_t, best_id, _)) => {
                    t < best_t || (t == best_t && entity < best_id)
                }
            };
            if better {
                best = Some((t, entity, normal));
            }
        };

        // 1. Solid `collider3d` candidates along the ray.
        let _ = self
            .colliders
            .colliders_along(origin_f - pad, origin_f + pad, motion_f, &mut |collider| {
                if collider.kind == ColliderKind::Sensor || (collider.layers & mask_bits) == 0 {
                    return;
                }
                let entity = EntityId(collider.id);
                if let Some(obb) = self.oriented_boxes.get(&collider.id) {
                    if let Some((t, normal)) = obb.raycast(origin_f, motion_f) {
                        consider(t, entity, normal);
                    }
                } else if let Ok(Some(hit)) =
                    ray(origin_f, motion_f, &[*collider][..], mask_bits)
                {
                    consider(hit.t, entity, hit.normal);
                }
            });

        // 2. `walk_surface` candidates along the ray.
        let _ = self.surfaces_broadphase.colliders_along(
            origin_f - pad,
            origin_f + pad,
            motion_f,
            &mut |collider| {
                if (collider.layers & mask_bits) == 0 {
                    return;
                }
                let Some(entry) = self.surfaces.get(collider.id as usize) else {
                    return;
                };
                if let Some((t, normal)) = entry.raycast(origin_f, motion_f) {
                    consider(t, entry.entity, normal);
                }
            },
        );

        let Some((t, entity, normal)) = best else {
            return Raycast3dHit::MISS;
        };
        let distance = f64::from(t) * max_dist;
        let point = (
            origin.0 + dx * distance,
            origin.1 + dy * distance,
            origin.2 + dz * distance,
        );
        Raycast3dHit {
            hit: true,
            entity: Some(entity),
            point,
            normal: (
                f64::from(normal.x),
                f64::from(normal.y),
                f64::from(normal.z),
            ),
            distance,
        }
    }

    pub(crate) fn ground_height(
        &self,
        x: f64,
        y: f64,
        z: f64,
        radius: f64,
        max_step_up: f64,
    ) -> GroundHit {
        if self.surfaces.is_empty() {
            return GroundHit::unsupported();
        }
        let r = radius.max(0.0);
        let max_y = y + max_step_up;
        let query_min = Vec3::new(
            (x - r) as f32,
            self.surfaces_min_y - 1.0,
            (z - r) as f32,
        );
        let query_max = Vec3::new(
            (x + r) as f32,
            (max_y as f32).min(self.surfaces_max_y) + 1.0,
            (z + r) as f32,
        );
        if query_min.y > query_max.y || !query_min.is_finite() || !query_max.is_finite() {
            return GroundHit::unsupported();
        }

        let mut best: Option<(f64, EntityId, Vec3, usize)> = None;
        let _ = self
            .surfaces_broadphase
            .colliders_near(query_min, query_max, &mut |collider| {
                let idx = collider.id as usize;
                let Some(entry) = self.surfaces.get(idx) else {
                    return;
                };
                let Some((surf_y, normal)) = entry.support_at(x, z, r) else {
                    return;
                };
                if surf_y > max_y + 1e-5 {
                    return;
                }
                let better = match best {
                    None => true,
                    Some((best_y, best_id, _, _)) => {
                        surf_y > best_y || (surf_y == best_y && entry.entity < best_id)
                    }
                };
                if better {
                    best = Some((surf_y, entry.entity, normal, idx));
                }
            });

        let Some((surf_y, entity, normal, idx)) = best else {
            return GroundHit::unsupported();
        };
        let entry = &self.surfaces[idx];
        GroundHit {
            supported: true,
            y: surf_y,
            normal: (
                f64::from(normal.x),
                f64::from(normal.y),
                f64::from(normal.z),
            ),
            material: entry.material.clone(),
            entity: Some(entity),
            ceiling_y: entry.ceiling_y,
        }
    }

    pub(crate) fn move_capsule(
        &self,
        pos: (f64, f64, f64),
        delta: (f64, f64, f64),
        radius: f64,
        height: f64,
        mask: i64,
    ) -> MoveCapsuleResult {
        let mask_bits = query_mask(mask);
        let r = radius.max(0.0) as f32;
        let h = height.max(0.0) as f32;
        let half_y = h * 0.5;
        let start_foot = Vec3::new(pos.0 as f32, pos.1 as f32, pos.2 as f32);
        let delta_v = Vec3::new(delta.0 as f32, delta.1 as f32, delta.2 as f32);
        if !start_foot.is_finite() || !delta_v.is_finite() {
            return MoveCapsuleResult {
                position: pos,
                hit_wall: false,
                hit_floor: false,
                hit_ceiling: false,
                blocker: None,
            };
        }

        let body = Shape::Capsule {
            half_axis: Vec3::new(0.0, (half_y - r).max(0.0), 0.0),
            radius: r,
        };
        let start_center = start_foot + Vec3::new(0.0, half_y, 0.0);
        let config = MoverConfig::new(MoverSettings {
            up: Vec3::Y,
            skin: CAPSULE_SKIN,
            snap_distance: 0.0,
            normal_threshold: 0.7,
            block_epsilon: 1e-4,
        });

        let (moved, contacts) = slide(
            &body,
            start_center,
            delta_v,
            &self.colliders,
            mask_bits,
            &config,
        )
        .unwrap_or_default();

        let mut dest = (
            pos.0 + f64::from(moved.x),
            pos.1 + f64::from(moved.y),
            pos.2 + f64::from(moved.z),
        );
        let hit_wall = contacts.wall && contacts.last_wall_normal.y.abs() < 0.7;
        let hit_floor = contacts.floor;
        let mut hit_ceiling =
            contacts.ceiling || (contacts.wall && contacts.last_wall_normal.y < -0.5);
        let mut blocker = contacts
            .last_wall_id
            .or(contacts.last_ceiling_id)
            .or_else(|| {
                (contacts.floor || contacts.down_blocked)
                    .then_some(contacts.last_floor_id)
                    .flatten()
            })
            .map(EntityId);

        // Enforce crouch ceiling clearances from active `walk_surface` entries with `ceiling_y > 0.0`.
        if !self.surfaces.is_empty()
            && height > 0.0
            && let Some((clamped, ceil_blocker)) =
                self.enforce_walk_surface_ceilings(pos, dest, radius.max(0.0), height, mask_bits)
        {
            dest = clamped;
            hit_ceiling = true;
            if blocker.is_none() {
                blocker = Some(ceil_blocker);
            }
        }

        MoveCapsuleResult {
            position: dest,
            hit_wall,
            hit_floor,
            hit_ceiling,
            blocker,
        }
    }

    /// Check active `walk_surface` `ceiling_y > 0.0` clearances along `start -> dest`.
    /// Returns `Some((clamped_dest, blocker_entity))` when a ceiling constraint was hit.
    fn enforce_walk_surface_ceilings(
        &self,
        start: (f64, f64, f64),
        mut dest: (f64, f64, f64),
        radius: f64,
        height: f64,
        mask_bits: u32,
    ) -> Option<((f64, f64, f64), EntityId)> {
        let min_x = start.0.min(dest.0) - radius;
        let max_x = start.0.max(dest.0) + radius;
        let min_z = start.2.min(dest.2) - radius;
        let max_z = start.2.max(dest.2) + radius;
        let query_min = Vec3::new(min_x as f32, self.surfaces_min_y - 1.0, min_z as f32);
        let query_max = Vec3::new(max_x as f32, self.surfaces_max_y + 1.0, max_z as f32);

        let mut candidates: Vec<usize> = Vec::new();
        let _ = self
            .surfaces_broadphase
            .colliders_near(query_min, query_max, &mut |collider| {
                if (collider.layers & mask_bits) == 0 {
                    return;
                }
                let idx = collider.id as usize;
                if let Some(entry) = self.surfaces.get(idx)
                    && entry.ceiling_y > 0.0
                {
                    candidates.push(idx);
                }
            });
        if candidates.is_empty() {
            return None;
        }
        candidates.sort_unstable();
        candidates.dedup();

        // Returns `Some((ceiling_y, surface_y, entity))` of the lowest violating ceiling at `(x, y, z)`.
        let violating_ceiling = |x: f64, y: f64, z: f64, ref_low_y: f64| -> Option<(f64, f64, EntityId)> {
            let mut worst: Option<(f64, f64, EntityId)> = None;
            for &idx in &candidates {
                let entry = &self.surfaces[idx];
                let Some((surf_y, _)) = entry.support_at(x, z, radius) else {
                    continue;
                };
                if entry.ceiling_y <= surf_y {
                    continue;
                }
                // Only apply this surface's ceiling when the capsule is in the
                // vertical space below `ceiling_y` and at/above the surface.
                if ref_low_y >= entry.ceiling_y || surf_y > y.max(start.1) + height {
                    continue;
                }
                if y + height > entry.ceiling_y {
                    let tighter = match worst {
                        None => true,
                        Some((best_cy, _, best_id)) => {
                            entry.ceiling_y < best_cy
                                || (entry.ceiling_y == best_cy && entry.entity < best_id)
                        }
                    };
                    if tighter {
                        worst = Some((entry.ceiling_y, surf_y, entry.entity));
                    }
                }
            }
            worst
        };

        let mut hit_blocker: Option<EntityId> = None;
        let ref_low_y = start.1.min(dest.1);

        // 1. Check whether horizontal travel enters a crouch-only passage where the
        // capsule cannot stand (`ceiling_y - height < foot_y`).
        let dx = dest.0 - start.0;
        let dz = dest.2 - start.2;
        let horiz_dist = (dx * dx + dz * dz).sqrt();
        if horiz_dist > 1e-9 {
            // Sample along the swept horizontal path so a large step cannot skip over a narrow low passage.
            let samples = ((horiz_dist / radius.max(0.25)).ceil() as usize).clamp(1, 64);
            let mut blocked_sample_t: Option<f64> = None;
            for s in 1..=samples {
                let t = s as f64 / samples as f64;
                let px = start.0 + dx * t;
                let py = start.1 + (dest.1 - start.1) * t;
                let pz = start.2 + dz * t;
                if let Some((cy, surf_y, entity)) = violating_ceiling(px, py, pz, start.1.min(py))
                    && cy - height < surf_y.max(start.1)
                {
                    blocked_sample_t = Some(t);
                    hit_blocker = Some(entity);
                    break;
                }
            }

            if let Some(upper_t) = blocked_sample_t {
                // If start itself wasn't already inside a crouch-only ceiling, binary-search
                // the furthest clear point along the horizontal move and try axis sliding.
                let start_blocked = violating_ceiling(start.0, start.1, start.2, start.1)
                    .is_some_and(|(cy, surf_y, _)| cy - height < surf_y.max(start.1));
                if !start_blocked {
                    let mut lo = 0.0f64;
                    let mut hi = upper_t;
                    for _ in 0..CEILING_CLAMP_STEPS {
                        let mid = 0.5 * (lo + hi);
                        let px = start.0 + dx * mid;
                        let py = start.1 + (dest.1 - start.1) * mid;
                        let pz = start.2 + dz * mid;
                        let blocked = violating_ceiling(px, py, pz, start.1.min(py))
                            .is_some_and(|(cy, surf_y, _)| cy - height < surf_y.max(start.1));
                        if blocked {
                            hi = mid;
                        } else {
                            lo = mid;
                        }
                    }
                    let mut best_x = start.0 + dx * lo;
                    let mut best_z = start.2 + dz * lo;
                    // Try sliding along the remaining X or Z component independently.
                    let rem_x = dest.0 - best_x;
                    if rem_x.abs() > 1e-6 {
                        let slide_blocked = violating_ceiling(dest.0, dest.1, best_z, ref_low_y)
                            .is_some_and(|(cy, surf_y, _)| cy - height < surf_y.max(start.1));
                        if !slide_blocked {
                            best_x = dest.0;
                        }
                    }
                    let rem_z = dest.2 - best_z;
                    if rem_z.abs() > 1e-6 {
                        let slide_blocked = violating_ceiling(best_x, dest.1, dest.2, ref_low_y)
                            .is_some_and(|(cy, surf_y, _)| cy - height < surf_y.max(start.1));
                        if !slide_blocked {
                            best_z = dest.2;
                        }
                    }
                    dest.0 = best_x;
                    dest.2 = best_z;
                }
            }
        }

        // 2. Vertical clearance check at the resulting destination (e.g., jumping under a ceiling).
        if let Some((cy, surf_y, entity)) = violating_ceiling(dest.0, dest.1, dest.2, start.1.min(dest.1)) {
            let max_foot_y = cy - height;
            if max_foot_y >= surf_y.min(start.1) {
                dest.1 = dest.1.min(max_foot_y);
            } else {
                // Standing inside a low ceiling: prevent rising higher without sinking into the floor.
                dest.1 = dest.1.min(start.1);
            }
            if hit_blocker.is_none() {
                hit_blocker = Some(entity);
            }
        }

        hit_blocker.map(|entity| (dest, entity))
    }

    pub(crate) fn overlap_sphere(
        &self,
        center: (f64, f64, f64),
        radius: f64,
        mask: i64,
    ) -> Vec<EntityId> {
        if !radius.is_finite() || radius < 0.0 {
            return Vec::new();
        }
        let center_v = Vec3::new(center.0 as f32, center.1 as f32, center.2 as f32);
        let r = radius as f32;
        if !center_v.is_finite() || !r.is_finite() {
            return Vec::new();
        }
        let mask_bits = query_mask(mask);
        let ball = Shape::Ball { radius: r };
        let mut ids: Vec<EntityId> = Vec::new();

        // 1. Active `collider3d` entities (both solid and trigger).
        if let Ok(found) = overlaps(&ball, center_v, &self.colliders, mask_bits) {
            ids.extend(found.into_iter().map(|c| EntityId(c.id)));
        }

        // 2. Active `walk_surface` entities.
        if let Ok(found) = overlaps(&ball, center_v, &self.surfaces_broadphase, mask_bits) {
            for col in found {
                let Some(entry) = self.surfaces.get(col.id as usize) else {
                    continue;
                };
                if let Some(inside) = entry.overlaps_sphere_circle(center_v, r) {
                    if inside {
                        ids.push(entry.entity);
                    }
                } else {
                    ids.push(entry.entity);
                }
            }
        }

        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

/// Build an `sgl_physics::Collider<Vec3>` (and optional `OrientedBox` for exact OBB raycasts)
/// from an entity's `collider3d` field values and world matrix.
/// Field order matches `declare`:
/// 0: shape, 1: size, 2: radius, 3: height, 4: offset, 5: layer, 6: trigger, 7: active, 8: points.
fn build_collider3d(
    id: EntityId,
    values: &[Value],
    mat: Mat4,
) -> Option<(Collider<Vec3>, Option<OrientedBox>)> {
    let active = values.get(7)?.as_bool()?;
    if !active {
        return None;
    }
    let shape_name = values.first()?.as_str()?;
    let size = values.get(1)?.as_vec3()?;
    let radius = values.get(2)?.as_f64()?;
    let height = values.get(3)?.as_f64()?;
    let offset = values.get(4)?.as_vec3()?;
    let layer = entity_layer(values.get(5)?.as_i64()?);
    let trigger = values.get(6)?.as_bool()?;

    let local_offset = Vec3::new(offset.0 as f32, offset.1 as f32, offset.2 as f32);
    let mut center = mat.transform_point3(local_offset);
    if !center.is_finite() {
        return None;
    }

    let (sx, sy, sz) = matrix_scales(mat)?;
    let kind = if trigger {
        ColliderKind::Sensor
    } else {
        ColliderKind::Solid
    };

    let (shape, obb) = match shape_name {
        "box" => {
            let lhx = (size.0.abs() * 0.5) as f32;
            let lhy = (size.1.abs() * 0.5) as f32;
            let lhz = (size.2.abs() * 0.5) as f32;
            let half = Vec3::new(lhx * sx, lhy * sy, lhz * sz);
            if !half.is_finite() || half == Vec3::ZERO {
                return None;
            }
            if is_axis_aligned(mat, sx, sy, sz) {
                (Shape::Box { half }, None)
            } else {
                let corners = box_world_corners(mat, lhx, lhy, lhz)?;
                let obb = OrientedBox::from_transform(mat, local_offset, Vec3::new(lhx, lhy, lhz));
                (Shape::Convex(Convex::hull(&corners, Quat::IDENTITY)), obb)
            }
        }
        "sphere" => {
            let r = (radius as f32) * sx.max(sy).max(sz);
            if !r.is_finite() || r <= 0.0 {
                return None;
            }
            (Shape::Ball { radius: r }, None)
        }
        "capsule" => {
            let r = (radius as f32) * sx.max(sz);
            let total_h = (height as f32) * sy;
            if !r.is_finite() || r <= 0.0 || !total_h.is_finite() || total_h < 0.0 {
                return None;
            }
            let half_seg = (total_h * 0.5 - r).max(0.0);
            let y_dir = mat.y_axis.truncate().normalize_or_zero();
            let axis = if y_dir == Vec3::ZERO { Vec3::Y } else { y_dir };
            let half_axis = axis * half_seg;
            if !half_axis.is_finite() {
                return None;
            }
            (
                Shape::Capsule {
                    half_axis,
                    radius: r,
                },
                None,
            )
        }
        "convex" => {
            let Value::List(raw_points) = values.get(8)? else {
                return None;
            };
            if raw_points.is_empty() || raw_points.len() > Convex::<Vec3>::MAX_POINTS {
                return None;
            }
            let mut world_points = Vec::with_capacity(raw_points.len());
            let mut min_p = Vec3::splat(f32::INFINITY);
            let mut max_p = Vec3::splat(f32::NEG_INFINITY);
            for item in raw_points {
                let (px, py, pz) = item.as_vec3()?;
                let local_p = Vec3::new(px as f32, py as f32, pz as f32);
                let world_rel = mat.transform_vector3(local_p);
                if !world_rel.is_finite() {
                    return None;
                }
                min_p = min_p.min(world_rel);
                max_p = max_p.max(world_rel);
                world_points.push(world_rel);
            }
            // Re-center the hull around its AABB midpoint so the broadphase stays
            // tight and GJK operates near the local origin while preserving exact
            // world vertex positions (`center + p`).
            let mid = (min_p + max_p) * 0.5;
            if !mid.is_finite() {
                return None;
            }
            for point in &mut world_points {
                *point -= mid;
            }
            center += mid;
            if !center.is_finite() {
                return None;
            }
            (
                Shape::Convex(Convex::hull(&world_points, Quat::IDENTITY)),
                None,
            )
        }
        _ => return None,
    };

    let collider = Collider::new(id.0, shape, center)
        .with_kind(kind)
        .with_layers(layer);
    Some((collider, obb))
}

/// Build a `WalkSurfaceEntry` and its broadphase shape/center from an entity's
/// `walk_surface` field values and world matrix.
/// Field order matches `declare`:
/// 0: shape, 1: size, 2: radius, 3: offset, 4: slope_normal, 5: ceiling_y,
/// 6: material, 7: layer, 8: active.
fn build_walk_surface(
    id: EntityId,
    values: &[Value],
    mat: Mat4,
) -> Option<(WalkSurfaceEntry, Shape<Vec3>, Vec3)> {
    let active = values.get(8)?.as_bool()?;
    if !active {
        return None;
    }
    let shape_name = values.first()?.as_str()?;
    let size = values.get(1)?.as_vec3()?;
    let radius = values.get(2)?.as_f64()?;
    let offset = values.get(3)?.as_vec3()?;
    let slope_normal = values.get(4)?.as_vec3()?;
    let ceiling_y = values.get(5)?.as_f64()?;
    let material = values.get(6)?.as_str()?.to_string();
    let layers = entity_layer(values.get(7)?.as_i64()?);

    let local_offset = Vec3::new(offset.0 as f32, offset.1 as f32, offset.2 as f32);
    let center = mat.transform_point3(local_offset);
    if !center.is_finite() {
        return None;
    }
    let (sx, sy, sz) = matrix_scales(mat)?;
    let ceiling_y = if ceiling_y.is_finite() && ceiling_y > 0.0 {
        ceiling_y
    } else {
        0.0
    };

    let (kind, bp_shape, bp_center) = match shape_name {
        "box" => {
            let lhx = (size.0.abs() * 0.5) as f32;
            let lhy = (size.1.abs() * 0.5) as f32;
            let lhz = (size.2.abs() * 0.5) as f32;
            let half = Vec3::new(lhx * sx, lhy * sy, lhz * sz);
            if !half.is_finite() || (half.x <= 0.0 && half.z <= 0.0) {
                return None;
            }
            if is_axis_aligned(mat, sx, sy, sz) {
                (
                    WalkSurfaceKind::AxisBox { center, half },
                    Shape::Box {
                        half: Vec3::new(half.x, half.y.max(1e-4), half.z),
                    },
                    center,
                )
            } else {
                let box_mat = mat * Mat4::from_translation(local_offset);
                let det = box_mat.determinant();
                if !det.is_finite() || det.abs() < 1e-12 {
                    return None;
                }
                let inv_mat = box_mat.inverse();
                let normal_mat = inv_mat.transpose();
                let world_normal = normal_mat.transform_vector3(Vec3::Y).normalize_or_zero();
                let world_normal = if world_normal.y > 0.01 {
                    world_normal
                } else {
                    Vec3::Y
                };
                let corners = box_world_corners(mat, lhx, lhy.max(1e-4), lhz)?;
                (
                    WalkSurfaceKind::OrientedBox {
                        box_mat,
                        inv_mat,
                        normal_mat,
                        local_half: Vec3::new(lhx, lhy, lhz),
                        world_normal,
                    },
                    Shape::Convex(Convex::hull(&corners, Quat::IDENTITY)),
                    center,
                )
            }
        }
        "circle" => {
            let world_r = (radius as f32) * sx.max(sz);
            let half_y = (size.1.abs() * 0.5) as f32 * sy;
            if !world_r.is_finite() || world_r <= 0.0 || !half_y.is_finite() {
                return None;
            }
            (
                WalkSurfaceKind::Circle {
                    center,
                    radius: world_r,
                    half_y,
                },
                Shape::Box {
                    half: Vec3::new(world_r, half_y.max(1e-4), world_r),
                },
                center,
            )
        }
        "ramp" => {
            let lhx = (size.0.abs() * 0.5) as f32;
            let lhy = (size.1.abs() * 0.5) as f32;
            let lhz = (size.2.abs() * 0.5) as f32;
            if !lhx.is_finite() || !lhz.is_finite() || (lhx * sx <= 0.0 && lhz * sz <= 0.0) {
                return None;
            }
            let raw_n = Vec3::new(
                slope_normal.0 as f32,
                slope_normal.1 as f32,
                slope_normal.2 as f32,
            );
            let local_normal = {
                let n = raw_n.normalize_or_zero();
                if n.y > 0.01 && n.is_finite() {
                    n
                } else {
                    Vec3::Y
                }
            };
            let box_mat = mat * Mat4::from_translation(local_offset);
            let det = box_mat.determinant();
            if !det.is_finite() || det.abs() < 1e-12 {
                return None;
            }
            let inv_mat = box_mat.inverse();
            let normal_mat = inv_mat.transpose();
            let world_normal = {
                let n = normal_mat.transform_vector3(local_normal).normalize_or_zero();
                if n.y > 0.01 && n.is_finite() {
                    n
                } else {
                    Vec3::Y
                }
            };
            let local_thickness = (2.0 * lhy).max(0.02);
            let corners =
                ramp_world_corners(mat, lhx, lhz, local_thickness, local_normal)?;
            (
                WalkSurfaceKind::Ramp {
                    box_mat,
                    inv_mat,
                    normal_mat,
                    local_half_x: lhx,
                    local_half_z: lhz,
                    local_thickness,
                    local_normal,
                    world_normal,
                },
                Shape::Convex(Convex::hull(&corners, Quat::IDENTITY)),
                center,
            )
        }
        _ => return None,
    };

    Some((
        WalkSurfaceEntry {
            entity: id,
            layers,
            material,
            ceiling_y,
            kind,
        },
        bp_shape,
        bp_center,
    ))
}

fn matrix_scales(mat: Mat4) -> Option<(f32, f32, f32)> {
    let sx = mat.x_axis.truncate().length();
    let sy = mat.y_axis.truncate().length();
    let sz = mat.z_axis.truncate().length();
    if sx.is_finite() && sy.is_finite() && sz.is_finite() {
        Some((sx, sy, sz))
    } else {
        None
    }
}

fn is_axis_aligned(mat: Mat4, sx: f32, sy: f32, sz: f32) -> bool {
    let cx = mat.x_axis.truncate();
    let cy = mat.y_axis.truncate();
    let cz = mat.z_axis.truncate();
    cx.y.abs() <= 1e-5 * sx
        && cx.z.abs() <= 1e-5 * sx
        && cy.x.abs() <= 1e-5 * sy
        && cy.z.abs() <= 1e-5 * sy
        && cz.x.abs() <= 1e-5 * sz
        && cz.y.abs() <= 1e-5 * sz
}

fn box_world_corners(mat: Mat4, lhx: f32, lhy: f32, lhz: f32) -> Option<[Vec3; 8]> {
    let mut corners = [Vec3::ZERO; 8];
    let mut idx = 0;
    for dx in [-lhx, lhx] {
        for dy in [-lhy, lhy] {
            for dz in [-lhz, lhz] {
                let p = mat.transform_vector3(Vec3::new(dx, dy, dz));
                if !p.is_finite() {
                    return None;
                }
                corners[idx] = p;
                idx += 1;
            }
        }
    }
    Some(corners)
}

fn ramp_world_corners(
    mat: Mat4,
    lhx: f32,
    lhz: f32,
    local_thickness: f32,
    local_normal: Vec3,
) -> Option<[Vec3; 8]> {
    let mut corners = [Vec3::ZERO; 8];
    let mut idx = 0;
    for dx in [-lhx, lhx] {
        for dz in [-lhz, lhz] {
            let py = -(local_normal.x * dx + local_normal.z * dz) / local_normal.y;
            let top = mat.transform_vector3(Vec3::new(dx, py, dz));
            let bot = mat.transform_vector3(Vec3::new(dx, py - local_thickness, dz));
            if !top.is_finite() || !bot.is_finite() {
                return None;
            }
            corners[idx] = top;
            corners[idx + 1] = bot;
            idx += 2;
        }
    }
    Some(corners)
}

fn normalize3((x, y, z): (f64, f64, f64)) -> Option<(f64, f64, f64)> {
    let m = x.abs().max(y.abs()).max(z.abs());
    if m == 0.0 || !m.is_finite() {
        return None;
    }
    let (nx, ny, nz) = (x / m, y / m, z / m);
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len == 0.0 || !len.is_finite() {
        return None;
    }
    Some((nx / len, ny / len, nz / len))
}

fn vec3_axis(v: Vec3, axis: usize) -> f32 {
    match axis {
        0 => v.x,
        1 => v.y,
        _ => v.z,
    }
}

fn ray_broadphase_pad(origin: Vec3, motion: Vec3) -> Vec3 {
    let end = origin + motion;
    let largest = origin
        .x
        .abs()
        .max(origin.y.abs())
        .max(origin.z.abs())
        .max(end.x.abs())
        .max(end.y.abs())
        .max(end.z.abs());
    Vec3::splat((largest * (8.0 * f32::EPSILON)).max(1e-4))
}

/// Exact ray vs vertical capped cylinder (or flat horizontal disc when `half_y == 0`).
fn raycast_capped_cylinder(
    origin: Vec3,
    motion: Vec3,
    center: Vec3,
    radius: f32,
    half_y: f32,
) -> Option<(f32, Vec3)> {
    let ro = origin - center;
    let r2 = radius * radius;
    let eps = 1e-5 * radius.max(half_y).max(1.0);

    // Flat horizontal disc when thickness is 0.
    if half_y <= 0.0 {
        if motion.y == 0.0 {
            return None;
        }
        let t = -ro.y / motion.y;
        if !(0.0..=1.0).contains(&t) {
            return None;
        }
        let hx = ro.x + motion.x * t;
        let hz = ro.z + motion.z * t;
        if hx * hx + hz * hz > r2 {
            return None;
        }
        let normal = if motion.y < 0.0 { Vec3::Y } else { Vec3::NEG_Y };
        return Some((t, normal));
    }

    // Strictly inside cylinder passes through, matching `sgl_physics::ray`.
    let inside_xz = ro.x * ro.x + ro.z * ro.z < (radius - eps).max(0.0).powi(2);
    let inside_y = ro.y.abs() < (half_y - eps).max(0.0);
    if inside_xz && inside_y {
        return None;
    }

    let mut best: Option<(f32, Vec3)> = None;
    let mut consider = |t: f32, normal: Vec3| {
        if !(0.0..=1.0).contains(&t) || motion.dot(normal) >= 0.0 {
            return;
        }
        if best.is_none_or(|(best_t, _)| t < best_t) {
            best = Some((t, normal));
        }
    };

    // Top and bottom caps.
    if motion.y != 0.0 {
        for (cap_y, normal) in [(half_y, Vec3::Y), (-half_y, Vec3::NEG_Y)] {
            let t = (cap_y - ro.y) / motion.y;
            if (0.0..=1.0).contains(&t) {
                let hx = ro.x + motion.x * t;
                let hz = ro.z + motion.z * t;
                if hx * hx + hz * hz <= r2 {
                    consider(t, normal);
                }
            }
        }
    }

    // Cylindrical side wall: (ro.x + t*motion.x)^2 + (ro.z + t*motion.z)^2 = r^2.
    let a = motion.x * motion.x + motion.z * motion.z;
    if a > 0.0 {
        let b = ro.x * motion.x + ro.z * motion.z;
        let c = ro.x * ro.x + ro.z * ro.z - r2;
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let sqrt_d = disc.sqrt();
            let t = (-b - sqrt_d) / a;
            if (0.0..=1.0).contains(&t) {
                let hy = ro.y + motion.y * t;
                if hy >= -half_y && hy <= half_y {
                    let hx = ro.x + motion.x * t;
                    let hz = ro.z + motion.z * t;
                    let normal = Vec3::new(hx, 0.0, hz).normalize_or_zero();
                    if normal != Vec3::ZERO {
                        consider(t, normal);
                    }
                }
            }
        }
    }

    best
}

/// Exact ray vs 6-plane ramp prism in local space (`|x| <= hx`, `|z| <= hz`,
/// `ln · p <= 0`, `-ln · p <= thickness * ln.y`).
#[allow(clippy::too_many_arguments)]
fn raycast_ramp_prism(
    origin: Vec3,
    motion: Vec3,
    inv_mat: Mat4,
    normal_mat: Mat4,
    hx: f32,
    hz: f32,
    thickness: f32,
    ln: Vec3,
) -> Option<(f32, Vec3)> {
    let lo = inv_mat.transform_point3(origin);
    let ld = inv_mat.transform_vector3(motion);
    let planes: [(Vec3, f32); 6] = [
        (ln, 0.0),
        (-ln, thickness * ln.y),
        (Vec3::X, hx),
        (Vec3::NEG_X, hx),
        (Vec3::Z, hz),
        (Vec3::NEG_Z, hz),
    ];
    let eps = 1e-5 * hx.max(hz).max(thickness).max(1.0);
    // Strictly inside all 6 half-spaces passes through.
    if planes.iter().all(|(n, d)| n.dot(lo) < *d - eps) {
        return None;
    }

    let mut t_enter = f32::NEG_INFINITY;
    let mut t_exit = 1.0f32;
    let mut enter_normal: Option<Vec3> = None;

    for (n, d) in planes {
        let num = d - n.dot(lo);
        let den = n.dot(ld);
        if den == 0.0 {
            if num < 0.0 {
                return None;
            }
        } else if den < 0.0 {
            let t = num / den;
            if t > t_enter {
                t_enter = t;
                enter_normal = Some(n);
            }
        } else {
            let t = num / den;
            if t < t_exit {
                t_exit = t;
            }
        }
        if t_enter > t_exit {
            return None;
        }
    }

    let local_n = enter_normal?;
    if t_enter < -eps || t_enter > 1.0 || t_exit < 0.0 {
        return None;
    }
    let world_n = normal_mat.transform_vector3(local_n).normalize_or_zero();
    if world_n == Vec3::ZERO || world_n.dot(motion) >= 0.0 {
        return None;
    }
    Some((t_enter.clamp(0.0, 1.0), world_n))
}

/// Read `effective_enabled` using `WorldCaches`'s cached flags map (avoiding
/// overlapping borrows on `WorldCaches`).
fn effective_enabled_cached(
    state: &State,
    effective_flags: &mut HashMap<EntityId, (bool, bool)>,
    id: EntityId,
) -> bool {
    if let Some(&(_, en)) = effective_flags.get(&id) {
        return en;
    }
    if state.alive(id).is_none() {
        return false;
    }
    let mut chain = Vec::new();
    let mut base_vis = true;
    let mut base_en = true;
    let mut next = Some(id);
    while let Some(curr) = next {
        if let Some(&(vis, en)) = effective_flags.get(&curr) {
            base_vis = vis;
            base_en = en;
            break;
        }
        let Some(entity) = state.alive(curr) else {
            base_vis = false;
            base_en = false;
            break;
        };
        chain.push(curr);
        next = entity.parent;
    }
    for curr in chain.into_iter().rev() {
        let Some(entity) = state.alive(curr) else {
            base_vis = false;
            base_en = false;
            continue;
        };
        base_en = base_en && entity.enabled;
        base_vis = base_vis && entity.visible && entity.enabled;
        effective_flags.insert(curr, (base_vis, base_en));
    }
    base_en
}
