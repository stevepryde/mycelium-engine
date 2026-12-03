//! Pose animated models from their `animation3d` and `bone_rotation3d`
//! children, with SGL's clip sampler, for the frame being drawn.

use std::collections::HashMap;
use std::sync::Arc;

use mycelium_client::animation::{Pose, Wrap};
use mycelium_client::deformation::{Rig, Transform};
use mycelium_client::{Deformation3d, Mat4, Quat};
use mycelium_core::{Diagnostic, EntityId, Value, World};

use super::Drawing;

/// A deforming model's rig with its node and clip names resolved.
pub(crate) struct RigInfo {
    pub(crate) rig: Arc<Rig>,
    nodes: HashMap<String, usize>,
    clips: HashMap<String, usize>,
}

impl RigInfo {
    /// None for a model with nothing to pose.
    pub(crate) fn new(rig: Arc<Rig>) -> Option<Self> {
        if rig.nodes.is_empty() {
            return None;
        }
        let nodes = rig
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(i, node)| Some((node.name.clone()?, i)))
            .collect();
        let clips = rig
            .clips
            .iter()
            .enumerate()
            .filter_map(|(i, clip)| Some((clip.name.clone()?, i)))
            .collect();
        Some(Self { rig, nodes, clips })
    }

    pub(crate) fn node(&self, name: &str) -> Option<usize> {
        self.nodes.get(name).copied()
    }
}

/// A model's rig decoded from its GLB without a GPU, to pose an entity the
/// way the client draws it: in tests, tools and checks of authored motion.
pub struct ModelRig(RigInfo);

impl ModelRig {
    /// None for a model with no skin, morph targets or animation.
    pub fn from_glb(bytes: &[u8]) -> Result<Option<Self>, String> {
        let asset = mycelium_client::asset::load_slice(bytes).map_err(|e| e.to_string())?;
        Ok(RigInfo::new(Arc::new(asset.rig)).map(Self))
    }

    /// Each named node's transform in the model's space at rest.
    pub fn rest(&self) -> HashMap<String, Mat4> {
        let rest: Vec<Transform> = self.0.rig.nodes.iter().map(|node| node.rest).collect();
        let globals = globals(&self.0.rig, &rest);
        self.0
            .nodes
            .iter()
            .map(|(name, &node)| (name.clone(), globals[node]))
            .collect()
    }

    /// The bones of `entity`'s model as its `animation3d` and
    /// `bone_rotation3d` children pose them at the end of the latest step:
    /// each named node's transform in the model's space. A misnamed clip
    /// or bone is an error.
    pub fn pose(&self, world: &World, entity: EntityId) -> Result<HashMap<String, Mat4>, String> {
        let mut problems = Vec::new();
        let pose = pose(world, entity, &self.0, &mut problems);
        if !problems.is_empty() {
            let messages: Vec<String> = problems.into_iter().map(|(_, message)| message).collect();
            return Err(messages.join("; "));
        }
        let globals = globals(&self.0.rig, &pose.nodes);
        Ok(self
            .0
            .nodes
            .iter()
            .map(|(name, &node)| (name.clone(), globals[node]))
            .collect())
    }
}

/// An entity's posed model: each node's transform in the model's space.
pub(crate) struct Posed {
    pub(crate) info: Arc<RigInfo>,
    pub(crate) globals: Vec<Mat4>,
}

/// A model's pose as it was shown, to interpolate the next ones from.
pub(crate) struct ShownPose {
    info: Arc<RigInfo>,
    pose: Pose,
}

struct Layer {
    clip: usize,
    time: f32,
    wrap: Wrap,
    weight: f32,
    layer: i64,
    additive: bool,
    mask: Vec<bool>,
}

impl Drawing {
    /// `id`'s pose `alpha` of the way from where the previous step left it
    /// to where the latest one did. Blending whole poses, rather than
    /// winding clip times back, also smooths what scripts set each step:
    /// clip times, fades, swapped clips and turned bones.
    fn pose_at(
        &self,
        world: &World,
        id: EntityId,
        info: &Arc<RigInfo>,
        alpha: f32,
        problems: &mut Problems,
    ) -> Pose {
        let mut now = pose(world, id, info, problems);
        if alpha < 1.0
            && let Some(before) = self.previous.poses.get(&id)
            && Arc::ptr_eq(&before.info, info)
        {
            blend(&before.pose, &mut now, alpha);
        }
        now
    }

