//! Dirty-checked skeletal deformation and multi-layer CPU pose / spring-bone stepping (`REN-6`).

use glam::{Mat4, Quat, Vec3, Vec4};
use mycelium_api::{AnimationClipLayer3d, AnimationState3d, BonePose3d, MAX_ANIM_LAYERS, bytemuck};
use mycelium_ecs::World;
use mycelium_schema::{SymbolId, fnv1a_64};
use rustc_hash::FxHashMap;
use sgl_3d::{
    InstanceId, Scene,
    animation::{Pose, Wrap},
    deformation::{Clip, JointMatrices, Rig, RigError},
    spring_bones::SpringBones,
};

use crate::glb_loader::LoadedGlbModel;

/// Tracks joint-matrix and morph-weight hashes per skeletal instance so
/// `Scene::set_instance_deformation` is skipped on idle rigs (`REN-6`).
#[derive(Default)]
pub struct DeformationDirtyTracker {
    entries: FxHashMap<InstanceId, (u64, u64)>,
    upload_count: u64,
}

impl DeformationDirtyTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remove(&mut self, instance: InstanceId) {
        self.entries.remove(&instance);
    }

    /// Clear cached deformation hashes for `instance` (e.g. after a live `.glb` `Scene::set_model` reload).
    pub fn invalidate(&mut self, instance: InstanceId) {
        self.entries.remove(&instance);
    }

    /// Total number of `Scene::set_instance_deformation` uploads performed so far.
    #[inline]
    #[must_use]
    pub const fn upload_count(&self) -> u64 {
        self.upload_count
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
        self.upload_count = self.upload_count.saturating_add(1);
        Ok(true)
    }
}

/// Per-layer playback cursor supporting both ECS-stepped (`AnimationState3d::step`) and
/// presentation-stepped playback/cross-fades without double-advancing (`REN-6`).
#[derive(Clone, Copy, Debug, Default)]
pub struct LayerPlaybackCursor {
    pub last_ecs_key: (u32, u64, u16),
    pub last_ecs_time: f32,
    pub last_ecs_weight: f32,
    pub last_ecs_fade_target: f32,
    pub last_ecs_playing: bool,
    pub render_time: f32,
    pub render_weight: f32,
    pub initialized: bool,
}

