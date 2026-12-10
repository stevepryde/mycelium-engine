//! Terrain height-grid triangulation and Layer-1 `.region.ron` terrain stamp application
//! (`PG-1`, `PG-2`, `REN-4`).

use bevy_mikktspace::{Geometry, TangentSpace};
use glam::{Vec2, Vec3};
use mycelium_api::{ChunkVisualMesh, TerrainSample};
use mycelium_schema::{ChunkCoord, LineageId};
use rustc_hash::FxHashMap;

use crate::region::{RegionStamp, StampOp};

/// Maximum welded triangles sharing one vertex before skipping MikkTSpace to prevent O(N^2) stalls.
const MOST_TRIANGLES_AT_A_VERTEX: usize = 1024;

struct MikkCorners<'a> {
    positions: &'a [[f32; 3]],
    normals: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
    indices: &'a [u32],
    frames: Vec<Option<[f32; 4]>>,
}

impl MikkCorners<'_> {
    #[inline]
    fn vertex(&self, face: usize, vert: usize) -> usize {
        self.indices[face * 3 + vert] as usize
    }
}

impl Geometry for MikkCorners<'_> {
    fn num_faces(&self) -> usize {
        self.indices.len() / 3
    }

    fn num_vertices_of_face(&self, _: usize) -> usize {
        3
    }

    fn position(&self, face: usize, vert: usize) -> [f32; 3] {
        self.positions[self.vertex(face, vert)]
    }

    fn normal(&self, face: usize, vert: usize) -> [f32; 3] {
        self.normals[self.vertex(face, vert)]
    }

    // glTF V runs down while MikkTSpace takes V up; flipping V yields glTF's
    // B = (N x T) * W toward decreasing V, matching SGL3D OpenGL green-up normal maps.
    fn tex_coord(&self, face: usize, vert: usize) -> [f32; 2] {
        let [u, v] = self.uvs[self.vertex(face, vert)];
        [u, 1.0 - v]
    }

    fn set_tangent(&mut self, frame: Option<TangentSpace>, face: usize, vert: usize) {
        self.frames[face * 3 + vert] = frame
            .map(|f| f.tangent_encoded())
            .filter(|t| t.iter().all(|c| c.is_finite()));
    }
}

/// Generate MikkTSpace `[tx, ty, tz, handedness]` tangent frames matching SGL3D/glTF V-down
/// convention when `tangents` is not already populated, splitting seam vertices where corners
/// require distinct frames while preserving `colors` length (`PG-1`, `REN-4`).
pub fn ensure_mikktspace_tangents(
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    uvs: &mut Vec<[f32; 2]>,
    colors: &mut Vec<[u8; 4]>,
    indices: &mut Vec<u32>,
    tangents: &mut Vec<[f32; 4]>,
) {
    if !positions.is_empty() && tangents.len() == positions.len() {
        return;
    }

    if positions.is_empty()
        || indices.is_empty()
        || !indices.len().is_multiple_of(3)
        || normals.len() != positions.len()
        || uvs.len() != positions.len()
        || indices.iter().any(|&i| i as usize >= positions.len())
    {
        tangents.clear();
        tangents.resize(positions.len(), [0.0; 4]);
        return;
    }

    // Fan cap guard keyed as MikkTSpace welds corners.
    let mut shared: FxHashMap<[u32; 8], usize> = FxHashMap::default();
    for &vi in indices.iter() {
        let at = vi as usize;
        let [x, y, z] = positions[at].map(f32::to_bits);
        let [nx, ny, nz] = normals[at].map(f32::to_bits);
        let [u, v] = uvs[at];
        let key = [x, y, z, nx, ny, nz, u.to_bits(), (1.0 - v).to_bits()];
        let count = shared.entry(key).or_default();
        *count += 1;
        if *count > MOST_TRIANGLES_AT_A_VERTEX {
            tangents.clear();
            tangents.resize(positions.len(), [0.0; 4]);
            return;
        }
    }

    let corner_frames = {
        let mut corners = MikkCorners {
            positions,
            normals,
            uvs,
            indices,
            frames: vec![None; indices.len()],
        };
        if bevy_mikktspace::generate_tangents(&mut corners).is_err() {
            corners.frames.fill(None);
        }
        corners.frames
    };

    let old_len = positions.len();
    let has_colors = colors.len() == old_len;
    let frame_key = |frame: Option<[f32; 4]>| frame.map(|f| f.map(f32::to_bits));

    let mut assigned = vec![false; old_len];
    let mut frames: Vec<Option<[f32; 4]>> = vec![None; old_len];
    let mut copies: FxHashMap<(u32, Option<[u32; 4]>), u32> = FxHashMap::default();

    for (idx_slot, &frame) in indices.iter_mut().zip(&corner_frames) {
        let vi = *idx_slot;
        let at = vi as usize;
        if !assigned[at] {
            assigned[at] = true;
            frames[at] = frame;
            continue;
        }
        if frame_key(frames[at]) == frame_key(frame) {
            continue;
        }
        let split_idx = *copies.entry((vi, frame_key(frame))).or_insert_with(|| {
            let next = positions.len() as u32;
            positions.push(positions[at]);
            normals.push(normals[at]);
            uvs.push(uvs[at]);
            if has_colors {
                colors.push(colors[at]);
            }
            frames.push(frame);
            next
        });
        *idx_slot = split_idx;
    }

    tangents.clear();
    tangents.reserve(frames.len());
    for frame in frames {
        tangents.push(frame.unwrap_or([0.0; 4]));
    }
}

