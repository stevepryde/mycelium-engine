//! Sub-millimetre field quantization for 3D transforms and kinematic movers (`NET-8`).

use glam::{Quat, Vec3};
use mycelium_api::{Mover3d, WorldTransform3d};
use mycelium_schema::ChunkCoord;
use serde::{Deserialize, Serialize};

const POS_Q20_MAX: u32 = (1 << 20) - 1;
const QUAT_Q15_SCALE: f32 = 16_383.0;
const VEL_Q_SCALE: f32 = 128.0;
const SCALE_Q10_UNIT: f32 = 1024.0;

/// Compact scale encoding preserving uniform `Vec3::ONE` exactly (`NET-8`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum CompactScale {
    UniformQ10(u16),
    NonUniform([f32; 3]),
}

impl Default for CompactScale {
    fn default() -> Self {
        Self::UniformQ10(1024)
    }
}

impl CompactScale {
    #[must_use]
    pub fn from_vec3(scale: Vec3) -> Self {
        let uniform = (scale.x - scale.y).abs() <= 1e-6 && (scale.y - scale.z).abs() <= 1e-6;
        if uniform && scale.x >= 0.0 && scale.x <= 63.0 && scale.x.is_finite() {
            let q = (scale.x * SCALE_Q10_UNIT).round().clamp(0.0, 65_535.0) as u16;
            if ((q as f32 / SCALE_Q10_UNIT) - scale.x).abs() <= 1e-4 {
                return Self::UniformQ10(q);
            }
        }
        Self::NonUniform(scale.to_array())
    }

    #[must_use]
    pub fn to_vec3(self) -> Vec3 {
        match self {
            Self::UniformQ10(q) => Vec3::splat(f32::from(q) / SCALE_Q10_UNIT),
            Self::NonUniform(arr) => Vec3::from_array(arr),
        }
    }
}

/// Sub-millimetre quantized `WorldTransform3d` (`ChunkCoord` + 20-bit/axis `LocalPos` + 48-bit smallest-three `Quat`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantizedTransform3d {
    pub chunk: ChunkCoord,
    pub local_pos_q20: [u8; 8],
    pub rotation_q48: [u8; 6],
    pub scale: CompactScale,
}

impl QuantizedTransform3d {
    /// Quantize `wt` with `LocalPos` mapped over `[-chunk_size, 2.0 * chunk_size]` at 20 bits/axis
    /// (`< 0.1 mm` resolution for `32 m` chunks) and 48-bit smallest-three quaternion.
    #[must_use]
    pub fn quantize(wt: &WorldTransform3d, chunk_size: f32) -> Self {
        let cs = if chunk_size > 0.0 && chunk_size.is_finite() {
            chunk_size
        } else {
            32.0
        };
        let min_v = -cs;
        let span = 3.0 * cs;
        let quant_axis = |v: f32| -> u64 {
            let norm = ((v - min_v) / span).clamp(0.0, 1.0);
            let q = (norm * (POS_Q20_MAX as f64) as f32).round();
            (q.clamp(0.0, POS_Q20_MAX as f32) as u64) & u64::from(POS_Q20_MAX)
        };
        let packed = quant_axis(wt.local_position.x)
            | (quant_axis(wt.local_position.y) << 20)
            | (quant_axis(wt.local_position.z) << 40);

        Self {
            chunk: wt.chunk,
            local_pos_q20: packed.to_le_bytes(),
            rotation_q48: pack_quat48(wt.rotation),
            scale: CompactScale::from_vec3(wt.scale),
        }
    }

    /// Reconstruct `WorldTransform3d` in chunk-local space.
    #[must_use]
    pub fn dequantize(&self, chunk_size: f32) -> WorldTransform3d {
        let cs = if chunk_size > 0.0 && chunk_size.is_finite() {
            chunk_size
        } else {
            32.0
        };
        let min_v = -cs;
        let span = 3.0 * cs;
        let packed = u64::from_le_bytes(self.local_pos_q20);
        let dequant_axis = |shift: u32| -> f32 {
            let q = ((packed >> shift) & u64::from(POS_Q20_MAX)) as f32;
            min_v + (q / POS_Q20_MAX as f32) * span
        };
        WorldTransform3d {
            rotation: unpack_quat48(self.rotation_q48),
            chunk: self.chunk,
            _pad0: 0,
            local_position: Vec3::new(dequant_axis(0), dequant_axis(20), dequant_axis(40)),
            _pad1: 0.0,
            scale: self.scale.to_vec3(),
            _pad2: 0.0,
        }
    }
}

/// Compact quantized dynamic fields of [`Mover3d`] (`NET-8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuantizedMover3d {
    pub velocity_q: [i16; 3],
    pub floor_normal_q: [i8; 3],
    pub grounded: bool,
}

