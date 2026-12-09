//! Mesh geometry representation, MikkTSpace tangent generation, spatial LODs,
//! and binary mesh artifact encoding (`PROJ-3`).

use std::collections::BTreeMap;

use bevy_mikktspace::{Geometry as MikkTGeometry, TangentSpace, generate_tangents};
use glam::{Mat3, Mat4, Vec2, Vec3, Vec4};

use crate::assets::MAX_MESH_LODS;

const MESH_BIN_MAGIC: &[u8; 8] = b"MYCEMESH";
const MESH_BIN_VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub(crate) struct MeshGeometry {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub tangents: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
}

struct MikkTSpaceAdapter<'a> {
    positions: &'a [[f32; 3]],
    normals: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
    indices: &'a [u32],
    corner_tangents: Vec<[f32; 4]>,
}

impl MikkTGeometry for MikkTSpaceAdapter<'_> {
    fn num_faces(&self) -> usize {
        self.indices.len() / 3
    }

    fn num_vertices_of_face(&self, _face: usize) -> usize {
        3
    }

    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        self.positions[self.indices[face * 3 + vert] as usize]
    }

    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        self.normals[self.indices[face * 3 + vert] as usize]
    }

    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        self.uvs[self.indices[face * 3 + vert] as usize]
    }

    fn set_tangent(&mut self, tangent_space: Option<TangentSpace>, face: usize, vert: usize) {
        if let Some(ts) = tangent_space {
            let encoded = ts.tangent_encoded();
            if encoded.iter().all(|v| v.is_finite()) {
                self.corner_tangents[face * 3 + vert] = encoded;
            }
        }
    }
}

pub(crate) fn generate_mikktspace_tangents(
    mut positions: Vec<[f32; 3]>,
    mut normals: Vec<[f32; 3]>,
    mut uvs: Vec<[f32; 2]>,
    mut indices: Vec<u32>,
) -> Result<MeshGeometry, String> {
    let mut adapter = MikkTSpaceAdapter {
        positions: &positions,
        normals: &normals,
        uvs: &uvs,
        indices: &indices,
        corner_tangents: vec![[1.0, 0.0, 0.0, 1.0]; indices.len()],
    };
    generate_tangents(&mut adapter)
        .map_err(|e| format!("MikkTSpace tangent generation failed: {e}"))?;

    let corner_tangents = adapter.corner_tangents;
    let mut assigned: Vec<Option<[f32; 4]>> = vec![None; positions.len()];

    for (corner_idx, tangent) in corner_tangents.into_iter().enumerate() {
        let vi = indices[corner_idx] as usize;
        match assigned[vi] {
            None => assigned[vi] = Some(tangent),
            Some(existing) if tangents_close(existing, tangent) => {}
            Some(_) => {
                let new_vi = positions.len() as u32;
                positions.push(positions[vi]);
                normals.push(normals[vi]);
                uvs.push(uvs[vi]);
                assigned.push(Some(tangent));
                indices[corner_idx] = new_vi;
            }
        }
    }

    let tangents = assigned
        .into_iter()
        .map(|t| t.unwrap_or([1.0, 0.0, 0.0, 1.0]))
        .collect();

    Ok(MeshGeometry {
        positions,
        normals,
        uvs,
        tangents,
        indices,
    })
}

fn tangents_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-3
        && (a[1] - b[1]).abs() < 1e-3
        && (a[2] - b[2]).abs() < 1e-3
        && (a[3] - b[3]).abs() < 1e-3
}

pub(crate) fn append_transformed_geometry(dst: &mut MeshGeometry, src: &MeshGeometry, world: Mat4) {
    let base_vertex = dst.positions.len() as u32;
    let normal_mat = Mat3::from_mat4(world).inverse().transpose();
    let vec_mat = Mat3::from_mat4(world);
    let flip_handedness = world.determinant() < 0.0;

    for i in 0..src.positions.len() {
        let p = world.transform_point3(Vec3::from_array(src.positions[i]));
        let n = (normal_mat * Vec3::from_array(src.normals[i])).normalize_or_zero();
        let t_xyz = (vec_mat
            * Vec3::new(src.tangents[i][0], src.tangents[i][1], src.tangents[i][2]))
        .normalize_or_zero();
        let w = if flip_handedness {
            -src.tangents[i][3]
        } else {
            src.tangents[i][3]
        };
        dst.positions.push(p.to_array());
        dst.normals.push(if n.length_squared() > 0.0 {
            n.to_array()
        } else {
            [0.0, 1.0, 0.0]
        });
        dst.uvs.push(src.uvs[i]);
        dst.tangents.push([t_xyz.x, t_xyz.y, t_xyz.z, w]);
    }
    dst.indices
        .extend(src.indices.iter().map(|idx| base_vertex + *idx));
}

