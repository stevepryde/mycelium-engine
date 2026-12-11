//! Detached God-Mode camera (`DIR-2`) with large-world `(ChunkCoord, LocalPos)` normalization,
//! logarithmic scroll speed (`0.5..=500.0 m/s`), surface glide-focus, `Ctrl+Click` teleport query,
//! and 3D cursor ray unprojection / world-to-screen projection.

use glam::{Vec2, Vec3};
use mycelium_api::{SpatialQueryBackend, WorldPos3d};
use mycelium_schema::ChunkCoord;

/// Minimum flycam speed in metres/second (`DIR-2`).
pub const FLYCAM_MIN_SPEED: f32 = 0.5;
/// Maximum flycam speed in metres/second (`DIR-2`).
pub const FLYCAM_MAX_SPEED: f32 = 500.0;
/// Default flycam base speed in metres/second.
pub const FLYCAM_DEFAULT_SPEED: f32 = 12.0;
/// Default `Shift` speed multiplier (`DIR-2`).
pub const FLYCAM_DEFAULT_SHIFT_BOOST: f32 = 4.0;
/// Default glide duration in seconds for double-click surface focus (`DIR-2`).
pub const FLYCAM_GLIDE_DURATION: f32 = 0.35;

const MAX_PITCH_RAD: f32 = 89.0_f32.to_radians();
const SCROLL_SPEED_BASE: f32 = 1.15;

/// Per-frame input state consumed by [`DirectorFlycam::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlycamInput {
    pub forward: bool,
    pub back: bool,
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    pub boost: bool,
    pub look_delta: Vec2,
    pub scroll_steps: f32,
}

impl FlycamInput {
    #[must_use]
    pub const fn has_translation_input(self) -> bool {
        self.forward || self.back || self.left || self.right || self.up || self.down
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GlideState {
    start: WorldPos3d,
    target_surface: WorldPos3d,
    distance: f32,
    elapsed: f32,
    duration: f32,
}

/// Detached God-Mode free camera operating natively in chunked `(ChunkCoord, LocalPos)` space (`DIR-2`).
#[derive(Clone, Debug, PartialEq)]
pub struct DirectorFlycam {
    pub chunk: ChunkCoord,
    pub local_pos: Vec3,
    pub yaw_rad: f32,
    pub pitch_rad: f32,
    pub fov_y_degrees: f32,
    pub base_speed: f32,
    pub shift_boost: f32,
    pub look_sensitivity: f32,
    glide: Option<GlideState>,
}

impl Default for DirectorFlycam {
    fn default() -> Self {
        Self {
            chunk: ChunkCoord::ZERO,
            local_pos: Vec3::new(0.0, 2.0, 6.0),
            yaw_rad: 0.0,
            pitch_rad: 0.0,
            fov_y_degrees: 60.0,
            base_speed: FLYCAM_DEFAULT_SPEED,
            shift_boost: FLYCAM_DEFAULT_SHIFT_BOOST,
            look_sensitivity: 0.0025,
            glide: None,
        }
    }
}

impl DirectorFlycam {
    #[must_use]
    pub const fn new(chunk: ChunkCoord, local_pos: Vec3) -> Self {
        Self {
            chunk,
            local_pos,
            yaw_rad: 0.0,
            pitch_rad: 0.0,
            fov_y_degrees: 60.0,
            base_speed: FLYCAM_DEFAULT_SPEED,
            shift_boost: FLYCAM_DEFAULT_SHIFT_BOOST,
            look_sensitivity: 0.0025,
            glide: None,
        }
    }

    #[must_use]
    pub const fn world_pos(&self) -> WorldPos3d {
        WorldPos3d::new(self.chunk, self.local_pos)
    }

    pub fn set_world_pos(&mut self, pos: WorldPos3d, chunk_size: f32) {
        let normalized =
            WorldPos3d::from_chunk_and_local_normalized(pos.chunk, pos.local, chunk_size);
        self.chunk = normalized.chunk;
        self.local_pos = normalized.local;
    }

    /// Unit forward direction in right-handed Y-up space (`yaw = 0, pitch = 0` -> `-Z`).
    #[must_use]
    pub fn forward(&self) -> Vec3 {
        let (sy, cy) = self.yaw_rad.sin_cos();
        let (sp, cp) = self.pitch_rad.sin_cos();
        Vec3::new(-sy * cp, sp, -cy * cp).normalize_or(Vec3::NEG_Z)
    }

    /// Set the camera heading from a world-space direction.
    pub fn set_heading(&mut self, direction: Vec3) {
        if let Some(unit) = direction.try_normalize() {
            self.yaw_rad = (-unit.x).atan2(-unit.z);
            self.pitch_rad = unit
                .y
                .clamp(-1.0, 1.0)
                .asin()
                .clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        }
    }

    /// Unit camera-right vector in right-handed Y-up space.
    #[must_use]
    pub fn right(&self) -> Vec3 {
        self.forward().cross(Vec3::Y).normalize_or(Vec3::X)
    }

    /// Unit camera-up vector in right-handed Y-up space.
    #[must_use]
    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward()).normalize_or(Vec3::Y)
    }