    /// Every rigged model's pose as shown `alpha` through the latest step.
    pub(super) fn shown_poses(&self, world: &World, alpha: f32) -> HashMap<EntityId, ShownPose> {
        world
            .entities_with(&["mesh3d"])
            .filter_map(|id| {
                let path = world.field(id, "mesh3d", "model").and_then(Value::as_str)?;
                let info = self.models.rig(path)?;
                let pose = self.pose_at(world, id, &info, alpha, &mut Vec::new());
                Some((id, ShownPose { info, pose }))
            })
            .collect()
    }

    /// Pose every drawn model that has a rig. Bone attachments read the
    /// globals; the deformations go to the client with each mesh.
    pub(super) fn pose_models(
        &mut self,
        world: &World,
        alpha: f32,
        reports: &mut Vec<Diagnostic>,
    ) -> (HashMap<EntityId, Posed>, HashMap<EntityId, Deformation3d>) {
        let mut posed = HashMap::new();
        let mut deformations = HashMap::new();
        for id in world.entities_with(&["mesh3d"]) {
            let Some(path) = world.field(id, "mesh3d", "model").and_then(Value::as_str) else {
                continue;
            };
            let Some(info) = self.models.rig(path) else {
                continue;
            };
            let mut problems = Vec::new();
            let pose = self.pose_at(world, id, &info, alpha, &mut problems);
            for (key, message) in problems {
                self.once(reports, &key, || message);
            }
            let globals = globals(&info.rig, &pose.nodes);
            let joints = info
                .rig
                .joints
                .iter()
                .map(|joint| globals[joint.node] * joint.inverse_bind)
                .collect();
            deformations.insert(
                id,
                Deformation3d {
                    joints,
                    morph_weights: pose.morph_weights,
                },
            );
            posed.insert(id, Posed { info, globals });
        }
        (posed, deformations)
    }
}

/// A problem with an authored name, keyed so it is reported once.
type Problems = Vec<(String, String)>;

