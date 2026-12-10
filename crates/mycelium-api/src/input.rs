//! Per-player aim orientation, canonical angle helpers, and look-basis math (`NET-4`, `ECS-8`).

use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Maximum vertical pitch magnitude (`89°` in radians), preventing gimbal flip at zenith/nadir.
pub const MAX_AIM_PITCH_RAD: f32 = 89.0_f32.to_radians();

/// Per-player aim orientation and per-tick look delta in radians (`NET-4`, `ECS-8`).
///
/// Right-handed Y-up convention: `yaw == 0.0, pitch == 0.0` faces `-Z` (`Vec3::NEG_Z`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[repr(C)]
pub struct PlayerAim {
    pub yaw: f32,
    pub pitch: f32,
    pub delta_yaw: f32,
    pub delta_pitch: f32,
}

impl PlayerAim {
    /// Wrap finite radians into `(-PI, PI]`, normalizing `-0.0` and non-finite inputs to `+0.0`.
    #[must_use]
    pub fn canonical_yaw(rad: f32) -> f32 {
        Self::wrap_angle_pi(rad)
    }

    /// Clamp finite radians into `[-MAX_AIM_PITCH_RAD, MAX_AIM_PITCH_RAD]`, normalizing `-0.0` and
    /// non-finite inputs to `+0.0`.
    #[must_use]
    pub fn clamp_pitch(rad: f32) -> f32 {
        if !rad.is_finite() {
            return 0.0;
        }
        let clamped = rad.clamp(-MAX_AIM_PITCH_RAD, MAX_AIM_PITCH_RAD);
        if clamped == 0.0 { 0.0 } else { clamped }
    }

    /// Wrap an angular delta (radians) into `(-PI, PI]`, normalizing `-0.0` and non-finite inputs to `+0.0`.
    #[must_use]
    pub fn wrap_angle_pi(delta: f32) -> f32 {
        if !delta.is_finite() {
            return 0.0;
        }
        let wrapped = delta.rem_euclid(core::f32::consts::TAU);
        let signed = if wrapped > core::f32::consts::PI {
            wrapped - core::f32::consts::TAU
        } else {
            wrapped
        };
        if signed == 0.0 {
            0.0
        } else if signed <= -core::f32::consts::PI {
            core::f32::consts::PI
        } else {
            signed
        }
    }

    /// Unit 3D forward look vector in right-handed Y-up space (`yaw = 0, pitch = 0` -> `-Z`).
    #[must_use]
    pub fn forward(self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        Vec3::new(-sy * cp, sp, -cy * cp).normalize_or(Vec3::NEG_Z)
    }

    /// Unit horizontal forward vector on the XZ plane (`yaw = 0` -> `-Z`).
    #[must_use]
    pub fn flat_forward(self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        Vec3::new(-sy, 0.0, -cy).normalize_or(Vec3::NEG_Z)
    }

    /// Unit horizontal right vector on the XZ plane (`yaw = 0` -> `+X`).
    #[must_use]
    pub fn flat_right(self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        Vec3::new(cy, 0.0, -sy).normalize_or(Vec3::X)
    }

    /// Horizontal yaw-only rotation quaternion around `+Y`.
    #[must_use]
    pub fn yaw_quat(self) -> Quat {
        Quat::from_rotation_y(self.yaw)
    }

    /// Full look rotation quaternion (`yaw` around `+Y`, then local `pitch` around `+X`).
    #[must_use]
    pub fn look_quat(self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(self.pitch)
    }
}

#[cfg(test)]
mod tests {
    use core::f32::consts::{FRAC_PI_2, PI, TAU};

    use super::*;

    #[test]
    fn canonical_yaw_and_clamp_pitch_sanitize_bounds_and_non_finite() {
        assert_eq!(
            PlayerAim::canonical_yaw(f32::NAN).to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(
            PlayerAim::canonical_yaw(f32::INFINITY).to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(PlayerAim::canonical_yaw(-0.0).to_bits(), 0.0_f32.to_bits());
        assert!((PlayerAim::canonical_yaw(PI) - PI).abs() < 1e-6);
        assert!((PlayerAim::canonical_yaw(-PI) - PI).abs() < 1e-6);
        assert!((PlayerAim::canonical_yaw(TAU + 0.25) - 0.25).abs() < 1e-5);
        assert!((PlayerAim::canonical_yaw(-TAU - 0.25) + 0.25).abs() < 1e-5);

        assert_eq!(
            PlayerAim::clamp_pitch(f32::NAN).to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(PlayerAim::clamp_pitch(-0.0).to_bits(), 0.0_f32.to_bits());
        assert_eq!(PlayerAim::clamp_pitch(5.0), MAX_AIM_PITCH_RAD);
        assert_eq!(PlayerAim::clamp_pitch(-5.0), -MAX_AIM_PITCH_RAD);
    }

    #[test]
    fn basis_vectors_and_quaternions_match_rhs_neg_z_convention() {
        let zero = PlayerAim::default();
        assert!((zero.forward() - Vec3::NEG_Z).length() < 1e-6);
        assert!((zero.flat_forward() - Vec3::NEG_Z).length() < 1e-6);
        assert!((zero.flat_right() - Vec3::X).length() < 1e-6);
        assert!((zero.look_quat() * Vec3::NEG_Z - zero.forward()).length() < 1e-6);

        let turned = PlayerAim {
            yaw: FRAC_PI_2,
            pitch: 0.4,
            delta_yaw: 0.0,
            delta_pitch: 0.0,
        };
        assert!((turned.flat_forward() - Vec3::NEG_X).length() < 1e-6);
        assert!((turned.flat_right() - Vec3::NEG_Z).length() < 1e-6);
        assert!((turned.yaw_quat() * Vec3::NEG_Z - turned.flat_forward()).length() < 1e-6);
        assert!((turned.look_quat() * Vec3::NEG_Z - turned.forward()).length() < 1e-6);
    }
}
