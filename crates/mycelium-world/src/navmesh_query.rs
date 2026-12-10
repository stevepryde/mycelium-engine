//! Zero-steady-state-allocation HPA\* + A\* pathfinder, string-pulling, and island
//! connectivity audit for [`NavMeshWorld`] (`NAV-1`..`NAV-3`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use mycelium_api::WorldPos3d;
use mycelium_schema::ChunkCoord;
use rustc_hash::FxHashMap;

use crate::navmesh::{NAV_CELL_SIZE, NavMeshWorld, NavTile};
use crate::navmesh_audit::string_pull_world;

#[derive(Clone, Copy, Debug, PartialEq)]
struct OrdF32(f32);

impl Eq for OrdF32 {}

impl PartialOrd for OrdF32 {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrdF32 {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Pre-allocated scratch buffers keeping steady-state [`NavMeshWorld::find_path`] calls
/// completely free of heap allocations (`NAV-3`, `ARCH-4`).
pub struct NavSearchScratch {
    open_heap: BinaryHeap<Reverse<(OrdF32, u32)>>,
    g_score: Vec<f32>,
    came_from: Vec<u32>,
    seen_stamp: Vec<u32>,
    stamp: u32,
    cell_seq: Vec<u32>,

    portal_nodes: Vec<(ChunkCoord, u32)>,
    portal_map: FxHashMap<(ChunkCoord, u32), usize>,
    portal_heap: BinaryHeap<Reverse<(OrdF32, usize)>>,
    portal_g: Vec<f32>,
    portal_from: Vec<usize>,
    portal_stamp: Vec<u32>,
    portal_seq: Vec<(ChunkCoord, u32)>,

    raw_points: Vec<WorldPos3d>,
    pulled_points: Vec<WorldPos3d>,
}

impl Default for NavSearchScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl NavSearchScratch {
    #[must_use]
    pub fn new() -> Self {
        const CELL_CAP: usize = 8192;
        const PORTAL_CAP: usize = 1024;
        let mut portal_map = FxHashMap::default();
        portal_map.reserve(PORTAL_CAP);
        Self {
            open_heap: BinaryHeap::with_capacity(CELL_CAP),
            g_score: vec![f32::INFINITY; CELL_CAP],
            came_from: vec![u32::MAX; CELL_CAP],
            seen_stamp: vec![0; CELL_CAP],
            stamp: 1,
            cell_seq: Vec::with_capacity(1024),

            portal_nodes: Vec::with_capacity(PORTAL_CAP),
            portal_map,
            portal_heap: BinaryHeap::with_capacity(PORTAL_CAP),
            portal_g: vec![f32::INFINITY; PORTAL_CAP],
            portal_from: vec![usize::MAX; PORTAL_CAP],
            portal_stamp: vec![0; PORTAL_CAP],
            portal_seq: Vec::with_capacity(256),

            raw_points: Vec::with_capacity(1024),
            pulled_points: Vec::with_capacity(256),
        }
    }

    fn next_cell_stamp(&mut self, needed: usize) -> u32 {
        if needed > self.g_score.len() {
            self.g_score.resize(needed, f32::INFINITY);
            self.came_from.resize(needed, u32::MAX);
            self.seen_stamp.resize(needed, 0);
        }
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.open_heap.clear();
        self.cell_seq.clear();
        self.stamp
    }