/// `id`'s pose from its `animation3d` and `bone_rotation3d` children at the
/// end of the latest step.
pub(crate) fn pose(world: &World, id: EntityId, info: &RigInfo, problems: &mut Problems) -> Pose {
    let rig = &info.rig;
    let mut layers = Vec::new();
    for &child in world.children(id) {
        let Some(c) = world.component(child, "animation3d") else {
            continue;
        };
        let float = |name| c.get(name).and_then(Value::as_f64).unwrap_or(0.0) as f32;
        let flag = |name| c.get(name).and_then(Value::as_bool).unwrap_or(false);
        let name = c.get("clip").and_then(Value::as_str).unwrap_or("");
        let weight = if float("fade") > 0.0 {
            float("blend")
        } else {
            float("weight")
        };
        if name.is_empty() || weight.is_nan() || weight <= 0.0 {
            continue;
        }
        let Some(&clip) = info.clips.get(name) else {
            let mut known: Vec<&str> = info.clips.keys().map(String::as_str).collect();
            known.sort_unstable();
            problems.push((
                    format!("animation3d {child} clip {name}"),
                    format!(
                        "entity {child}: animation3d.clip `{name}` is not in the parent's model; it has {}",
                        known.join(", ")
                    ),
                ));
            continue;
        };
        let looping = flag("loop");
        let mut time = float("time");
        if flag("normalized") {
            time = if looping {
                time.rem_euclid(1.0)
            } else {
                time.clamp(0.0, 1.0)
            };
            time *= rig.clips[clip].duration();
        }
        let mask = mask(problems, child, info, &c);
        layers.push(Layer {
            clip,
            time,
            wrap: if looping { Wrap::Loop } else { Wrap::Clamp },
            weight,
            layer: c.get("layer").and_then(Value::as_i64).unwrap_or(0),
            additive: flag("additive"),
            mask,
        });
    }
    layers.sort_by_key(|layer| layer.layer);

    let morph_nodes: Vec<usize> = rig.morph_weights.iter().map(|w| w.node).collect();
    let mut pose = Pose::rest(rig);
    let mut sample = Pose::default();
    let mut reference = Pose::default();
    let mut mixed = Pose::default();
    let mut node_total = vec![0f32; rig.nodes.len()];
    let mut start = 0;
    while start < layers.len() {
        let end = start
            + layers[start..]
                .iter()
                .take_while(|layer| layer.layer == layers[start].layer)
                .count();
        let group = &layers[start..end];
        // Mix the overriding clips of this layer bone by bone.
        mixed.clone_from(&pose);
        node_total.fill(0.0);
        for layer in group.iter().filter(|layer| !layer.additive) {
            sample.sample(rig, &rig.clips[layer.clip], layer.time, layer.wrap);
            for (n, include) in layer.mask.iter().enumerate() {
                if !include {
                    continue;
                }
                node_total[n] += layer.weight;
                let share = layer.weight / node_total[n];
                mixed.nodes[n] = mix(mixed.nodes[n], sample.nodes[n], share);
            }
            for (m, &node) in morph_nodes.iter().enumerate() {
                if layer.mask[node] && node_total[node] > 0.0 {
                    let share = layer.weight / node_total[node];
                    mixed.morph_weights[m] +=
                        (sample.morph_weights[m] - mixed.morph_weights[m]) * share;
                }
            }
        }
        // The lowest layer shows in full: two clips fading at different
        // rates must not reveal the bind pose between them. Higher layers
        // override it by their total weight.
        let strength = |total: f32| if start == 0 { 1.0 } else { total.min(1.0) };
        for (n, &total) in node_total.iter().enumerate() {
            if total > 0.0 {
                pose.nodes[n] = mix(pose.nodes[n], mixed.nodes[n], strength(total));
            }
        }
        for (m, &node) in morph_nodes.iter().enumerate() {
            let total = node_total[node];
            if total > 0.0 {
                pose.morph_weights[m] +=
                    (mixed.morph_weights[m] - pose.morph_weights[m]) * strength(total);
            }
        }
        for layer in group.iter().filter(|layer| layer.additive) {
            let clip = &rig.clips[layer.clip];
            sample.sample(rig, clip, layer.time, layer.wrap);
            reference.sample(rig, clip, 0.0, Wrap::Clamp);
            add(&mut pose, &sample, &reference, layer, &morph_nodes);
        }
        start = end;
    }
    turn_bones(world, id, info, &mut pose, problems);
    pose
}

/// Which nodes a clip poses: those under `mask` (all when it is empty),
/// less those under `exclude`.
fn mask(
    problems: &mut Problems,
    child: EntityId,
    info: &RigInfo,
    c: &mycelium_core::Component<'_>,
) -> Vec<bool> {
    let mut roots = |field: &str| -> Vec<usize> {
        let names = c.get(field).and_then(Value::as_list).unwrap_or(&[]);
        names
                .iter()
                .filter_map(Value::as_str)
                .filter_map(|name| {
                    let found = info.node(name);
                    if found.is_none() {
                        problems.push((
                            format!("animation3d {child} {field} {name}"),
                            format!("entity {child}: animation3d.{field} names `{name}`, which is not a bone of the parent's model"),
                        ));
                    }
                    found
                })
                .collect()
    };
    let mask = roots("mask");
    let exclude = roots("exclude");
    let nodes = &info.rig.nodes;
    let under = |mut node: usize, roots: &[usize]| loop {
        if roots.contains(&node) {
            return true;
        }
        match nodes[node].parent {
            Some(parent) if parent < nodes.len() => node = parent,
            _ => return false,
        }
    };
    (0..nodes.len())
        .map(|n| (mask.is_empty() || under(n, &mask)) && !under(n, &exclude))
        .collect()
}