/// Zero-steady-state-allocation multi-layer CPU skeletal clip sampler, node-global evaluator,
/// and optional spring-bone solver (`REN-6`, `ARCH-4`).
pub struct PoseAnimator {
    pub pose: Pose,
    pub layer_pose: Pose,
    pub ref_pose: Pose,
    pub locals: Vec<Mat4>,
    pub globals: Vec<Mat4>,
    pub joint_matrices: JointMatrices,
    pub spring_bones: Option<SpringBones>,
    pub(crate) was_animated: bool,
    cursors: [LayerPlaybackCursor; MAX_ANIM_LAYERS],
    node_mask: Vec<bool>,
    globals_ready: Vec<bool>,
    chain_scratch: Vec<usize>,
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
            layer_pose: Pose::default(),
            ref_pose: Pose::default(),
            locals: Vec::new(),
            globals: Vec::new(),
            joint_matrices: JointMatrices::new(),
            spring_bones: None,
            was_animated: false,
            cursors: [LayerPlaybackCursor::default(); MAX_ANIM_LAYERS],
            node_mask: Vec::new(),
            globals_ready: Vec::new(),
            chain_scratch: Vec::new(),
        }
    }

    /// Model-space global matrix of `node_idx` from the most recent pose evaluation.
    #[inline]
    #[must_use]
    pub fn node_global_matrix(&self, node_idx: usize) -> Option<Mat4> {
        self.globals.get(node_idx).copied()
    }

    /// Inspect the current playback cursor state for animation layer `slot`.
    #[inline]
    #[must_use]
    pub fn layer_cursor(&self, slot: usize) -> Option<LayerPlaybackCursor> {
        self.cursors.get(slot).copied()
    }

    /// Sample a single `clip` at `time`, optionally step `spring_bones`, compose node globals &
    /// joint matrices, and submit via [`DeformationDirtyTracker`] with zero steady-state allocations (`REN-6`).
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
        compute_node_globals(
            rig,
            &self.locals,
            &mut self.globals,
            &mut self.globals_ready,
            &mut self.chain_scratch,
        );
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

    /// Evaluate a multi-layer [`AnimationState3d`] on the CPU into `self.pose`, `self.globals`, and
    /// `self.joint_matrices` with zero steady-state heap allocations (`REN-6`, `ARCH-4`).
    pub fn evaluate_state(
        &mut self,
        world: &World,
        loaded: &LoadedGlbModel,
        state: &AnimationState3d,
        world_matrix: Mat4,
        dt_seconds: f32,
    ) -> Result<(), RigError> {
        self.evaluate_state_with_pose(world, loaded, state, None, world_matrix, dt_seconds)
    }

    pub(crate) fn evaluate_state_with_pose(
        &mut self,
        world: &World,
        loaded: &LoadedGlbModel,
        state: &AnimationState3d,
        bone_pose: Option<&BonePose3d>,
        world_matrix: Mat4,
        dt_seconds: f32,
    ) -> Result<(), RigError> {
        let rig = &loaded.rig;
        set_pose_rest(&mut self.pose, rig);

        let dt = if dt_seconds.is_finite() && dt_seconds > 0.0 {
            dt_seconds
        } else {
            0.0
        };

        // 1. Update dual-mode cursors and resolve clip indices for each layer slot.
        let mut resolved_clips: [Option<usize>; MAX_ANIM_LAYERS] = [None; MAX_ANIM_LAYERS];
        let mut weights: [f32; MAX_ANIM_LAYERS] = [0.0; MAX_ANIM_LAYERS];
        let mut times: [f32; MAX_ANIM_LAYERS] = [0.0; MAX_ANIM_LAYERS];
        let mut is_masked: [bool; MAX_ANIM_LAYERS] = [false; MAX_ANIM_LAYERS];
        let mut total_unmasked_base = 0.0_f32;

        for i in 0..MAX_ANIM_LAYERS {
            let layer = &state.layers[i];
            let cursor = &mut self.cursors[i];
            let key = (layer.clip.0, layer.clip_hash, layer.clip_index);

            if !cursor.initialized || cursor.last_ecs_key != key {
                cursor.render_time = layer.time;
                cursor.render_weight = layer.weight.clamp(0.0, 1.0);
                cursor.initialized = true;
            } else {
                let retriggered = (!cursor.last_ecs_playing && layer.playing)
                    || (cursor.last_ecs_fade_target <= 0.0 && layer.fade_target > 0.0);
                let faded_out = layer.fade_rate > 0.0
                    && layer.fade_target <= 0.0
                    && cursor.render_weight <= 0.0;
                if (layer.time - cursor.last_ecs_time).abs() > 1e-6 || retriggered {
                    cursor.render_time = layer.time;
                } else if layer.playing && !state.paused && dt > 0.0 && !faded_out {
                    cursor.render_time += dt * layer.speed * state.playback_rate;
                }

                if (layer.weight - cursor.last_ecs_weight).abs() > 1e-6 || layer.fade_rate <= 0.0 {
                    cursor.render_weight = layer.weight.clamp(0.0, 1.0);
                } else if !state.paused && dt > 0.0 {
                    let target = layer.fade_target.clamp(0.0, 1.0);
                    let step = layer.fade_rate * dt;
                    if cursor.render_weight < target {
                        cursor.render_weight = (cursor.render_weight + step).min(target);
                    } else if cursor.render_weight > target {
                        cursor.render_weight = (cursor.render_weight - step).max(target);
                    }
                }
            }
            cursor.last_ecs_key = key;
            cursor.last_ecs_time = layer.time;
            cursor.last_ecs_weight = layer.weight;
            cursor.last_ecs_fade_target = layer.fade_target;
            cursor.last_ecs_playing = layer.playing;

            let w = cursor.render_weight.clamp(0.0, 1.0);
            weights[i] = w;
            times[i] = cursor.render_time;
            let masked = layer.bone_mask != u64::MAX || layer.mask_root != SymbolId::EMPTY;
            is_masked[i] = masked;

            if w > 0.0
                && let Some(clip_idx) = resolve_clip_index(world, loaded, layer)
            {
                resolved_clips[i] = Some(clip_idx);
                if !layer.additive && !masked {
                    total_unmasked_base += w;
                }
            }
        }

        // 2. Unmasked base layers: accumulate normalized blend to prevent T-pose dip during cross-fades.
        let mut unmasked_acc = 0.0_f32;
        for i in 0..MAX_ANIM_LAYERS {
            let layer = &state.layers[i];
            if layer.additive || is_masked[i] {
                continue;
            }
            let Some(clip_idx) = resolved_clips[i] else {
                continue;
            };
            let w = weights[i];
            let wrap = if layer.looping {
                Wrap::Loop
            } else {
                Wrap::Clamp
            };
            let clip = &rig.clips[clip_idx];
            if unmasked_acc == 0.0 {
                self.pose.sample(rig, clip, times[i], wrap);
                unmasked_acc = w;
            } else {
                self.layer_pose.sample(rig, clip, times[i], wrap);
                unmasked_acc += w;
                self.pose.blend(&self.layer_pose, w / unmasked_acc);
            }
        }
        if total_unmasked_base > 0.0 && total_unmasked_base < 1.0 {
            set_pose_rest(&mut self.ref_pose, rig);
            self.pose.blend(&self.ref_pose, 1.0 - total_unmasked_base);
        }

        // 3. Masked override layers (e.g. upper-body wave via `mask_root` or `bone_mask`).
        for i in 0..MAX_ANIM_LAYERS {
            let layer = &state.layers[i];
            if layer.additive || !is_masked[i] {
                continue;
            }
            let Some(clip_idx) = resolved_clips[i] else {
                continue;
            };
            let w = weights[i];
            let wrap = if layer.looping {
                Wrap::Loop
            } else {
                Wrap::Clamp
            };
            fill_node_mask(&mut self.node_mask, world, loaded, layer);
            self.layer_pose
                .sample(rig, &rig.clips[clip_idx], times[i], wrap);
            blend_masked_pose(&mut self.pose, &self.layer_pose, rig, &self.node_mask, w);
        }

        // 4. Additive layers (delta from clip `t = 0.0`, full or bone-masked).
        for i in 0..MAX_ANIM_LAYERS {
            let layer = &state.layers[i];
            if !layer.additive {
                continue;
            }
            let Some(clip_idx) = resolved_clips[i] else {
                continue;
            };
            let w = weights[i];
            let wrap = if layer.looping {
                Wrap::Loop
            } else {
                Wrap::Clamp
            };
            let clip = &rig.clips[clip_idx];
            self.layer_pose.sample(rig, clip, times[i], wrap);
            self.ref_pose.sample(rig, clip, 0.0, Wrap::Clamp);
            if !is_masked[i] {
                self.pose.add(&self.layer_pose, &self.ref_pose, w);
            } else {
                fill_node_mask(&mut self.node_mask, world, loaded, layer);
                add_masked_pose(
                    &mut self.pose,
                    &self.layer_pose,
                    &self.ref_pose,
                    rig,
                    &self.node_mask,
                    w,
                );
            }
        }

        // 5. Optional secondary spring-bone motion.
        if state.spring_bones_enabled
            && let Some(spring) = &mut self.spring_bones
        {
            spring.step(rig, &mut self.pose, world_matrix, Vec3::ZERO, dt);
        }

        // 6. Apply local overrides once for both attachments and skinning.
        if let Some(overrides) = bone_pose {
            blend_bone_pose(&mut self.pose, overrides);
        }

        // 7. Compose local matrices, model-space globals (for `BoneAttachment3d`), and skin joint matrices.
        self.pose.local_matrices(&mut self.locals);
        compute_node_globals(
            rig,
            &self.locals,
            &mut self.globals,
            &mut self.globals_ready,
            &mut self.chain_scratch,
        );
        rig.joint_matrices(&self.locals, &mut self.joint_matrices)?;
        Ok(())
    }

    /// Evaluate a multi-layer [`AnimationState3d`] and upload joint matrices / morph weights to
    /// `scene` only when the exact deformation hash changed (`REN-6`, `ARCH-4`).
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_state_and_sync(
        &mut self,
        world: &World,
        loaded: &LoadedGlbModel,
        state: &AnimationState3d,
        world_matrix: Mat4,
        dt_seconds: f32,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        instance: InstanceId,
        tracker: &mut DeformationDirtyTracker,
    ) -> Result<bool, String> {
        self.evaluate_state(world, loaded, state, world_matrix, dt_seconds)
            .map_err(|err| format!("Rig::joint_matrices failed: {err}"))?;
        self.sync_pose(scene, queue, instance, tracker)
    }

    pub(crate) fn sync_pose(
        &self,
        scene: &mut Scene,
        queue: &wgpu::Queue,
        instance: InstanceId,
        tracker: &mut DeformationDirtyTracker,
    ) -> Result<bool, String> {
        // Pass `actively_animating = false` so exact FNV-1a hashes upload whenever matrices
        // actually change while skipping redundant GPU uploads on paused/clamped/idle rigs.
        tracker.sync_deformation(
            scene,
            queue,
            instance,
            self.joint_matrices.matrices(),
            &self.pose.morph_weights,
            false,
        )
    }
}