pub(crate) fn apply_terrain_stamp(
    chunk: ChunkCoord,
    chunk_size: f32,
    res: u32,
    samples: &mut [TerrainSample],
    stamp: &RegionStamp,
) -> bool {
    let n = res as usize;
    let step = chunk_size / ((res - 1) as f32);
    let chunk_origin_x = (chunk.x as f32) * chunk_size;
    let chunk_origin_y = (chunk.y as f32) * chunk_size;
    let chunk_origin_z = (chunk.z as f32) * chunk_size;
    let mut touched = false;

    for row in 0..n {
        let wz = chunk_origin_z + (row as f32) * step;
        for col in 0..n {
            let wx = chunk_origin_x + (col as f32) * step;
            let idx = row * n + col;
            match &stamp.op {
                StampOp::Flatten { target_y, falloff } => {
                    let w = stamp.shape.weight_xz(wx, wz, *falloff);
                    if w > 0.0 {
                        let local_target = *target_y - chunk_origin_y;
                        samples[idx].height =
                            samples[idx].height + (local_target - samples[idx].height) * w;
                        touched = true;
                    }
                }
                StampOp::AddHeight { delta, falloff } => {
                    let w = stamp.shape.weight_xz(wx, wz, *falloff);
                    if w > 0.0 {
                        samples[idx].height += *delta * w;
                        touched = true;
                    }
                }
                StampOp::Ramp { start, end, width } => {
                    let a = Vec2::new(start.x, start.z);
                    let b = Vec2::new(end.x, end.z);
                    let ab = b - a;
                    let len_sq = ab.length_squared();
                    if len_sq > 1e-6 {
                        let p = Vec2::new(wx, wz);
                        let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
                        let closest = a + ab * t;
                        let perp = p.distance(closest);
                        let hw = width.abs() * 0.5;
                        if perp <= hw {
                            let y = start.y + (end.y - start.y) * t - chunk_origin_y;
                            samples[idx].height = y;
                            touched = true;
                        }
                    }
                }
                StampOp::SdfCarve => {
                    let world_y = chunk_origin_y + samples[idx].height;
                    let d = stamp.shape.signed_distance_3d(Vec3::new(wx, world_y, wz));
                    if d <= 0.0 {
                        let aabb_min_y = stamp.shape.world_aabb().0.y;
                        let carve_y = aabb_min_y - chunk_origin_y;
                        if carve_y < samples[idx].height {
                            samples[idx].height = carve_y;
                            touched = true;
                        }
                    }
                }
                StampOp::SdfUnion => {
                    let d_xz = stamp.shape.signed_distance_xz(Vec2::new(wx, wz));
                    if d_xz <= 0.0 {
                        let union_y = stamp.shape.world_aabb().1.y - chunk_origin_y;
                        if union_y > samples[idx].height {
                            samples[idx].height = union_y;
                            touched = true;
                        }
                    }
                }
                StampOp::PaintMaterial { material_id }
                    if stamp.shape.signed_distance_xz(Vec2::new(wx, wz)) <= 0.0 =>
                {
                    samples[idx].material_id = *material_id;
                    touched = true;
                }
                _ => {}
            }
        }
    }

    touched
}