pub(crate) fn build_spatial_lods(base: &MeshGeometry) -> Vec<MeshGeometry> {
    let mut lods = Vec::with_capacity(MAX_MESH_LODS);
    lods.push(base.clone());

    let mut min_p = Vec3::splat(f32::INFINITY);
    let mut max_p = Vec3::splat(f32::NEG_INFINITY);
    for p in &base.positions {
        let v = Vec3::from_array(*p);
        min_p = min_p.min(v);
        max_p = max_p.max(v);
    }
    let extent = (max_p - min_p).max(Vec3::splat(1e-4));
    let max_dim = extent.max_element();

    let mut grid_dim = ((base.positions.len() as f32).sqrt().ceil() as u32).clamp(2, 64);
    for _ in 1..MAX_MESH_LODS {
        let prev_tris = lods.last().map_or(0, |l| l.indices.len() / 3);
        if prev_tris <= 1 || grid_dim <= 1 {
            break;
        }
        grid_dim = (grid_dim / 2).max(1);
        let cell_size = (max_dim / (grid_dim as f32)).max(1e-5);
        if let Some(decimated) = cluster_decimate(base, min_p, cell_size) {
            let new_tris = decimated.indices.len() / 3;
            if new_tris > 0 && new_tris < prev_tris {
                lods.push(decimated);
            }
        }
    }
    lods
}

fn cluster_decimate(base: &MeshGeometry, min_p: Vec3, cell_size: f32) -> Option<MeshGeometry> {
    #[derive(Default)]
    struct Accum {
        pos: Vec3,
        norm: Vec3,
        uv: Vec2,
        tan: Vec4,
        count: u32,
        out_index: u32,
    }

    let mut cells: BTreeMap<(i64, i64, i64), Accum> = BTreeMap::new();
    let mut vert_keys = Vec::with_capacity(base.positions.len());

    for i in 0..base.positions.len() {
        let p = Vec3::from_array(base.positions[i]);
        let q = ((p - min_p) / cell_size).floor();
        let key = (q.x as i64, q.y as i64, q.z as i64);
        let acc = cells.entry(key).or_default();
        acc.pos += p;
        acc.norm += Vec3::from_array(base.normals[i]);
        acc.uv += Vec2::from_array(base.uvs[i]);
        acc.tan += Vec4::from_array(base.tangents[i]);
        acc.count += 1;
        vert_keys.push(key);
    }

    let mut positions = Vec::with_capacity(cells.len());
    let mut normals = Vec::with_capacity(cells.len());
    let mut uvs = Vec::with_capacity(cells.len());
    let mut tangents = Vec::with_capacity(cells.len());

    for (idx, acc) in cells.values_mut().enumerate() {
        acc.out_index = idx as u32;
        let inv = 1.0 / (acc.count as f32);
        positions.push((acc.pos * inv).to_array());
        let n = acc.norm.normalize_or_zero();
        normals.push(if n.length_squared() > 0.0 {
            n.to_array()
        } else {
            [0.0, 1.0, 0.0]
        });
        uvs.push((acc.uv * inv).to_array());
        let t_xyz = acc.tan.truncate().normalize_or_zero();
        let w = if acc.tan.w >= 0.0 { 1.0 } else { -1.0 };
        tangents.push([t_xyz.x, t_xyz.y, t_xyz.z, w]);
    }

    let mut indices = Vec::with_capacity(base.indices.len());
    let (tris, _) = base.indices.as_chunks::<3>();
    for tri in tris {
        let a = cells[&vert_keys[tri[0] as usize]].out_index;
        let b = cells[&vert_keys[tri[1] as usize]].out_index;
        let c = cells[&vert_keys[tri[2] as usize]].out_index;
        if a != b && b != c && c != a {
            indices.extend_from_slice(&[a, b, c]);
        }
    }
    if indices.is_empty() {
        None
    } else {
        Some(MeshGeometry {
            positions,
            normals,
            uvs,
            tangents,
            indices,
        })
    }
}

pub(crate) fn encode_mesh_binary(
    lods: &[MeshGeometry],
    collision_positions: &[[f32; 3]],
    collision_indices: &[u32],
    flipped_images: &[(String, u32, u32, Vec<u8>)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MESH_BIN_MAGIC);
    out.extend_from_slice(&MESH_BIN_VERSION.to_le_bytes());
    out.extend_from_slice(&(lods.len() as u32).to_le_bytes());
    out.extend_from_slice(&(collision_positions.len() as u32).to_le_bytes());
    out.extend_from_slice(&(collision_indices.len() as u32).to_le_bytes());
    out.extend_from_slice(&(flipped_images.len() as u32).to_le_bytes());

    for lod in lods {
        out.extend_from_slice(&(lod.positions.len() as u32).to_le_bytes());
        out.extend_from_slice(&(lod.indices.len() as u32).to_le_bytes());
        for i in 0..lod.positions.len() {
            for f in lod.positions[i] {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in lod.normals[i] {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in lod.uvs[i] {
                out.extend_from_slice(&f.to_le_bytes());
            }
            for f in lod.tangents[i] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        for &idx in &lod.indices {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }

    for p in collision_positions {
        for f in *p {
            out.extend_from_slice(&f.to_le_bytes());
        }
    }
    for &idx in collision_indices {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for (label, w, h, rgba) in flipped_images {
        let name_bytes = label.as_bytes();
        out.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&(rgba.len() as u32).to_le_bytes());
        out.extend_from_slice(rgba);
    }
    out
}
