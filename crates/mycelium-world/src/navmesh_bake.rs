//! Off-thread tiled NavMesh baking from chunk height grids and static physics geometry (`NAV-1`).

use glam::Vec3;
use mycelium_api::NavAgentProfile;
use mycelium_schema::ChunkCoord;
use sgl_physics::{ALL_LAYERS, Collider, Unanswered, World as PhysicsWorld, ray};

use crate::navmesh::{NAV_CELL_SIZE, NavCell, NavTile};
use crate::physics::ChunkPhysicsData;

/// Bake a [`NavTile`] off-thread from chunk terrain heights and static physics geometry (`NAV-1`).
#[must_use]
pub fn bake_chunk_nav_tile(
    chunk: ChunkCoord,
    chunk_size: f32,
    profile: NavAgentProfile,
    terrain_heights: &[f32],
    terrain_res: u32,
    physics: &ChunkPhysicsData,
) -> NavTile {
    let cell_size = NAV_CELL_SIZE;
    let dim = ((chunk_size / cell_size).round() as usize).clamp(4, 256) as u16;
    let dim_u = dim as usize;
    let mut cells = Vec::new();
    let mut columns = Vec::with_capacity(dim_u * dim_u);

    let has_terrain = chunk.y == 0
        && terrain_res >= 2
        && terrain_heights.len() == (terrain_res * terrain_res) as usize;
    let nav_mesh = if physics.has_custom_nav_mesh {
        &physics.nav_walkable_mesh
    } else {
        &physics.static_mesh
    };
    let has_static_geom = nav_mesh.is_some() || !physics.static_colliders.is_empty();
    let mut candidates: Vec<(f32, f32)> = Vec::with_capacity(8);

    for gz in 0..dim {
        let cz = (f32::from(gz) + 0.5) * cell_size;
        for gx in 0..dim {
            let cx = (f32::from(gx) + 0.5) * cell_size;
            candidates.clear();

            if has_terrain {
                let (h, ny) = sample_terrain_height_and_normal(
                    terrain_heights,
                    terrain_res,
                    chunk_size,
                    cx,
                    cz,
                );
                if ny >= profile.normal_threshold {
                    candidates.push((h, ny));
                }
            }

            if has_static_geom {
                probe_column_walkable(physics, cx, cz, chunk_size, profile, &mut candidates);
            }

            candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
            let start = cells.len() as u32;
            let mut last_y: Option<f32> = None;
            for &(y, ny) in &candidates {
                if last_y.is_some_and(|ly| (y - ly).abs() < 0.12) {
                    continue;
                }
                if has_headroom_clearance(physics, cx, y, cz, profile) {
                    cells.push(NavCell {
                        gx,
                        gz,
                        y,
                        normal_y: ny,
                        blocked: false,
                        component_id: u32::MAX,
                    });
                    last_y = Some(y);
                }
            }
            let count = (cells.len() as u32 - start) as u16;
            columns.push((start, count));
        }
    }

    let mut tile = NavTile {
        chunk,
        chunk_size,
        cell_size,
        grid_dim: dim,
        profile,
        cells,
        columns,
        portals: Vec::new(),
        polygon_count: 0,
        blocker_digest: 0,
    };
    tile.rebuild_local_connectivity();
    tile
}

fn sample_terrain_height_and_normal(
    heights: &[f32],
    res: u32,
    chunk_size: f32,
    x: f32,
    z: f32,
) -> (f32, f32) {
    let n = res as usize;
    let step = chunk_size / ((res - 1) as f32);
    let fx = (x / step).clamp(0.0, (n - 1) as f32);
    let fz = (z / step).clamp(0.0, (n - 1) as f32);
    let c0 = (fx.floor() as usize).min(n - 2);
    let r0 = (fz.floor() as usize).min(n - 2);
    let tx = fx - (c0 as f32);
    let tz = fz - (r0 as f32);

    let h00 = heights[r0 * n + c0];
    let h10 = heights[r0 * n + (c0 + 1)];
    let h01 = heights[(r0 + 1) * n + c0];
    let h11 = heights[(r0 + 1) * n + (c0 + 1)];

    let h0 = h00 + (h10 - h00) * tx;
    let h1 = h01 + (h11 - h01) * tx;
    let h = h0 + (h1 - h0) * tz;

    let dhdx = ((h10 - h00) * (1.0 - tz) + (h11 - h01) * tz) / step;
    let dhdz = ((h01 - h00) * (1.0 - tx) + (h11 - h10) * tx) / step;
    let normal = Vec3::new(-dhdx, 1.0, -dhdz).normalize_or(Vec3::Y);
    (h, normal.y)
}