/// Triangulate a chunk-local height grid into a [`ChunkVisualMesh`] with smooth normals (`PG-1`, `REN-4`).
#[must_use]
pub fn triangulate_height_grid(
    chunk: ChunkCoord,
    chunk_size: f32,
    generation: u64,
    lineage: LineageId,
    res: u32,
    samples: &[TerrainSample],
) -> ChunkVisualMesh {
    let n = res as usize;
    let step = chunk_size / ((res - 1) as f32);
    let vert_count = n * n;
    let mut positions = Vec::with_capacity(vert_count);
    let mut normals = Vec::with_capacity(vert_count);
    let mut uvs = Vec::with_capacity(vert_count);
    let mut colors = Vec::with_capacity(vert_count);

    for row in 0..n {
        let z = (row as f32) * step;
        let v = (row as f32) / ((res - 1) as f32);
        for col in 0..n {
            let x = (col as f32) * step;
            let u = (col as f32) / ((res - 1) as f32);
            let s = samples[row * n + col];
            positions.push([x, s.height, z]);
            uvs.push([u, v]);

            let hl = samples[row * n + col.saturating_sub(1)].height;
            let hr = samples[row * n + (col + 1).min(n - 1)].height;
            let hd = samples[row.saturating_sub(1) * n + col].height;
            let hu = samples[(row + 1).min(n - 1) * n + col].height;
            let dx = if col == 0 || col == n - 1 {
                step
            } else {
                2.0 * step
            };
            let dz = if row == 0 || row == n - 1 {
                step
            } else {
                2.0 * step
            };
            let nrm = Vec3::new((hl - hr) / dx, 1.0, (hd - hu) / dz).normalize_or(Vec3::Y);
            normals.push(nrm.to_array());
            colors.push(material_color(s.material_id));
        }
    }

    let mut indices = Vec::with_capacity((n - 1) * (n - 1) * 6);
    for row in 0..(n - 1) {
        for col in 0..(n - 1) {
            let i00 = (row * n + col) as u32;
            let i10 = (row * n + col + 1) as u32;
            let i01 = ((row + 1) * n + col) as u32;
            let i11 = ((row + 1) * n + col + 1) as u32;
            indices.extend_from_slice(&[i00, i01, i10, i11, i10, i01]);
        }
    }

    let mut tangents = Vec::new();
    ensure_mikktspace_tangents(
        &mut positions,
        &mut normals,
        &mut uvs,
        &mut colors,
        &mut indices,
        &mut tangents,
    );

    ChunkVisualMesh {
        chunk,
        generation,
        lineage,
        positions,
        normals,
        uvs,
        tangents,
        colors,
        indices,
        base_color: [1.0, 1.0, 1.0, 1.0],
        roughness: 0.85,
        metallic: 0.0,
        ..ChunkVisualMesh::default()
    }
}

