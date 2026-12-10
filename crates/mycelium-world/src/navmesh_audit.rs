//! Path string-pulling (`has_walkable_los`) and `connected_islands` connectivity audit
//! (`NAV-3`).

use mycelium_api::{NavIslandSummary, WorldPos3d};
use mycelium_schema::ChunkCoord;
use rustc_hash::FxHashMap;

use crate::navmesh::{NAV_CELL_SIZE, NavMeshWorld};

pub(crate) fn string_pull_world(
    world: &NavMeshWorld,
    profile_id: u32,
    raw: &[WorldPos3d],
    out: &mut Vec<WorldPos3d>,
) {
    out.clear();
    if raw.is_empty() {
        return;
    }
    out.push(raw[0]);
    if raw.len() == 1 {
        return;
    }

    let mut anchor = 0usize;
    let mut probe = 1usize;
    while probe + 1 < raw.len() {
        if has_walkable_los(world, profile_id, raw[anchor], raw[probe + 1]) {
            probe += 1;
        } else {
            out.push(raw[probe]);
            anchor = probe;
            probe += 1;
        }
    }
    out.push(*raw.last().unwrap());
}

fn has_walkable_los(world: &NavMeshWorld, profile_id: u32, a: WorldPos3d, b: WorldPos3d) -> bool {
    let delta = a.delta_to(b, world.chunk_size);
    let dist = delta.length();
    if dist < 0.25 {
        return true;
    }
    let steps = (dist / (NAV_CELL_SIZE * 0.5)).ceil() as usize;
    let inv_steps = 1.0 / (steps as f32);
    let mut prev_y = a.local.y;
    for s in 1..=steps {
        let t = (s as f32) * inv_steps;
        let p = a.add_offset(delta * t, world.chunk_size);
        let Some(tile) = world.tiles.get(&(profile_id, p.chunk)) else {
            return false;
        };
        let gx = ((p.local.x / tile.cell_size).floor() as i32).clamp(0, tile.grid_dim as i32 - 1);
        let gz = ((p.local.z / tile.cell_size).floor() as i32).clamp(0, tile.grid_dim as i32 - 1);
        let y_off = ((p.chunk.y - a.chunk.y) as f32) * world.chunk_size;
        let mut matched_y: Option<f32> = None;
        for ci in tile.col_cells(gx as u16, gz as u16) {
            let cell = tile.cells[ci];
            let cy = cell.y + y_off;
            if !cell.blocked && (cy - prev_y).abs() <= tile.profile.step_height + 0.15 {
                matched_y = Some(cy);
                break;
            }
        }
        let Some(ny) = matched_y else {
            return false;
        };
        prev_y = ny;
    }
    true
}

pub(crate) fn compute_connected_islands(
    world: &NavMeshWorld,
    profile_id: u32,
    min_chunk: ChunkCoord,
    max_chunk: ChunkCoord,
) -> NavIslandSummary {
    let mut node_indices: FxHashMap<(ChunkCoord, u32), usize> = FxHashMap::default();
    let mut poly_counts: Vec<usize> = Vec::new();

    for (&(pid, chunk), tile) in &world.tiles {
        if pid != profile_id
            || chunk.x < min_chunk.x
            || chunk.x > max_chunk.x
            || chunk.y < min_chunk.y
            || chunk.y > max_chunk.y
            || chunk.z < min_chunk.z
            || chunk.z > max_chunk.z
        {
            continue;
        }
        let mut comp_counts: FxHashMap<u32, usize> = FxHashMap::default();
        for c in &tile.cells {
            if !c.blocked && c.component_id != u32::MAX {
                *comp_counts.entry(c.component_id).or_default() += 1;
            }
        }
        for (comp_id, cell_count) in comp_counts {
            let idx = poly_counts.len();
            node_indices.insert((chunk, comp_id), idx);
            poly_counts.push(cell_count.max(1));
        }
    }

    if poly_counts.is_empty() {
        return NavIslandSummary::default();
    }

    let mut parent: Vec<usize> = (0..poly_counts.len()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }

    for (&(pid, chunk), tile) in &world.tiles {
        if pid != profile_id {
            continue;
        }
        for portal in &tile.portals {
            let comp_a = tile.cells[portal.rep_cell as usize].component_id;
            let Some(n_tile) = world.tiles.get(&(profile_id, portal.neighbor_chunk)) else {
                continue;
            };
            for &np_id in &portal.neighbor_portals {
                let comp_b =
                    n_tile.cells[n_tile.portals[np_id as usize].rep_cell as usize].component_id;
                if let (Some(&a), Some(&b)) = (
                    node_indices.get(&(chunk, comp_a)),
                    node_indices.get(&(portal.neighbor_chunk, comp_b)),
                ) {
                    let ra = find(&mut parent, a);
                    let rb = find(&mut parent, b);
                    if ra != rb {
                        parent[rb] = ra;
                    }
                }
            }
        }
    }

    for link in &world.links {
        if link.profile_id != profile_id || (!link.active && !link.traversable_in_audit) {
            continue;
        }
        let (Some(s_tile), Some(e_tile)) = (
            world.tiles.get(&(profile_id, link.start_chunk)),
            world.tiles.get(&(profile_id, link.end_chunk)),
        ) else {
            continue;
        };
        let Some(sc) = s_tile.cells.get(link.start_cell as usize) else {
            continue;
        };
        let Some(ec) = e_tile.cells.get(link.end_cell as usize) else {
            continue;
        };
        if let (Some(&a), Some(&b)) = (
            node_indices.get(&(link.start_chunk, sc.component_id)),
            node_indices.get(&(link.end_chunk, ec.component_id)),
        ) {
            let ra = find(&mut parent, a);
            let rb = find(&mut parent, b);
            if ra != rb {
                parent[rb] = ra;
            }
        }
    }

    let mut island_sizes: FxHashMap<usize, usize> = FxHashMap::default();
    let mut total_polygons = 0usize;
    for (idx, &polys) in poly_counts.iter().enumerate() {
        let root = find(&mut parent, idx);
        *island_sizes.entry(root).or_default() += polys;
        total_polygons += polys;
    }

    let island_count = island_sizes.len();
    let largest_island_polygons = island_sizes.values().copied().max().unwrap_or(0);
    let disconnected_polygons = total_polygons.saturating_sub(largest_island_polygons);

    NavIslandSummary {
        island_count,
        total_polygons,
        largest_island_polygons,
        disconnected_polygons,
    }
}