fn resolve_clip_index(
    world: &World,
    loaded: &LoadedGlbModel,
    layer: &AnimationClipLayer3d,
) -> Option<usize> {
    if layer.clip != SymbolId::EMPTY {
        let name = world.arena().resolve_symbol(layer.clip)?;
        return loaded.clip_by_hash.get(&fnv1a_64(name.as_bytes())).copied();
    }
    if layer.clip_hash != 0 {
        return loaded.clip_by_hash.get(&layer.clip_hash).copied();
    }
    let idx = usize::from(layer.clip_index);
    (idx < loaded.rig.clips.len()).then_some(idx)
}

fn set_pose_rest(pose: &mut Pose, rig: &Rig) {
    pose.nodes.clear();
    pose.nodes.extend(rig.nodes.iter().map(|node| node.rest));
    pose.morph_weights.clear();
    pose.morph_weights
        .extend(rig.morph_weights.iter().map(|w| w.rest));
}

fn fill_node_mask(
    mask: &mut Vec<bool>,
    world: &World,
    loaded: &LoadedGlbModel,
    layer: &AnimationClipLayer3d,
) {
    let node_count = loaded.rig.nodes.len();
    mask.clear();
    if layer.mask_root != SymbolId::EMPTY {
        mask.resize(node_count, false);
        if let Some(root_name) = world.arena().resolve_symbol(layer.mask_root)
            && let Some(&root_idx) = loaded.node_by_hash.get(&fnv1a_64(root_name.as_bytes()))
            && let Some(subtree) = loaded.subtree_nodes.get(root_idx)
        {
            for &node_idx in subtree {
                if node_idx < node_count {
                    mask[node_idx] = true;
                }
            }
        }
    } else {
        mask.resize(node_count, true);
    }

    if layer.bone_mask != u64::MAX {
        for (n, allowed) in mask.iter_mut().enumerate() {
            if *allowed {
                let bit = (layer.bone_mask >> n.min(63)) & 1;
                *allowed = bit != 0;
            }
        }
    }
}

