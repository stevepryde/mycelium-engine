//! Chunk-aligned floating render origin (`REN-2`) and presentation pose interpolation (`REN-3`).

use glam::{Mat4, Quat, Vec3};
use mycelium_api::{WorldPos3d, WorldTransform3d};
use mycelium_schema::ChunkCoord;

/// Tracks `render_origin_chunk` and emits chunk-aligned `delta_metres` shifts when the
/// primary camera exceeds `max_chunk_drift` chunks on any axis (`REN-2`, `D-15`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatingOriginTracker {
    pub render_origin_chunk: ChunkCoord,
    pub chunk_size: f32,
    pub max_chunk_drift: i32,
}

impl FloatingOriginTracker {
    /// Create a tracker anchored at `render_origin_chunk` with `chunk_size` metres per chunk
    /// and a default `max_chunk_drift` of `1` chunk (`32 m` at default `chunk_size`).
    #[must_use]
    pub const fn new(render_origin_chunk: ChunkCoord, chunk_size: f32) -> Self {
        Self {
            render_origin_chunk,
            chunk_size,
            max_chunk_drift: 1,
        }
    }

    /// Override the maximum chunk drift before shifting the render origin.
    #[must_use]
    pub const fn with_max_chunk_drift(mut self, max_chunk_drift: i32) -> Self {
        self.max_chunk_drift = max_chunk_drift;
        self
    }

    /// Check whether `camera_chunk` has drifted beyond `max_chunk_drift` on any axis.
    /// If so, updates `render_origin_chunk = camera_chunk` and returns `Some(delta_metres)`
    /// to pass to `sgl_3d::Scene::move_origin`.
    pub fn update(&mut self, camera_chunk: ChunkCoord) -> Option<Vec3> {
        let dc = camera_chunk.to_ivec3() - self.render_origin_chunk.to_ivec3();
        let threshold = self.max_chunk_drift.max(0);
        if dc.x.abs() > threshold || dc.y.abs() > threshold || dc.z.abs() > threshold {
            self.render_origin_chunk = camera_chunk;
            Some(dc.as_vec3() * self.chunk_size)
        } else {
            None
        }
    }

    /// Express `pos` in metres relative to `self.render_origin_chunk`.
    #[inline]
    #[must_use]
    pub fn relative_pos(&self, pos: WorldPos3d) -> Vec3 {
        pos.relative_to(self.render_origin_chunk, self.chunk_size)
    }

    /// Express `transform`'s translation in metres relative to `self.render_origin_chunk`.
    #[inline]
    #[must_use]
    pub fn relative_transform(&self, transform: &WorldTransform3d) -> Vec3 {
        transform.relative_to_chunk(self.render_origin_chunk, self.chunk_size)
    }

    /// Compute a render-origin-relative `Mat4` for `transform`.
    #[inline]
    #[must_use]
    pub fn relative_mat4(&self, transform: &WorldTransform3d) -> Mat4 {
        let translation = self.relative_transform(transform);
        let rot = normalize_quat_or_identity(transform.rotation);
        Mat4::from_scale_rotation_translation(transform.scale, rot, translation)
    }
}

/// Output of [`PoseInterpolator::interpolate`] in render-origin-relative metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InterpolatedPose {
    pub position: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub matrix: Mat4,
    pub camera_cut: bool,
}

/// Presentation-rate interpolator between previous and current fixed simulation poses (`REN-3`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseInterpolator {
    /// Distance threshold in metres above which an instantaneous jump is treated as a teleport /
    /// camera cut rather than smoothly interpolated.
    pub teleport_threshold_metres: f32,
}

impl Default for PoseInterpolator {
    fn default() -> Self {
        Self {
            teleport_threshold_metres: 16.0,
        }
    }
}

impl PoseInterpolator {
    /// Interpolate between `prev` and `curr` at blend factor `alpha` (`0.0..=1.0`; pass `1.0`
    /// when paused or single-stepping), computing coordinates relative to `render_origin_chunk`.
    #[must_use]
    pub fn interpolate(
        &self,
        prev: &WorldTransform3d,
        curr: &WorldTransform3d,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        alpha: f32,
    ) -> InterpolatedPose {
        let p0 = prev.relative_to_chunk(render_origin_chunk, chunk_size);
        let p1 = curr.relative_to_chunk(render_origin_chunk, chunk_size);
        let dist_sq = p0.distance_squared(p1);
        let max_sq = self.teleport_threshold_metres * self.teleport_threshold_metres;
        let camera_cut = !dist_sq.is_finite() || dist_sq > max_sq;

        let r1 = normalize_quat_or_identity(curr.rotation);
        if camera_cut {
            return InterpolatedPose {
                position: p1,
                rotation: r1,
                scale: curr.scale,
                matrix: Mat4::from_scale_rotation_translation(curr.scale, r1, p1),
                camera_cut: true,
            };
        }

        let t = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let r0 = normalize_quat_or_identity(prev.rotation);
        let position = if p0 == p1 { p1 } else { p0.lerp(p1, t) };
        let rotation = if r0 == r1 {
            r1
        } else {
            r0.slerp(r1, t).normalize()
        };
        let scale = if prev.scale == curr.scale {
            curr.scale
        } else {
            prev.scale.lerp(curr.scale, t)
        };
        let matrix = Mat4::from_scale_rotation_translation(scale, rotation, position);

        InterpolatedPose {
            position,
            rotation,
            scale,
            matrix,
            camera_cut: false,
        }
    }

    /// Convenience helper for an uninterpolated / static pose relative to `render_origin_chunk`.
    #[must_use]
    pub fn exact(
        &self,
        curr: &WorldTransform3d,
        render_origin_chunk: ChunkCoord,
        chunk_size: f32,
        camera_cut: bool,
    ) -> InterpolatedPose {
        let position = curr.relative_to_chunk(render_origin_chunk, chunk_size);
        let rotation = normalize_quat_or_identity(curr.rotation);
        let matrix = Mat4::from_scale_rotation_translation(curr.scale, rotation, position);
        InterpolatedPose {
            position,
            rotation,
            scale: curr.scale,
            matrix,
            camera_cut,
        }
    }
}

#[inline]
pub(crate) fn normalize_quat_or_identity(q: Quat) -> Quat {
    let len_sq = q.length_squared();
    if len_sq.is_finite() && len_sq > 1e-12 {
        q / len_sq.sqrt()
    } else {
        Quat::IDENTITY
    }
}