    /// Whether a double-click surface glide-focus interpolation is active.
    #[must_use]
    pub const fn is_gliding(&self) -> bool {
        self.glide.is_some()
    }

    /// Logarithmically scale `base_speed` by `scroll_steps`, clamped to `0.5..=500.0 m/s` (`DIR-2`).
    pub fn adjust_speed(&mut self, scroll_steps: f32) {
        if !scroll_steps.is_finite() || scroll_steps == 0.0 {
            return;
        }
        let factor = SCROLL_SPEED_BASE.powf(scroll_steps);
        let scaled = self.base_speed * factor;
        if scaled.is_finite() {
            self.base_speed = scaled.clamp(FLYCAM_MIN_SPEED, FLYCAM_MAX_SPEED);
        }
    }

    /// Begin smoothly gliding the camera to inspect `target` at standoff `distance` metres (`DIR-2`).
    pub fn begin_glide_to(&mut self, target: WorldPos3d, distance: f32) {
        let dist = if distance.is_finite() {
            distance.max(0.5)
        } else {
            4.0
        };
        self.glide = Some(GlideState {
            start: self.world_pos(),
            target_surface: target,
            distance: dist,
            elapsed: 0.0,
            duration: FLYCAM_GLIDE_DURATION,
        });
    }

    /// Cancel any active surface glide-focus interpolation.
    pub fn cancel_glide(&mut self) {
        self.glide = None;
    }

    /// Advance the flycam by `dt_seconds` and normalize `(chunk, local_pos)` via [`WorldPos3d::normalize`].
    pub fn step(&mut self, input: &FlycamInput, dt_seconds: f32, chunk_size: f32) {
        self.adjust_speed(input.scroll_steps);

        if input.look_delta.is_finite() {
            let sens = if self.look_sensitivity.is_finite() {
                self.look_sensitivity
            } else {
                0.0025
            };
            self.yaw_rad -= input.look_delta.x * sens;
            self.pitch_rad =
                (self.pitch_rad - input.look_delta.y * sens).clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        }

        let dt = if dt_seconds.is_finite() && dt_seconds > 0.0 {
            dt_seconds
        } else {
            0.0
        };

        let fwd_axis = f32::from(input.forward) - f32::from(input.back);
        let right_axis = f32::from(input.right) - f32::from(input.left);
        let up_axis = f32::from(input.up) - f32::from(input.down);

        let forward = self.forward();
        let right = self.right();
        let move_vec = forward * fwd_axis + right * right_axis + Vec3::Y * up_axis;

        if move_vec.length_squared() > 0.0 {
            self.glide = None;
            let boost = if input.boost && self.shift_boost.is_finite() && self.shift_boost > 0.0 {
                self.shift_boost
            } else {
                1.0
            };
            let speed = self.base_speed.clamp(FLYCAM_MIN_SPEED, FLYCAM_MAX_SPEED) * boost;
            let delta = move_vec.normalize() * (speed * dt);
            let next = self.world_pos().add_offset(delta, chunk_size);
            self.chunk = next.chunk;
            self.local_pos = next.local;
        } else if let Some(mut glide) = self.glide {
            glide.elapsed += dt;
            let raw_t = (glide.elapsed / glide.duration.max(1e-4)).clamp(0.0, 1.0);
            let smooth_t = raw_t * raw_t * (3.0 - 2.0 * raw_t);
            let goal = glide
                .target_surface
                .add_offset(-forward * glide.distance, chunk_size);
            let delta = glide.start.delta_to(goal, chunk_size);
            let next = glide.start.add_offset(delta * smooth_t, chunk_size);
            self.chunk = next.chunk;
            self.local_pos = next.local;
            if raw_t >= 1.0 {
                self.glide = None;
            } else {
                self.glide = Some(glide);
            }
        } else {
            let mut pos = self.world_pos();
            pos.normalize(chunk_size);
            self.chunk = pos.chunk;
            self.local_pos = pos.local;
        }
    }