fn blend_bone_pose(pose: &mut Pose, overrides: &BonePose3d) {
    let weight = overrides.weight.clamp(0.0, 1.0);
    if weight == 0.0 || weight.is_nan() {
        return;
    }
    for (index, (node, &rotation)) in pose.nodes.iter_mut().zip(&overrides.rotations).enumerate() {
        if overrides.mask & (1 << index) != 0 {
            node.rotation = shortest_slerp(node.rotation, rotation, weight);
        }
    }
    if let Ok(index) = usize::try_from(overrides.translation_node)
        && let Some(node) = pose.nodes.get_mut(index)
    {
        node.translation = node.translation.lerp(overrides.translation, weight);
    }
}

fn blend_masked_pose(dst: &mut Pose, src: &Pose, rig: &Rig, node_mask: &[bool], weight: f32) {
    let w = if weight > 0.0 { weight.min(1.0) } else { 0.0 };
    if w == 0.0 {
        return;
    }
    for (n, (d, s)) in dst.nodes.iter_mut().zip(&src.nodes).enumerate() {
        if node_mask.get(n).copied().unwrap_or(false) {
            d.translation = d.translation.lerp(s.translation, w);
            d.rotation = shortest_slerp(d.rotation, s.rotation, w);
            d.scale = d.scale.lerp(s.scale, w);
        }
    }
    for (m, (d, &s)) in dst
        .morph_weights
        .iter_mut()
        .zip(&src.morph_weights)
        .enumerate()
    {
        if let Some(mw) = rig.morph_weights.get(m)
            && node_mask.get(mw.node).copied().unwrap_or(false)
        {
            *d += (s - *d) * w;
        }
    }
}