    fn next_portal_stamp(&mut self, needed: usize) -> u32 {
        if needed > self.portal_g.len() {
            self.portal_g.resize(needed, f32::INFINITY);
            self.portal_from.resize(needed, usize::MAX);
            self.portal_stamp.resize(needed, 0);
        }
        self.stamp = self.stamp.wrapping_add(1).max(1);
        self.portal_heap.clear();
        self.portal_seq.clear();
        self.stamp
    }
}

pub(crate) fn closest_nav_point(
    world: &NavMeshWorld,
    profile_id: u32,
    mut pos: WorldPos3d,
    search_radius: f32,
) -> Option<WorldPos3d> {
    pos.normalize(world.chunk_size);
    let mut best: Option<(f32, WorldPos3d)> = None;
    let chunk_span = (search_radius / world.chunk_size).ceil() as i32;
    for dz in -chunk_span..=chunk_span {
        for dy in -1..=1 {
            for dx in -chunk_span..=chunk_span {
                let c = ChunkCoord::new(pos.chunk.x + dx, pos.chunk.y + dy, pos.chunk.z + dz);
                let Some(tile) = world.tiles.get(&(profile_id, c)) else {
                    continue;
                };
                let rel = pos.relative_to(c, world.chunk_size);
                if let Some(ci) = tile.find_nearest_cell(rel, search_radius) {
                    let center = tile.cell_center_local(&tile.cells[ci as usize]);
                    let wp =
                        WorldPos3d::from_chunk_and_local_normalized(c, center, world.chunk_size);
                    let d_sq = pos.distance_squared_to(wp, world.chunk_size);
                    if best.is_none_or(|(bd, _)| d_sq < bd) {
                        best = Some((d_sq, wp));
                    }
                }
            }
        }
    }
    best.map(|(_, wp)| wp)
}

pub(crate) fn is_reachable(
    world: &NavMeshWorld,
    profile_id: u32,
    start: WorldPos3d,
    goal: WorldPos3d,
) -> bool {
    let Some((sc, s_cell)) = resolve_cell(world, profile_id, start, 4.0) else {
        return false;
    };
    let Some((gc, g_cell)) = resolve_cell(world, profile_id, goal, 4.0) else {
        return false;
    };
    let s_comp = world.tiles[&(profile_id, sc)].cells[s_cell as usize].component_id;
    let g_comp = world.tiles[&(profile_id, gc)].cells[g_cell as usize].component_id;
    if sc == gc {
        return s_comp != u32::MAX && s_comp == g_comp;
    }
    let Ok(mut scratch) = world.scratch.lock() else {
        return false;
    };
    plan_portal_chain(world, profile_id, sc, s_cell, gc, g_cell, &mut scratch)
}

pub(crate) fn find_path(
    world: &NavMeshWorld,
    profile_id: u32,
    start: WorldPos3d,
    goal: WorldPos3d,
    out_waypoints: &mut Vec<WorldPos3d>,
) -> bool {
    out_waypoints.clear();
    let Ok(mut scratch) = world.scratch.lock() else {
        return false;
    };
    if !compute_raw_path(world, profile_id, start, goal, &mut scratch) {
        return false;
    }
    string_pull_world(world, profile_id, &scratch.raw_points, out_waypoints);
    !out_waypoints.is_empty()
}

pub(crate) fn find_path_slice(
    world: &NavMeshWorld,
    profile_id: u32,
    start: WorldPos3d,
    goal: WorldPos3d,
    out_waypoints: &mut [WorldPos3d],
) -> Option<usize> {
    if out_waypoints.is_empty() {
        return None;
    }
    let Ok(mut scratch) = world.scratch.lock() else {
        return None;
    };
    if !compute_raw_path(world, profile_id, start, goal, &mut scratch) {
        return None;
    }
    let NavSearchScratch {
        raw_points,
        pulled_points,
        ..
    } = &mut *scratch;
    string_pull_world(world, profile_id, raw_points, pulled_points);
    if pulled_points.is_empty() {
        return None;
    }
    let n = pulled_points.len().min(out_waypoints.len());
    out_waypoints[..n].copy_from_slice(&pulled_points[..n]);
    Some(n)
}

fn compute_raw_path(
    world: &NavMeshWorld,
    profile_id: u32,
    start: WorldPos3d,
    goal: WorldPos3d,
    scratch: &mut NavSearchScratch,
) -> bool {
    let Some((sc, s_cell)) = resolve_cell(world, profile_id, start, 4.0) else {
        return false;
    };
    let Some((gc, g_cell)) = resolve_cell(world, profile_id, goal, 4.0) else {
        return false;
    };
    scratch.raw_points.clear();

    if sc == gc {
        let tile = &world.tiles[&(profile_id, sc)];
        if !astar_within_tile(tile, s_cell, g_cell, scratch) {
            return false;
        }
        for i in 0..scratch.cell_seq.len() {
            let ci = scratch.cell_seq[i];
            let local = tile.cell_center_local(&tile.cells[ci as usize]);
            scratch
                .raw_points
                .push(WorldPos3d::from_chunk_and_local_normalized(
                    sc,
                    local,
                    world.chunk_size,
                ));
        }
    } else {
        if !plan_portal_chain(world, profile_id, sc, s_cell, gc, g_cell, scratch) {
            return false;
        }
        let mut cur_chunk = sc;
        let mut cur_cell = s_cell;
        let chain_len = scratch.portal_seq.len();
        for idx in 0..chain_len {
            let (p_chunk, p_id) = scratch.portal_seq[idx];
            if p_chunk != cur_chunk {
                continue;
            }
            let tile = &world.tiles[&(profile_id, cur_chunk)];
            let portal = &tile.portals[p_id as usize];
            let target_cell = portal.rep_cell;
            if !astar_within_tile(tile, cur_cell, target_cell, scratch) {
                return false;
            }
            for i in 0..scratch.cell_seq.len() {
                let ci = scratch.cell_seq[i];
                let local = tile.cell_center_local(&tile.cells[ci as usize]);
                scratch
                    .raw_points
                    .push(WorldPos3d::from_chunk_and_local_normalized(
                        cur_chunk,
                        local,
                        world.chunk_size,
                    ));
            }
            cur_cell = target_cell;
            if idx + 1 < chain_len {
                let (next_chunk, next_pid) = scratch.portal_seq[idx + 1];
                if next_chunk != cur_chunk
                    && let Some(n_tile) = world.tiles.get(&(profile_id, next_chunk))
                {
                    cur_chunk = next_chunk;
                    cur_cell = n_tile.portals[next_pid as usize].rep_cell;
                }
            }
        }
        if cur_chunk != gc {
            return false;
        }
        let goal_tile = &world.tiles[&(profile_id, gc)];
        if !astar_within_tile(goal_tile, cur_cell, g_cell, scratch) {
            return false;
        }
        for i in 0..scratch.cell_seq.len() {
            let ci = scratch.cell_seq[i];
            let local = goal_tile.cell_center_local(&goal_tile.cells[ci as usize]);
            scratch
                .raw_points
                .push(WorldPos3d::from_chunk_and_local_normalized(
                    gc,
                    local,
                    world.chunk_size,
                ));
        }
    }

    !scratch.raw_points.is_empty()
}

fn resolve_cell(
    world: &NavMeshWorld,
    profile_id: u32,
    mut pos: WorldPos3d,
    radius: f32,
) -> Option<(ChunkCoord, u32)> {
    pos.normalize(world.chunk_size);
    if let Some(tile) = world.tiles.get(&(profile_id, pos.chunk))
        && let Some(ci) = tile.find_nearest_cell(pos.local, radius)
    {
        return Some((pos.chunk, ci));
    }
    let mut best: Option<(f32, ChunkCoord, u32)> = None;
    for dz in -1..=1 {
        for dy in -1..=1 {
            for dx in -1..=1 {
                let c = ChunkCoord::new(pos.chunk.x + dx, pos.chunk.y + dy, pos.chunk.z + dz);
                let Some(tile) = world.tiles.get(&(profile_id, c)) else {
                    continue;
                };
                let rel = pos.relative_to(c, world.chunk_size);
                if let Some(ci) = tile.find_nearest_cell(rel, radius) {
                    let wp = WorldPos3d::from_chunk_and_local_normalized(
                        c,
                        tile.cell_center_local(&tile.cells[ci as usize]),
                        world.chunk_size,
                    );
                    let d_sq = pos.distance_squared_to(wp, world.chunk_size);
                    if best.is_none_or(|(bd, _, _)| d_sq < bd) {
                        best = Some((d_sq, c, ci));
                    }
                }
            }
        }
    }
    best.map(|(_, c, ci)| (c, ci))
}

fn astar_within_tile(
    tile: &NavTile,
    start: u32,
    goal: u32,
    scratch: &mut NavSearchScratch,
) -> bool {
    scratch.cell_seq.clear();
    if start == goal {
        scratch.cell_seq.push(start);
        return true;
    }
    let start_comp = tile.cells[start as usize].component_id;
    let goal_comp = tile.cells[goal as usize].component_id;
    if start_comp == u32::MAX || start_comp != goal_comp {
        return false;
    }

    let stamp = scratch.next_cell_stamp(tile.cells.len());
    let goal_pos = tile.cell_center_local(&tile.cells[goal as usize]);
    let start_pos = tile.cell_center_local(&tile.cells[start as usize]);

    scratch.seen_stamp[start as usize] = stamp;
    scratch.g_score[start as usize] = 0.0;
    scratch.came_from[start as usize] = u32::MAX;
    scratch
        .open_heap
        .push(Reverse((OrdF32(start_pos.distance(goal_pos)), start)));

    let mut found = false;
    while let Some(Reverse((_, cur))) = scratch.open_heap.pop() {
        if cur == goal {
            found = true;
            break;
        }
        let cur_g = scratch.g_score[cur as usize];
        tile.for_each_local_neighbor(cur, |next, step_cost| {
            let tentative_g = cur_g + step_cost;
            let seen = scratch.seen_stamp[next as usize] == stamp;
            if !seen || tentative_g < scratch.g_score[next as usize] {
                scratch.seen_stamp[next as usize] = stamp;
                scratch.g_score[next as usize] = tentative_g;
                scratch.came_from[next as usize] = cur;
                let h = tile
                    .cell_center_local(&tile.cells[next as usize])
                    .distance(goal_pos);
                scratch
                    .open_heap
                    .push(Reverse((OrdF32(tentative_g + h), next)));
            }
        });
    }

    if !found {
        return false;
    }

    let mut cur = goal;
    while cur != u32::MAX {
        scratch.cell_seq.push(cur);
        if cur == start {
            break;
        }
        cur = scratch.came_from[cur as usize];
    }
    scratch.cell_seq.reverse();
    true
}

fn plan_portal_chain(
    world: &NavMeshWorld,
    profile_id: u32,
    start_chunk: ChunkCoord,
    start_cell: u32,
    goal_chunk: ChunkCoord,
    goal_cell: u32,
    scratch: &mut NavSearchScratch,
) -> bool {
    scratch.portal_nodes.clear();
    scratch.portal_map.clear();
    for (&(pid, chunk), tile) in &world.tiles {
        if pid != profile_id {
            continue;
        }
        for portal in &tile.portals {
            scratch.portal_nodes.push((chunk, portal.id));
        }
    }
    scratch
        .portal_nodes
        .sort_unstable_by_key(|&(chunk, pid)| (chunk.x, chunk.y, chunk.z, pid));
    for (idx, &(chunk, pid)) in scratch.portal_nodes.iter().enumerate() {
        scratch.portal_map.insert((chunk, pid), idx);
    }
    let total = scratch.portal_nodes.len();
    if total == 0 {
        return false;
    }

    let stamp = scratch.next_portal_stamp(total);
    let start_tile = &world.tiles[&(profile_id, start_chunk)];
    let goal_tile = &world.tiles[&(profile_id, goal_chunk)];
    let start_comp = start_tile.cells[start_cell as usize].component_id;
    let goal_comp = goal_tile.cells[goal_cell as usize].component_id;
    if start_comp == u32::MAX || goal_comp == u32::MAX {
        return false;
    }
    let start_pos = WorldPos3d::new(
        start_chunk,
        start_tile.cell_center_local(&start_tile.cells[start_cell as usize]),
    );
    let goal_pos = WorldPos3d::new(
        goal_chunk,
        goal_tile.cell_center_local(&goal_tile.cells[goal_cell as usize]),
    );

    for p in &start_tile.portals {
        if start_tile.cells[p.rep_cell as usize].component_id != start_comp {
            continue;
        }
        if let Some(&idx) = scratch.portal_map.get(&(start_chunk, p.id)) {
            let wp = WorldPos3d::new(start_chunk, p.rep_local);
            let g = start_pos.delta_to(wp, world.chunk_size).length();
            let h = wp.delta_to(goal_pos, world.chunk_size).length();
            scratch.portal_stamp[idx] = stamp;
            scratch.portal_g[idx] = g;
            scratch.portal_from[idx] = usize::MAX;
            scratch.portal_heap.push(Reverse((OrdF32(g + h), idx)));
        }
    }

    let mut goal_idx: Option<usize> = None;
    while let Some(Reverse((_, cur_idx))) = scratch.portal_heap.pop() {
        let (c_chunk, p_id) = scratch.portal_nodes[cur_idx];
        let tile = &world.tiles[&(profile_id, c_chunk)];
        let portal = &tile.portals[p_id as usize];

        if c_chunk == goal_chunk && tile.cells[portal.rep_cell as usize].component_id == goal_comp {
            goal_idx = Some(cur_idx);
            break;
        }

        let cur_g = scratch.portal_g[cur_idx];

        // Intra-tile portal transitions.
        for &(other_pid, cost) in &portal.intra_edges {
            if let Some(&n_idx) = scratch.portal_map.get(&(c_chunk, other_pid)) {
                let ng = cur_g + cost;
                let seen = scratch.portal_stamp[n_idx] == stamp;
                if !seen || ng < scratch.portal_g[n_idx] {
                    scratch.portal_stamp[n_idx] = stamp;
                    scratch.portal_g[n_idx] = ng;
                    scratch.portal_from[n_idx] = cur_idx;
                    let n_wp = WorldPos3d::new(c_chunk, tile.portals[other_pid as usize].rep_local);
                    let h = n_wp.delta_to(goal_pos, world.chunk_size).length();
                    scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
                }
            }
        }

        // Inter-tile portal crossing.
        if let Some(np_id) = portal.neighbor_portal
            && let Some(&n_idx) = scratch.portal_map.get(&(portal.neighbor_chunk, np_id))
        {
            let ng = cur_g + NAV_CELL_SIZE;
            let seen = scratch.portal_stamp[n_idx] == stamp;
            if !seen || ng < scratch.portal_g[n_idx] {
                scratch.portal_stamp[n_idx] = stamp;
                scratch.portal_g[n_idx] = ng;
                scratch.portal_from[n_idx] = cur_idx;
                let n_tile = &world.tiles[&(profile_id, portal.neighbor_chunk)];
                let n_wp = WorldPos3d::new(
                    portal.neighbor_chunk,
                    n_tile.portals[np_id as usize].rep_local,
                );
                let h = n_wp.delta_to(goal_pos, world.chunk_size).length();
                scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
            }
        }
    }

    let Some(mut cur) = goal_idx else {
        return false;
    };
    while cur != usize::MAX {
        scratch.portal_seq.push(scratch.portal_nodes[cur]);
        cur = scratch.portal_from[cur];
    }
    scratch.portal_seq.reverse();
    true
}