fn turn_bones(
    world: &World,
    id: EntityId,
    info: &RigInfo,
    pose: &mut Pose,
    problems: &mut Problems,
) {
    for &child in world.children(id) {
        let Some(c) = world.component(child, "bone_rotation3d") else {
            continue;
        };
        let name = c.get("bone").and_then(Value::as_str).unwrap_or("");
        let Some(bone) = info.node(name) else {
            problems.push((
                    format!("bone_rotation3d {child} {name}"),
                    format!("entity {child}: bone_rotation3d.bone `{name}` is not a bone of the parent's model"),
                ));
            continue;
        };
        let weight = c.get("weight").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        let Some((x, y, z)) = c.get("rotation").and_then(Value::as_vec3) else {
            continue;
        };
        let weight = weight.clamp(0.0, 1.0);
        let turn = Quat::from_euler(mycelium_client::EulerRot::XYZ, x as f32, y as f32, z as f32);
        // Turn about the joint in the model's axes: express the turn in
        // the parent's frame so the bone's position stays put.
        let parent = match info.rig.nodes[bone].parent {
            Some(parent) => {
                globals(&info.rig, &pose.nodes)[parent]
                    .to_scale_rotation_translation()
                    .1
            }
            None => Quat::IDENTITY,
        };
        let node = &mut pose.nodes[bone];
        let current = parent * node.rotation;
        let target = if c.get("absolute").and_then(Value::as_bool) == Some(true) {
            // Replace the clips' orientation: the turn from the rest pose.
            let rest: Vec<Transform> = info.rig.nodes.iter().map(|node| node.rest).collect();
            let rest = globals(&info.rig, &rest)[bone]
                .to_scale_rotation_translation()
                .1;
            turn * rest
        } else {
            turn * current
        };
        let turned = shortest_slerp(current, target, weight);
        node.rotation = (parent.inverse() * turned).normalize();
    }
}

/// Move `now` back towards `before`: `now` at `t` = 1. Poses of another
/// shape (a reloaded model) are left as they are.
fn blend(before: &Pose, now: &mut Pose, t: f32) {
    if before.nodes.len() != now.nodes.len()
        || before.morph_weights.len() != now.morph_weights.len()
    {
        return;
    }
    for (node, &was) in now.nodes.iter_mut().zip(&before.nodes) {
        *node = mix(was, *node, t);
    }
    for (weight, &was) in now.morph_weights.iter_mut().zip(&before.morph_weights) {
        *weight = was + (*weight - was) * t;
    }
}

fn mix(a: Transform, b: Transform, t: f32) -> Transform {
    Transform {
        translation: a.translation.lerp(b.translation, t),
        rotation: shortest_slerp(a.rotation, b.rotation, t),
        scale: a.scale.lerp(b.scale, t),
    }
}

fn shortest_slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let b = if a.dot(b) < 0.0 { -b } else { b };
    a.slerp(b, t).normalize()
}

fn add(pose: &mut Pose, additive: &Pose, reference: &Pose, layer: &Layer, morph_nodes: &[usize]) {
    let w = layer.weight;
    for (n, include) in layer.mask.iter().enumerate() {
        if !include {
            continue;
        }
        let (a, r) = (additive.nodes[n], reference.nodes[n]);
        let node = &mut pose.nodes[n];
        node.translation += (a.translation - r.translation) * w;
        let delta = (r.rotation.conjugate() * a.rotation).normalize();
        node.rotation = (node.rotation * shortest_slerp(Quat::IDENTITY, delta, w)).normalize();
        node.scale += (a.scale - r.scale) * w;
    }
    for (m, &node) in morph_nodes.iter().enumerate() {
        if layer.mask[node] {
            pose.morph_weights[m] += (additive.morph_weights[m] - reference.morph_weights[m]) * w;
        }
    }
}

/// Each node's transform in the model's space. Parents may follow children.
pub(crate) fn globals(rig: &Rig, nodes: &[Transform]) -> Vec<Mat4> {
    let mut globals: Vec<Option<Mat4>> = vec![None; nodes.len()];
    let mut chain = Vec::new();
    for start in 0..nodes.len() {
        let mut at = start;
        let mut above = Mat4::IDENTITY;
        chain.clear();
        loop {
            if let Some(known) = globals[at] {
                above = known;
                break;
            }
            chain.push(at);
            match rig.nodes[at].parent {
                Some(parent) if parent < nodes.len() && chain.len() <= nodes.len() => at = parent,
                _ => break,
            }
        }
        for &node in chain.iter().rev() {
            above *= nodes[node].matrix();
            globals[node] = Some(above);
        }
    }
    globals.into_iter().map(Option::unwrap_or_default).collect()
}
