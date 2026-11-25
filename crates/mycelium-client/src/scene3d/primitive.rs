//! Unit cube and sphere for RON blockouts. Each face uses a right-handed basis.

use sgl_2d::canvas::{Gpu, srgb_to_linear};
use sgl_3d::asset::{Material, Vertex};
use sgl_3d::glam::Vec3;
use sgl_3d::{MaterialId, ModelId, ModelMesh, PreparedModel, Scene, SceneError};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Shape {
    Box,
    Sphere,
}

pub(super) fn upload(
    gpu: &Gpu,
    scene: &mut Scene,
    shape: Shape,
    color: [f32; 4],
) -> Result<(ModelId, MaterialId), SceneError> {
    let [r, g, b, a] = color;
    let material = Material {
        base: [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b), a],
        metallic: 0.,
        ..Default::default()
    };
    let material = scene.add_materials(&gpu.device, &gpu.queue, &[material], &[])?[0];
    // Subdivide the cube faces and project them onto a sphere to avoid pole singularities.
    let n = match shape {
        Shape::Box => 1,
        Shape::Sphere => 8,
    };
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (normal, right) in [
        (Vec3::Z, Vec3::X),
        (-Vec3::Z, -Vec3::X),
        (Vec3::X, -Vec3::Z),
        (-Vec3::X, Vec3::Z),
        (Vec3::Y, Vec3::X),
        (-Vec3::Y, Vec3::X),
    ] {
        let up = normal.cross(right);
        let start = vertices.len() as u32;
        for y in 0..=n {
            for x in 0..=n {
                let u = x as f32 / n as f32;
                let v = y as f32 / n as f32;
                let point = normal + right * (2. * u - 1.) + up * (2. * v - 1.);
                let (point, normal) = match shape {
                    Shape::Box => (point, normal),
                    Shape::Sphere => {
                        let normal = point.normalize();
                        (normal, normal)
                    }
                };
                vertices.push(Vertex {
                    position: (point * 0.5).to_array(),
                    normal: normal.to_array(),
                    uv: [u, v],
                    uv1: [0.; 2],
                    tangent: [0.; 4],
                    color: [1.; 4],
                    lightmap_uv: [0.; 2],
                    lightmap_bounds: [0., 0., 1., 1.],
                });
                if x < n && y < n {
                    let i = start + y * (n + 1) + x;
                    let j = i + n + 1;
                    indices.extend([i, i + 1, j, i + 1, j + 1, j]);
                }
            }
        }
    }
    let model = PreparedModel::with_options(
        vec![ModelMesh {
            vertices,
            indices,
            material,
            deformation: Default::default(),
        }],
        sgl_3d::PreparedModelOptions {
            ray_data: scene.ray_data(),
        },
    )
    .and_then(|model| scene.add_model(&gpu.device, &gpu.queue, model));
    match model {
        Ok(model) => Ok((model, material)),
        Err(error) => {
            scene
                .remove_material(material)
                .expect("unreferenced primitive material");
            Err(error)
        }
    }
}