impl QuantizedMover3d {
    #[must_use]
    pub fn quantize(mover: &Mover3d) -> Self {
        let qv = |v: f32| -> i16 {
            if !v.is_finite() {
                return 0;
            }
            (v * VEL_Q_SCALE)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
        };
        let qn = |v: f32| -> i8 {
            if !v.is_finite() {
                return 0;
            }
            (v.clamp(-1.0, 1.0) * 127.0).round() as i8
        };
        let n = mover.floor_normal.normalize_or(Vec3::Y);
        Self {
            velocity_q: [
                qv(mover.velocity.x),
                qv(mover.velocity.y),
                qv(mover.velocity.z),
            ],
            floor_normal_q: [qn(n.x), qn(n.y), qn(n.z)],
            grounded: mover.grounded,
        }
    }

    #[must_use]
    pub fn velocity(&self) -> Vec3 {
        Vec3::new(
            f32::from(self.velocity_q[0]) / VEL_Q_SCALE,
            f32::from(self.velocity_q[1]) / VEL_Q_SCALE,
            f32::from(self.velocity_q[2]) / VEL_Q_SCALE,
        )
    }

    #[must_use]
    pub fn floor_normal(&self) -> Vec3 {
        let v = Vec3::new(
            f32::from(self.floor_normal_q[0]) / 127.0,
            f32::from(self.floor_normal_q[1]) / 127.0,
            f32::from(self.floor_normal_q[2]) / 127.0,
        );
        v.normalize_or(Vec3::Y)
    }

    pub fn apply_to(&self, mover: &mut Mover3d) {
        mover.velocity = self.velocity();
        mover.floor_normal = self.floor_normal();
        mover.grounded = self.grounded;
    }

    #[must_use]
    pub fn to_mover3d_with_baseline(&self, baseline: &Mover3d) -> Mover3d {
        let mut out = *baseline;
        self.apply_to(&mut out);
        out
    }
}

fn pack_quat48(q: Quat) -> [u8; 6] {
    let q = q.normalize();
    let arr = q.to_array();
    let mut max_idx = 0usize;
    let mut max_abs = arr[0].abs();
    for (i, &v) in arr.iter().enumerate().skip(1) {
        if v.abs() > max_abs {
            max_abs = v.abs();
            max_idx = i;
        }
    }
    let sign = if arr[max_idx] < 0.0 { -1.0 } else { 1.0 };
    let mut comps = [0u64; 3];
    let mut c = 0;
    for (i, &val) in arr.iter().enumerate() {
        if i == max_idx {
            continue;
        }
        let scaled = ((val * sign) / core::f32::consts::FRAC_1_SQRT_2).clamp(-1.0, 1.0);
        let q_signed = (scaled * QUAT_Q15_SCALE)
            .round()
            .clamp(-QUAT_Q15_SCALE, QUAT_Q15_SCALE) as i32;
        comps[c] = (q_signed + 16_383) as u64;
        c += 1;
    }
    let packed: u64 = (max_idx as u64) | (comps[0] << 2) | (comps[1] << 17) | (comps[2] << 32);
    let le = packed.to_le_bytes();
    [le[0], le[1], le[2], le[3], le[4], le[5]]
}

fn unpack_quat48(bytes: [u8; 6]) -> Quat {
    let mut le = [0u8; 8];
    le[..6].copy_from_slice(&bytes);
    let packed = u64::from_le_bytes(le);
    let max_idx = (packed & 0b11) as usize;
    let mask15 = (1u64 << 15) - 1;
    let dequant = |shift: u32| -> f32 {
        let raw = ((packed >> shift) & mask15) as i32 - 16_383;
        (raw as f32 / QUAT_Q15_SCALE) * core::f32::consts::FRAC_1_SQRT_2
    };
    let c0 = dequant(2);
    let c1 = dequant(17);
    let c2 = dequant(32);
    let sum_sq = c0 * c0 + c1 * c1 + c2 * c2;
    let largest = (1.0 - sum_sq).max(0.0).sqrt();

    let mut arr = [0.0f32; 4];
    let vals = [c0, c1, c2];
    let mut vi = 0;
    for (i, slot) in arr.iter_mut().enumerate() {
        if i == max_idx {
            *slot = largest;
        } else {
            *slot = vals[vi];
            vi += 1;
        }
    }
    Quat::from_array(arr).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantized_transform_and_quat_preserve_sub_millimetre_and_hemisphere() {
        let wt = WorldTransform3d {
            rotation: Quat::from_xyzw(-0.5, 0.5, -0.5, -0.5).normalize(),
            chunk: ChunkCoord::new(12, -3, 44),
            local_position: Vec3::new(17.12345, 0.0002, 31.9999),
            scale: Vec3::ONE,
            ..Default::default()
        };
        let q = QuantizedTransform3d::quantize(&wt, 32.0);
        let rt = q.dequantize(32.0);
        assert_eq!(rt.chunk, wt.chunk);
        assert!((rt.local_position - wt.local_position).length() < 1e-4);
        assert!(rt.rotation.dot(wt.rotation).abs() > 0.9999);
        assert_eq!(rt.scale, Vec3::ONE);
    }
}
