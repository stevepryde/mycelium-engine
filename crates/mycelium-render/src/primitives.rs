//! Built-in procedural primitive models (`Box`, `Sphere`, `Capsule`) pre-registered for `Mesh3d`.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use glam::Vec3;
use sgl_3d::{MaterialId, ModelId, ModelMesh, PreparedModel, Scene, asset::Vertex};

/// Pre-registered `sgl-3d` models for `Mesh3d::primitive_kind` (`0 = Box, 1 = Sphere, 2 = Capsule`).
#[derive(Clone, Copy, Debug)]
pub struct BuiltinPrimitiveModels {
    pub unit_box: ModelId,
    pub unit_sphere: ModelId,
    pub unit_capsule: ModelId,
    pub default_material: MaterialId,
}

impl BuiltinPrimitiveModels {
    /// Register the default PBR material and the three primitive models once at startup.
    pub fn register(
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Self, String> {
        let mats = scene
            .add_materials(
                device,
                queue,
                &[sgl_3d::asset::Material {
                    name: "mycelium-default-pbr".into(),
                    base: [1.0, 1.0, 1.0, 1.0],
                    roughness: 0.6,
                    metallic: 0.0,
                    ..Default::default()
                }],
                &[],
            )
            .map_err(|e| format!("failed to register default material: {e}"))?;
        let default_material = mats[0];

        let unit_box =
            register_single_mesh(scene, device, queue, default_material, build_unit_box())?;
        let unit_sphere = register_single_mesh(
            scene,
            device,
            queue,
            default_material,
            build_uv_sphere(24, 16),
        )?;
        let unit_capsule =
            register_single_mesh(scene, device, queue, default_material, build_capsule(24, 8))?;

        Ok(Self {
            unit_box,
            unit_sphere,
            unit_capsule,
            default_material,
        })
    }

    /// Resolve a `Mesh3d::primitive_kind` (`0`, `1`, `2`) to its pre-registered [`ModelId`].
    #[must_use]
    pub const fn model_for_primitive(self, primitive_kind: u32) -> Option<ModelId> {
        match primitive_kind {
            0 => Some(self.unit_box),
            1 => Some(self.unit_sphere),
            2 => Some(self.unit_capsule),
            _ => None,
        }
    }
}

fn register_single_mesh(
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    material: MaterialId,
    (vertices, indices): (Vec<Vertex>, Vec<u32>),
) -> Result<ModelId, String> {
    let prepared = PreparedModel::new(vec![ModelMesh {
        vertices,
        indices,
        material,
        deformation: Default::default(),
    }])
    .map_err(|e| format!("failed to prepare primitive model: {e}"))?;
    scene
        .add_model(device, queue, prepared)
        .map_err(|e| format!("failed to add primitive model: {e}"))
}

fn make_vertex(position: Vec3, normal: Vec3, uv: [f32; 2]) -> Vertex {
    let n = normal.normalize_or(Vec3::Y);
    Vertex {
        position: position.to_array(),
        normal: n.to_array(),
        uv,
        uv1: [0.0; 2],
        color: [1.0; 4],
        lightmap_uv: [0.0; 2],
        lightmap_bounds: [0.0, 0.0, 1.0, 1.0],
        tangent: [0.0; 4],
    }
}

/// 1x1x1 unit cube centered at the origin with outward face normals.
fn build_unit_box() -> (Vec<Vertex>, Vec<u32>) {
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (axis, u, v) in [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (Vec3::Z, Vec3::X, Vec3::Y),
    ] {
        for sign in [-1.0_f32, 1.0_f32] {
            let base = vertices.len() as u32;
            let normal = axis * sign;
            for (x, y) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let pos = axis * (sign * 0.5) + u * (x * 0.5) + v * (y * sign * 0.5);
                vertices.push(make_vertex(pos, normal, [(x + 1.0) * 0.5, (y + 1.0) * 0.5]));
            }
            indices.extend([0, 1, 2, 0, 2, 3].map(|i| base + i));
        }
    }
    (vertices, indices)
}

/// Unit-diameter UV sphere (`radius = 0.5`) centered at the origin.
fn build_uv_sphere(sectors: u32, stacks: u32) -> (Vec<Vertex>, Vec<u32>) {
    let radius = 0.5_f32;
    let mut vertices = Vec::with_capacity(((stacks + 1) * (sectors + 1)) as usize);
    let mut indices = Vec::with_capacity((stacks * sectors * 6) as usize);

    for st in 0..=stacks {
        let v = st as f32 / stacks as f32;
        let phi = FRAC_PI_2 - v * PI;
        let cos_phi = phi.cos();
        let sin_phi = phi.sin();
        for sec in 0..=sectors {
            let u = sec as f32 / sectors as f32;
            let theta = u * TAU;
            let dir = Vec3::new(cos_phi * theta.cos(), sin_phi, cos_phi * theta.sin());
            vertices.push(make_vertex(dir * radius, dir, [u, v]));
        }
    }

    let stride = sectors + 1;
    for st in 0..stacks {
        for sec in 0..sectors {
            let a = st * stride + sec;
            let b = a + stride;
            let c = a + 1;
            let d = b + 1;
            if st != 0 {
                indices.extend([a, b, c]);
            }
            if st + 1 != stacks {
                indices.extend([c, b, d]);
            }
        }
    }
    (vertices, indices)
}

/// Y-aligned unit capsule (`radius = 0.5`, `half_height = 0.5`, total height `2.0`).
fn build_capsule(sectors: u32, hemi_rings: u32) -> (Vec<Vertex>, Vec<u32>) {
    let radius = 0.5_f32;
    let half_cyl = 0.5_f32;
    let total_rings = hemi_rings * 2 + 1;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();

    for ring in 0..=total_rings {
        let (y_offset, ring_r, ny) = if ring <= hemi_rings {
            let t = ring as f32 / hemi_rings as f32;
            let angle = FRAC_PI_2 * (1.0 - t);
            (
                half_cyl + angle.sin() * radius,
                angle.cos() * radius,
                angle.sin(),
            )
        } else {
            let t = (ring - hemi_rings - 1) as f32 / hemi_rings as f32;
            let angle = FRAC_PI_2 * t;
            (
                -half_cyl - angle.sin() * radius,
                angle.cos() * radius,
                -angle.sin(),
            )
        };
        let xz_n = (1.0 - ny * ny).max(0.0).sqrt();
        let v = ring as f32 / total_rings as f32;
        for sec in 0..=sectors {
            let u = sec as f32 / sectors as f32;
            let theta = u * TAU;
            let cx = theta.cos();
            let cz = theta.sin();
            let pos = Vec3::new(ring_r * cx, y_offset, ring_r * cz);
            let normal = Vec3::new(xz_n * cx, ny, xz_n * cz);
            vertices.push(make_vertex(pos, normal, [u, v]));
        }
    }

    let stride = sectors + 1;
    for ring in 0..total_rings {
        for sec in 0..sectors {
            let a = ring * stride + sec;
            let b = a + stride;
            let c = a + 1;
            let d = b + 1;
            indices.extend([a, b, c, c, b, d]);
        }
    }
    (vertices, indices)
}