    /// Unproject a logical viewport pixel `cursor_px` (Y-down) into `(origin, unit_dir)` (`DIR-3`).
    #[must_use]
    pub fn unproject_cursor_ray(&self, cursor_px: Vec2, viewport_px: Vec2) -> (WorldPos3d, Vec3) {
        let w = viewport_px.x.max(1.0);
        let h = viewport_px.y.max(1.0);
        let ndc_x = (cursor_px.x / w) * 2.0 - 1.0;
        let ndc_y = 1.0 - (cursor_px.y / h) * 2.0;

        let fov_rad = self.fov_y_degrees.clamp(5.0, 170.0).to_radians();
        let aspect = w / h;
        let tan_half_y = (fov_rad * 0.5).tan();
        let tan_half_x = tan_half_y * aspect;

        let dir = (self.forward()
            + self.right() * (ndc_x * tan_half_x)
            + self.up() * (ndc_y * tan_half_y))
            .normalize_or(Vec3::NEG_Z);
        (self.world_pos(), dir)
    }

    /// Project a large-world point into Y-down logical viewport pixels, returning `None` if behind camera.
    #[must_use]
    pub fn project_world_point(
        &self,
        pos: WorldPos3d,
        viewport_px: Vec2,
        chunk_size: f32,
    ) -> Option<Vec2> {
        let rel = self.world_pos().delta_to(pos, chunk_size);
        let forward = self.forward();
        let z_cam = rel.dot(forward);
        if !z_cam.is_finite() || z_cam <= 0.05 {
            return None;
        }
        let x_cam = rel.dot(self.right());
        let y_cam = rel.dot(self.up());

        let w = viewport_px.x.max(1.0);
        let h = viewport_px.y.max(1.0);
        let aspect = w / h;
        let fov_rad = self.fov_y_degrees.clamp(5.0, 170.0).to_radians();
        let tan_half_y = (fov_rad * 0.5).tan();
        let tan_half_x = tan_half_y * aspect;

        let ndc_x = x_cam / (z_cam * tan_half_x);
        let ndc_y = y_cam / (z_cam * tan_half_y);
        Some(Vec2::new((ndc_x * 0.5 + 0.5) * w, (0.5 - ndc_y * 0.5) * h))
    }

    /// Resolve a `Ctrl+Click` player avatar teleport destination on the surface under the cursor (`DIR-2`).
    #[must_use]
    pub fn ctrl_click_teleport_target<S: SpatialQueryBackend>(
        &self,
        cursor_px: Vec2,
        viewport_px: Vec2,
        spatial: &S,
        max_dist: f32,
    ) -> Option<WorldPos3d> {
        let (origin, dir) = self.unproject_cursor_ray(cursor_px, viewport_px);
        let hit = spatial.pick_ray3d(origin, dir, max_dist, u32::MAX)?;
        let chunk_size = spatial.chunk_size();
        let mut target = origin.add_offset(dir * hit.distance, chunk_size);
        // Lift slightly along hit normal so an avatar capsule doesn't embed in the surface.
        if hit.normal.is_finite() && hit.normal.length_squared() > 0.0 {
            target = target.add_offset(hit.normal.normalize() * 0.1, chunk_size);
        }
        Some(target)
    }
}
