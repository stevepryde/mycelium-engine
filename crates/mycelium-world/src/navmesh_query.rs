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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum HighNavNode {
    Portal { chunk: ChunkCoord, portal_id: u32 },
    LinkStart { link_idx: u32 },
    LinkEnd { link_idx: u32 },
    Goal,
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

    portal_nodes: Vec<HighNavNode>,
    portal_map: FxHashMap<HighNavNode, usize>,
    portal_heap: BinaryHeap<Reverse<(OrdF32, usize)>>,
    portal_g: Vec<f32>,
    portal_from: Vec<usize>,
    portal_stamp: Vec<u32>,
    portal_seq: Vec<HighNavNode>,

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
    if s_comp == u32::MAX || g_comp == u32::MAX {
        return false;
    }
    if sc == gc && s_comp == g_comp {
        return true;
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
    let start_comp = world.tiles[&(profile_id, sc)].cells[s_cell as usize].component_id;
    let goal_comp = world.tiles[&(profile_id, gc)].cells[g_cell as usize].component_id;
    if start_comp == u32::MAX || goal_comp == u32::MAX {
        return false;
    }
    scratch.raw_points.clear();

    if sc == gc && start_comp == goal_comp {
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
        let mut cur_comp = start_comp;
        let chain_len = scratch.portal_seq.len();
        for idx in 0..chain_len {
            let node = scratch.portal_seq[idx];
            let (n_chunk, n_cell, n_comp) =
                high_node_cell(world, profile_id, node, gc, g_cell, goal_comp);
            if n_chunk == cur_chunk && n_comp == cur_comp {
                let tile = &world.tiles[&(profile_id, cur_chunk)];
                if !astar_within_tile(tile, cur_cell, n_cell, scratch) {
                    return false;
                }
                for i in 0..scratch.cell_seq.len() {
                    let ci = scratch.cell_seq[i];
                    let local = tile.cell_center_local(&tile.cells[ci as usize]);
                    let wp = WorldPos3d::from_chunk_and_local_normalized(
                        cur_chunk,
                        local,
                        world.chunk_size,
                    );
                    if scratch.raw_points.last().copied() != Some(wp) {
                        scratch.raw_points.push(wp);
                    }
                }
                cur_cell = n_cell;
            } else {
                // Transition across a stitched chunk border portal or an off-mesh NavLink3d.
                let tile = &world.tiles[&(profile_id, n_chunk)];
                let local = tile.cell_center_local(&tile.cells[n_cell as usize]);
                let wp = WorldPos3d::from_chunk_and_local_normalized(
                    n_chunk,
                    local,
                    world.chunk_size,
                );
                if scratch.raw_points.last().copied() != Some(wp) {
                    scratch.raw_points.push(wp);
                }
                cur_chunk = n_chunk;
                cur_cell = n_cell;
                cur_comp = n_comp;
            }
        }
        if cur_chunk != gc || cur_cell != g_cell {
            return false;
        }
    }

    !scratch.raw_points.is_empty()
}

pub(crate) fn resolve_cell_in_world(
    world: &NavMeshWorld,
    profile_id: u32,
    pos: WorldPos3d,
    radius: f32,
) -> Option<(ChunkCoord, u32)> {
    resolve_cell(world, profile_id, pos, radius)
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

fn high_node_cell(
    world: &NavMeshWorld,
    profile_id: u32,
    node: HighNavNode,
    goal_chunk: ChunkCoord,
    goal_cell: u32,
    goal_comp: u32,
) -> (ChunkCoord, u32, u32) {
    match node {
        HighNavNode::Portal { chunk, portal_id } => {
            let tile = &world.tiles[&(profile_id, chunk)];
            let cell = tile.portals[portal_id as usize].rep_cell;
            (chunk, cell, tile.cells[cell as usize].component_id)
        }
        HighNavNode::LinkStart { link_idx } => {
            let l = &world.links[link_idx as usize];
            let tile = &world.tiles[&(profile_id, l.start_chunk)];
            (
                l.start_chunk,
                l.start_cell,
                tile.cells[l.start_cell as usize].component_id,
            )
        }
        HighNavNode::LinkEnd { link_idx } => {
            let l = &world.links[link_idx as usize];
            let tile = &world.tiles[&(profile_id, l.end_chunk)];
            (
                l.end_chunk,
                l.end_cell,
                tile.cells[l.end_cell as usize].component_id,
            )
        }
        HighNavNode::Goal => (goal_chunk, goal_cell, goal_comp),
    }
}

fn high_node_pos(
    world: &NavMeshWorld,
    profile_id: u32,
    node: HighNavNode,
    goal_pos: WorldPos3d,
) -> WorldPos3d {
    match node {
        HighNavNode::Portal { chunk, portal_id } => {
            let tile = &world.tiles[&(profile_id, chunk)];
            WorldPos3d::new(chunk, tile.portals[portal_id as usize].rep_local)
        }
        HighNavNode::LinkStart { link_idx } => world.links[link_idx as usize].start_pos,
        HighNavNode::LinkEnd { link_idx } => world.links[link_idx as usize].end_pos,
        HighNavNode::Goal => goal_pos,
    }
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
            scratch.portal_nodes.push(HighNavNode::Portal {
                chunk,
                portal_id: portal.id,
            });
        }
    }
    let mut has_active_links = false;
    for (idx, link) in world.links.iter().enumerate() {
        if link.profile_id != profile_id || !link.active {
            continue;
        }
        if !world.tiles.contains_key(&(profile_id, link.start_chunk))
            || !world.tiles.contains_key(&(profile_id, link.end_chunk))
        {
            continue;
        }
        has_active_links = true;
        scratch
            .portal_nodes
            .push(HighNavNode::LinkStart { link_idx: idx as u32 });
        scratch
            .portal_nodes
            .push(HighNavNode::LinkEnd { link_idx: idx as u32 });
    }
    scratch.portal_nodes.push(HighNavNode::Goal);
    scratch.portal_nodes.sort_unstable();
    for (idx, &node) in scratch.portal_nodes.iter().enumerate() {
        scratch.portal_map.insert(node, idx);
    }
    let total = scratch.portal_nodes.len();
    if total <= 1 {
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
    let goal_node_idx = scratch.portal_map[&HighNavNode::Goal];

    for (idx, &node) in scratch.portal_nodes.iter().enumerate() {
        let (nc, _, ncomp) =
            high_node_cell(world, profile_id, node, goal_chunk, goal_cell, goal_comp);
        if nc != start_chunk || ncomp != start_comp {
            continue;
        }
        let wp = high_node_pos(world, profile_id, node, goal_pos);
        let g = start_pos.delta_to(wp, world.chunk_size).length();
        let h = wp.delta_to(goal_pos, world.chunk_size).length();
        scratch.portal_stamp[idx] = stamp;
        scratch.portal_g[idx] = g;
        scratch.portal_from[idx] = usize::MAX;
        scratch.portal_heap.push(Reverse((OrdF32(g + h), idx)));
    }

    let mut reached_goal = false;
    while let Some(Reverse((_, cur_idx))) = scratch.portal_heap.pop() {
        if cur_idx == goal_node_idx {
            reached_goal = true;
            break;
        }
        let cur_node = scratch.portal_nodes[cur_idx];
        let (c_chunk, _, c_comp) =
            high_node_cell(world, profile_id, cur_node, goal_chunk, goal_cell, goal_comp);
        let c_pos = high_node_pos(world, profile_id, cur_node, goal_pos);
        let cur_g = scratch.portal_g[cur_idx];

        // Direct reachability to Goal whenever standing inside the goal component.
        if c_chunk == goal_chunk && c_comp == goal_comp {
            let ng = cur_g + c_pos.delta_to(goal_pos, world.chunk_size).length();
            let seen = scratch.portal_stamp[goal_node_idx] == stamp;
            if !seen || ng < scratch.portal_g[goal_node_idx] {
                scratch.portal_stamp[goal_node_idx] = stamp;
                scratch.portal_g[goal_node_idx] = ng;
                scratch.portal_from[goal_node_idx] = cur_idx;
                scratch
                    .portal_heap
                    .push(Reverse((OrdF32(ng), goal_node_idx)));
            }
        }

        match cur_node {
            HighNavNode::Portal { chunk, portal_id } => {
                let tile = &world.tiles[&(profile_id, chunk)];
                let portal = &tile.portals[portal_id as usize];
                for &(other_pid, cost) in &portal.intra_edges {
                    if let Some(&n_idx) = scratch.portal_map.get(&HighNavNode::Portal {
                        chunk,
                        portal_id: other_pid,
                    }) {
                        let ng = cur_g + cost;
                        let seen = scratch.portal_stamp[n_idx] == stamp;
                        if !seen || ng < scratch.portal_g[n_idx] {
                            scratch.portal_stamp[n_idx] = stamp;
                            scratch.portal_g[n_idx] = ng;
                            scratch.portal_from[n_idx] = cur_idx;
                            let n_wp =
                                WorldPos3d::new(chunk, tile.portals[other_pid as usize].rep_local);
                            let h = n_wp.delta_to(goal_pos, world.chunk_size).length();
                            scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
                        }
                    }
                }
                for &np_id in &portal.neighbor_portals {
                    if let Some(&n_idx) = scratch.portal_map.get(&HighNavNode::Portal {
                        chunk: portal.neighbor_chunk,
                        portal_id: np_id,
                    }) {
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
            }
            HighNavNode::LinkStart { link_idx } => {
                let link = &world.links[link_idx as usize];
                if let Some(&n_idx) = scratch.portal_map.get(&HighNavNode::LinkEnd { link_idx }) {
                    let ng = cur_g + link.cost;
                    let seen = scratch.portal_stamp[n_idx] == stamp;
                    if !seen || ng < scratch.portal_g[n_idx] {
                        scratch.portal_stamp[n_idx] = stamp;
                        scratch.portal_g[n_idx] = ng;
                        scratch.portal_from[n_idx] = cur_idx;
                        let h = link.end_pos.delta_to(goal_pos, world.chunk_size).length();
                        scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
                    }
                }
            }
            HighNavNode::LinkEnd { link_idx } => {
                let link = &world.links[link_idx as usize];
                if link.bidirectional
                    && let Some(&n_idx) =
                        scratch.portal_map.get(&HighNavNode::LinkStart { link_idx })
                {
                    let ng = cur_g + link.cost;
                    let seen = scratch.portal_stamp[n_idx] == stamp;
                    if !seen || ng < scratch.portal_g[n_idx] {
                        scratch.portal_stamp[n_idx] = stamp;
                        scratch.portal_g[n_idx] = ng;
                        scratch.portal_from[n_idx] = cur_idx;
                        let h = link.start_pos.delta_to(goal_pos, world.chunk_size).length();
                        scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
                    }
                }
            }
            HighNavNode::Goal => {}
        }

        // Intra-component transitions involving off-mesh NavLink3d endpoints.
        if has_active_links {
            for (n_idx, &other_node) in scratch.portal_nodes.iter().enumerate() {
                if n_idx == cur_idx || other_node == HighNavNode::Goal {
                    continue;
                }
                if matches!(cur_node, HighNavNode::Portal { .. })
                    && matches!(other_node, HighNavNode::Portal { .. })
                {
                    continue;
                }
                let (oc, _, ocomp) =
                    high_node_cell(world, profile_id, other_node, goal_chunk, goal_cell, goal_comp);
                if oc != c_chunk || ocomp != c_comp {
                    continue;
                }
                let o_pos = high_node_pos(world, profile_id, other_node, goal_pos);
                let ng = cur_g + c_pos.delta_to(o_pos, world.chunk_size).length();
                let seen = scratch.portal_stamp[n_idx] == stamp;
                if !seen || ng < scratch.portal_g[n_idx] {
                    scratch.portal_stamp[n_idx] = stamp;
                    scratch.portal_g[n_idx] = ng;
                    scratch.portal_from[n_idx] = cur_idx;
                    let h = o_pos.delta_to(goal_pos, world.chunk_size).length();
                    scratch.portal_heap.push(Reverse((OrdF32(ng + h), n_idx)));
                }
            }
        }
    }

    if !reached_goal {
        return false;
    }
    let mut cur = goal_node_idx;
    while cur != usize::MAX {
        scratch.portal_seq.push(scratch.portal_nodes[cur]);
        cur = scratch.portal_from[cur];
    }
    scratch.portal_seq.reverse();
    true
}