fn material_color(material_id: u16) -> [u8; 4] {
    match material_id {
        0 => [110, 155, 95, 255],
        1 => [140, 130, 115, 255],
        2 => [180, 165, 130, 255],
        3 => [215, 225, 235, 255],
        _ => [
            ((material_id.wrapping_mul(73) & 0x7F) + 96) as u8,
            ((material_id.wrapping_mul(137) & 0x7F) + 96) as u8,
            ((material_id.wrapping_mul(193) & 0x7F) + 96) as u8,
            255,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mikktspace_tangents_match_gltf_v_down_handedness_and_split_uv_seams() {
        // 1. Heightfield terrain grid: verify unit orthogonal tangents and valid handedness.
        let res = 5u32;
        let samples: Vec<TerrainSample> = (0..(res * res))
            .map(|i| {
                let row = i / res;
                let col = i % res;
                TerrainSample {
                    height: ((row as f32) * 0.4).sin() + ((col as f32) * 0.3).cos(),
                    material_id: 0,
                }
            })
            .collect();
        let terrain =
            triangulate_height_grid(ChunkCoord::ZERO, 32.0, 1, LineageId(1), res, &samples);
        assert_eq!(terrain.tangents.len(), terrain.positions.len());
        assert_eq!(terrain.colors.len(), terrain.positions.len());
        for (n_arr, t_arr) in terrain.normals.iter().zip(&terrain.tangents) {
            let n = Vec3::from_array(*n_arr).normalize();
            let t = Vec3::new(t_arr[0], t_arr[1], t_arr[2]);
            let w = t_arr[3];
            assert!(
                (t.length() - 1.0).abs() < 1e-4,
                "expected unit tangent, got len={} ({t_arr:?})",
                t.length()
            );
            assert!(
                t.dot(n).abs() < 1e-4,
                "expected orthogonal tangent, got T·N={}",
                t.dot(n)
            );
            assert!(
                (w - 1.0).abs() < 1e-6 || (w + 1.0).abs() < 1e-6,
                "expected handedness ±1, got {w}"
            );
        }

        // Verify glTF V-down handedness on a flat +Y quad:
        // Positions: X increases with U, Z increases with V (down the image).
        // Therefore T = +X, B = -Z (toward decreasing V).
        // With N = +Y: N x T = (0,1,0) x (1,0,0) = (0,0,-1) = -Z, so W must be +1.0!
        let mut flat_pos = vec![
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
        ];
        let mut flat_nrm = vec![[0.0, 1.0, 0.0]; 4];
        let mut flat_uvs = vec![[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]];
        let mut flat_col = vec![[255, 255, 255, 255]; 4];
        let mut flat_idx = vec![0, 1, 2, 3, 2, 1];
        let mut flat_tan = Vec::new();
        ensure_mikktspace_tangents(
            &mut flat_pos,
            &mut flat_nrm,
            &mut flat_uvs,
            &mut flat_col,
            &mut flat_idx,
            &mut flat_tan,
        );
        assert_eq!(flat_tan.len(), 4);
        for t in &flat_tan {
            assert!((t[0] - 1.0).abs() < 1e-4, "expected T≈+X, got {t:?}");
            assert!((t[3] - 1.0).abs() < 1e-4, "expected glTF W=+1.0, got {t:?}");
        }

        // 2. Mirrored UV seam: two adjacent quads sharing vertices 1 and 2 on the seam,
        // where the left quad has +U to the right and the right quad mirrors U back to 0.
        // Shared vertices 1 & 2 get opposite tangent handedness and must be split while
        // keeping `colors` aligned with `positions`.
        let mut pos = vec![
            [-1.0, 0.0, 0.0], // 0
            [0.0, 0.0, 0.0],  // 1 (shared seam)
            [0.0, 0.0, 1.0],  // 2 (shared seam)
            [-1.0, 0.0, 1.0], // 3
            [1.0, 0.0, 0.0],  // 4
            [1.0, 0.0, 1.0],  // 5
        ];
        let mut nrm = vec![[0.0, 1.0, 0.0]; 6];
        let mut uvs = vec![
            [0.0, 0.0], // 0
            [1.0, 0.0], // 1 (seam u=1)
            [1.0, 1.0], // 2 (seam u=1)
            [0.0, 1.0], // 3
            [0.0, 0.0], // 4 (mirrored back to u=0!)
            [0.0, 1.0], // 5 (mirrored back to u=0!)
        ];
        let mut col = vec![
            [10, 20, 30, 255],
            [40, 50, 60, 255],
            [70, 80, 90, 255],
            [100, 110, 120, 255],
            [130, 140, 150, 255],
            [160, 170, 180, 255],
        ];
        // Both quads face +Y (CCW viewed from +Y: (0,3,1),(1,3,2) and (1,2,4),(4,2,5)).
        let mut idx = vec![0, 3, 1, 1, 3, 2, 1, 2, 4, 4, 2, 5];
        let mut tan = Vec::new();
        ensure_mikktspace_tangents(&mut pos, &mut nrm, &mut uvs, &mut col, &mut idx, &mut tan);

        assert!(
            pos.len() > 6,
            "expected mirrored seam vertices 1 & 2 to split, len={}",
            pos.len()
        );
        assert_eq!(nrm.len(), pos.len());
        assert_eq!(uvs.len(), pos.len());
        assert_eq!(col.len(), pos.len());
        assert_eq!(tan.len(), pos.len());

        // Left triangles have W = +1, right mirrored triangles have W = -1.
        let left_w = tan[idx[0] as usize][3];
        let right_w = tan[idx[8] as usize][3];
        assert!(
            (left_w - 1.0).abs() < 1e-4 && (right_w + 1.0).abs() < 1e-4,
            "expected opposite handedness across mirrored seam, left={left_w}, right={right_w}"
        );
        // Every split copy retained its original vertex color.
        assert_eq!(col[idx[6] as usize], [40, 50, 60, 255]);
        assert_eq!(col[idx[7] as usize], [70, 80, 90, 255]);
    }
}