fn probe_column_walkable(
    physics: &ChunkPhysicsData,
    cx: f32,
    cz: f32,
    chunk_size: f32,
    profile: NavAgentProfile,
    out: &mut Vec<(f32, f32)>,
) {
    struct StaticNavOnly<'a> {
        nav_mesh: &'a Option<std::sync::Arc<sgl_physics::TriangleSet>>,
        static_colliders: &'a sgl_physics::ColliderSet<Vec3>,
    }
    impl PhysicsWorld<Vec3> for StaticNavOnly<'_> {
        fn colliders_near(
            &self,
            min: Vec3,
            max: Vec3,
            visit: &mut dyn FnMut(&Collider<Vec3>),
        ) -> Result<(), Unanswered> {
            if let Some(m) = self.nav_mesh {
                m.colliders_near(min, max, visit)?;
            }
            self.static_colliders.colliders_near(min, max, visit)
        }
        fn colliders_along(
            &self,
            min: Vec3,
            max: Vec3,
            motion: Vec3,
            visit: &mut dyn FnMut(&Collider<Vec3>),
        ) -> Result<(), Unanswered> {
            if let Some(m) = self.nav_mesh {
                m.colliders_along(min, max, motion, visit)?;
            }
            self.static_colliders
                .colliders_along(min, max, motion, visit)
        }
    }

    let nav_mesh = if physics.has_custom_nav_mesh {
        &physics.nav_walkable_mesh
    } else {
        &physics.static_mesh
    };
    let world = StaticNavOnly {
        nav_mesh,
        static_colliders: &physics.static_colliders,
    };
    let (mut top, bottom) = match physics.static_mesh_bounds {
        Some((bmin, bmax)) => (
            bmax.y.max(chunk_size) + 2.0,
            bmin.y.min(-chunk_size) - 2.0,
        ),
        None => (chunk_size + 2.0, -chunk_size - 2.0),
    };
    for _ in 0..16 {
        if top <= bottom + 0.05 {
            break;
        }
        let origin = Vec3::new(cx, top, cz);
        let motion = Vec3::new(0.0, bottom - top, 0.0);
        let Ok(Some(hit)) = ray(origin, motion, &world, ALL_LAYERS) else {
            break;
        };
        let hit_y = top + motion.y * hit.t;
        if hit.normal.y >= profile.normal_threshold {
            out.push((hit_y, hit.normal.y));
        }
        top = hit_y - 0.08;
    }
}

fn has_headroom_clearance(
    physics: &ChunkPhysicsData,
    cx: f32,
    y: f32,
    cz: f32,
    profile: NavAgentProfile,
) -> bool {
    let min_y = y + profile.step_height + 0.1;
    let max_y = y + profile.height.max(profile.step_height + 0.25);
    if let Some(mesh) = &physics.static_mesh {
        let up_start = Vec3::new(cx, y + 0.12, cz);
        let up_motion = Vec3::new(0.0, (max_y - (y + 0.12)).max(0.1), 0.0);
        if let Ok(Some(_)) = ray(up_start, up_motion, mesh.as_ref(), ALL_LAYERS) {
            return false;
        }
        let r = (profile.radius - 0.02).max(0.1).max(NAV_CELL_SIZE * 0.60);
        let mid_y = (min_y + 0.15).min(max_y - 0.05);
        for dir in [Vec3::X, Vec3::NEG_X, Vec3::Z, Vec3::NEG_Z] {
            if let Ok(Some(hit)) = ray(Vec3::new(cx, mid_y, cz), dir * r, mesh.as_ref(), ALL_LAYERS)
                && hit.normal.y.abs() < profile.normal_threshold
            {
                return false;
            }
        }
    }

    let r = (profile.radius * 0.55).max(0.1);
    let bmin = Vec3::new(cx - r, y + 0.05, cz - r);
    let bmax = Vec3::new(cx + r, max_y, cz + r);
    let mut blocked = false;
    let mut check = |c: &Collider<Vec3>| {
        if blocked || !matches!(c.kind, sgl_physics::ColliderKind::Solid) {
            return;
        }
        let half = c.shape.half_extents();
        let cmin = c.position - half;
        let cmax = c.position + half;
        if cmax.x > bmin.x
            && cmin.x < bmax.x
            && cmax.y > bmin.y
            && cmin.y < bmax.y
            && cmax.z > bmin.z
            && cmin.z < bmax.z
            && cmax.y - (y + 0.05) > 0.25
        {
            blocked = true;
        }
    };
    let _ = physics
        .static_colliders
        .colliders_near(bmin, bmax, &mut check);
    !blocked
}

pub(crate) fn count_greedy_rects(tile: &NavTile) -> usize {
    let dim = tile.grid_dim as usize;
    let mut visited = vec![false; tile.cells.len()];
    let mut rects = 0usize;
    let step_h = tile.profile.step_height;

    for gz in 0..dim {
        for gx in 0..dim {
            for ci in tile.col_cells(gx as u16, gz as u16) {
                if visited[ci] || tile.cells[ci].blocked {
                    continue;
                }
                let base_y = tile.cells[ci].y;
                let base_comp = tile.cells[ci].component_id;
                let mut w = 1usize;
                while gx + w < dim {
                    let mut found = None;
                    for nci in tile.col_cells((gx + w) as u16, gz as u16) {
                        let nc = tile.cells[nci];
                        if !visited[nci]
                            && !nc.blocked
                            && nc.component_id == base_comp
                            && (nc.y - base_y).abs() <= step_h
                        {
                            found = Some(nci);
                            break;
                        }
                    }
                    if found.is_some() {
                        w += 1;
                    } else {
                        break;
                    }
                }
                let mut h = 1usize;
                'rows: while gz + h < dim {
                    for dx in 0..w {
                        let mut ok = false;
                        for nci in tile.col_cells((gx + dx) as u16, (gz + h) as u16) {
                            let nc = tile.cells[nci];
                            if !visited[nci]
                                && !nc.blocked
                                && nc.component_id == base_comp
                                && (nc.y - base_y).abs() <= step_h
                            {
                                ok = true;
                                break;
                            }
                        }
                        if !ok {
                            break 'rows;
                        }
                    }
                    h += 1;
                }
                for dz in 0..h {
                    for dx in 0..w {
                        for nci in tile.col_cells((gx + dx) as u16, (gz + dz) as u16) {
                            let nc = tile.cells[nci];
                            if !visited[nci]
                                && !nc.blocked
                                && nc.component_id == base_comp
                                && (nc.y - base_y).abs() <= step_h
                            {
                                visited[nci] = true;
                                break;
                            }
                        }
                    }
                }
                rects += 1;
            }
        }
    }
    rects
}
