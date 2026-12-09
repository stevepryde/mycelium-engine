//! Terrain height-grid triangulation and Layer-1 `.region.ron` terrain stamp application
//! (`PG-1`, `PG-2`, `REN-4`).

use glam::{Vec2, Vec3};
use mycelium_api::{ChunkVisualMesh, TerrainSample};
use mycelium_schema::{ChunkCoord, LineageId};

use crate::region::{RegionStamp, StampOp};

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

    ChunkVisualMesh {
        chunk,
        generation,
        lineage,
        positions,
        normals,
        uvs,
        colors,
        indices,
        base_color: [1.0, 1.0, 1.0, 1.0],
        roughness: 0.85,
        metallic: 0.0,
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
