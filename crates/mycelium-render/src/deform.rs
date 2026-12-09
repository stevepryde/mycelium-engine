//! Dirty-checked skeletal deformation and CPU pose / spring-bone stepping (`REN-6`).

use glam::{Mat4, Vec3};
use mycelium_api::bytemuck;
use rustc_hash::FxHashMap;
use sgl_3d::{
    InstanceId, Scene,
    animation::{Pose, Wrap},
    deformation::{Clip, JointMatrices, Rig, RigError},
    spring_bones::SpringBones,
};

/// Tracks joint-matrix and morph-weight hashes per skeletal instance so
/// `Scene::set_instance_deformation` is skipped on idle rigs (`REN-6`).
#[derive(Default)]
pub struct DeformationDirtyTracker {
    entries: FxHashMap<InstanceId, (u64, u64)>,
}

impl DeformationDirtyTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remove(&mut self, instance: InstanceId) {
        self.entries.remove(&instance);
    }

    /// Submit `joints` and `morph_weights` to `scene` only if changed or `actively_animating`.
    /// Returns `Ok(true)` if `Scene::set_instance_deformation` was invoked.
    pub fn sync_deformation(
        &mut self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        instance: InstanceId,
        joints: &[Mat4],
        morph_weights: &[f32],
        actively_animating: bool,
    ) -> Result<bool, String> {
        let j_hash = hash_f32_bytes(bytemuck::cast_slice(joints));
        let w_hash = hash_f32_bytes(bytemuck::cast_slice(morph_weights));
        let dirty = actively_animating
            || self
                .entries
                .get(&instance)
                .is_none_or(|&(prev_j, prev_w)| prev_j != j_hash || prev_w != w_hash);
        if !dirty {
            return Ok(false);
        }
        scene
            .set_instance_deformation(queue, instance, joints, morph_weights)
            .map_err(|err| format!("set_instance_deformation failed: {err}"))?;
        self.entries.insert(instance, (j_hash, w_hash));
        Ok(true)
    }
}

/// Zero-steady-state-allocation CPU skeletal clip sampler and optional spring-bone solver (`REN-6`).
pub struct PoseAnimator {
    pub pose: Pose,
    pub locals: Vec<Mat4>,
    pub joint_matrices: JointMatrices,
    pub spring_bones: Option<SpringBones>,
}

impl Default for PoseAnimator {
    fn default() -> Self {
        Self::new()
    }
}

impl PoseAnimator {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pose: Pose::default(),
            locals: Vec::new(),
            joint_matrices: JointMatrices::new(),
            spring_bones: None,
        }
    }

    /// Sample `clip` at `time`, optionally step `spring_bones`, compose joint matrices, and submit
    /// via [`DeformationDirtyTracker`] with zero steady-state allocations (`REN-6`).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_and_sync(
        &mut self,
        rig: &Rig,
        clip: &Clip,
        time: f32,
        wrap: Wrap,
        world_matrix: Mat4,
        dt_seconds: f32,
        actively_animating: bool,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        instance: InstanceId,
        tracker: &mut DeformationDirtyTracker,
    ) -> Result<bool, RigError> {
        self.pose.sample(rig, clip, time, wrap);
        if let Some(spring) = &mut self.spring_bones {
            spring.step(rig, &mut self.pose, world_matrix, Vec3::ZERO, dt_seconds);
        }
        self.pose.local_matrices(&mut self.locals);
        rig.joint_matrices(&self.locals, &mut self.joint_matrices)?;
        Ok(tracker
            .sync_deformation(
                scene,
                queue,
                instance,
                self.joint_matrices.matrices(),
                &self.pose.morph_weights,
                actively_animating,
            )
            .unwrap_or(false))
    }
}

#[inline]
fn hash_f32_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}