fn add_masked_pose(
    dst: &mut Pose,
    add: &Pose,
    reference: &Pose,
    rig: &Rig,
    node_mask: &[bool],
    weight: f32,
) {
    if weight.is_nan() || weight == 0.0 {
        return;
    }
    for (n, (d, (a, r))) in dst
        .nodes
        .iter_mut()
        .zip(add.nodes.iter().zip(&reference.nodes))
        .enumerate()
    {
        if node_mask.get(n).copied().unwrap_or(false) {
            d.translation += (a.translation - r.translation) * weight;
            let delta = unit_quat(r.rotation).conjugate() * unit_quat(a.rotation);
            d.rotation =
                unit_quat(unit_quat(d.rotation) * shortest_slerp(Quat::IDENTITY, delta, weight));
            d.scale += (a.scale - r.scale) * weight;
        }
    }
    for (m, (d, (&a, &r))) in dst
        .morph_weights
        .iter_mut()
        .zip(add.morph_weights.iter().zip(&reference.morph_weights))
        .enumerate()
    {
        if let Some(mw) = rig.morph_weights.get(m)
            && node_mask.get(mw.node).copied().unwrap_or(false)
        {
            *d += (a - r) * weight;
        }
    }
}

fn compute_node_globals(
    rig: &Rig,
    locals: &[Mat4],
    globals: &mut Vec<Mat4>,
    ready: &mut Vec<bool>,
    chain: &mut Vec<usize>,
) {
    let n = rig.nodes.len();
    globals.clear();
    globals.resize(n, Mat4::IDENTITY);
    ready.clear();
    ready.resize(n, false);

    if locals.len() != n {
        return;
    }

    for start in 0..n {
        if ready[start] {
            continue;
        }
        chain.clear();
        let mut at = start;
        let mut above = Mat4::IDENTITY;
        loop {
            if ready[at] {
                above = globals[at];
                break;
            }
            chain.push(at);
            match rig.nodes[at].parent {
                Some(parent) if parent < n && chain.len() < n => at = parent,
                _ => break,
            }
        }
        for &node in chain.iter().rev() {
            above *= locals[node];
            globals[node] = above;
            ready[node] = true;
        }
    }
}

#[inline]
fn unit_quat(q: Quat) -> Quat {
    Quat::from_vec4(Vec4::from(q).normalize_or(Vec4::W))
}

#[inline]
fn shortest_slerp(from: Quat, to: Quat, t: f32) -> Quat {
    let (from, mut to) = (Vec4::from(unit_quat(from)), Vec4::from(unit_quat(to)));
    let mut cos = from.dot(to);
    if cos < 0.0 {
        to = -to;
        cos = -cos;
    }
    let sin_sq = 1.0 - cos * cos;
    let (from_scale, to_scale) = if sin_sq > f32::EPSILON {
        let sin = sin_sq.sqrt();
        let angle = cos.clamp(-1.0, 1.0).acos();
        (((1.0 - t) * angle).sin() / sin, (t * angle).sin() / sin)
    } else {
        (1.0 - t, t)
    };
    Quat::from_vec4(from * from_scale + to * to_scale).normalize()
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
