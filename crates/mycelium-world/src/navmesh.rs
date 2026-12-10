//! Tiled NavMesh data model (`NavTile`, `NavCell`, `NavPortal`) and connectivity (`NAV-1`..`NAV-3`).

use std::collections::VecDeque;

use glam::Vec3;
use mycelium_api::NavAgentProfile;
use mycelium_schema::ChunkCoord;

use crate::navmesh_bake::count_greedy_rects;

pub use crate::navmesh_bake::bake_chunk_nav_tile;
pub use crate::navmesh_query::NavSearchScratch;
pub use crate::navmesh_world::NavMeshWorld;

/// Cell resolution (metres) used inside each tiled NavMesh chunk (`0.5 m` resolves `0.4 m` radius + stairs).
pub const NAV_CELL_SIZE: f32 = 0.5;

const DIRS_4: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
const DIRS_8: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (-1, 1),
    (1, -1),
    (1, 1),
];

/// Single walkable surface cell inside a chunk's [`NavTile`] (`NAV-1`).
#[derive(Clone, Copy, Debug)]
pub struct NavCell {
    pub gx: u16,
    pub gz: u16,
    pub y: f32,
    pub normal_y: f32,
    pub blocked: bool,
    pub component_id: u32,
}

/// Border portal linking a [`NavTile`] to an adjacent cardinal neighbor chunk (`NAV-2`).
#[derive(Clone, Debug)]
pub struct NavPortal {
    pub id: u32,
    pub dir: u8,
    pub cell_indices: Vec<u32>,
    pub rep_cell: u32,
    pub rep_local: Vec3,
    pub neighbor_chunk: ChunkCoord,
    pub neighbor_portal: Option<u32>,
    pub neighbor_portals: Vec<u32>,
    pub intra_edges: Vec<(u32, f32)>,
}

/// Baked tiled NavMesh for one `32 m` chunk (`NAV-1`, `NAV-2`).
#[derive(Clone, Debug)]
pub struct NavTile {
    pub chunk: ChunkCoord,
    pub chunk_size: f32,
    pub cell_size: f32,
    pub grid_dim: u16,
    pub profile: NavAgentProfile,
    pub cells: Vec<NavCell>,
    /// `(start_index, count)` into `cells` for column `gz * grid_dim + gx`.
    pub columns: Vec<(u32, u16)>,
    pub portals: Vec<NavPortal>,
    pub polygon_count: usize,
    pub blocker_digest: u64,
}

impl NavTile {
    #[inline]
    #[must_use]
    pub fn col_cells(&self, gx: u16, gz: u16) -> core::ops::Range<usize> {
        let dim = self.grid_dim as usize;
        let idx = (gz as usize) * dim + (gx as usize);
        let (start, len) = self.columns[idx];
        (start as usize)..(start as usize + len as usize)
    }

    #[inline]
    #[must_use]
    pub fn cell_center_local(&self, cell: &NavCell) -> Vec3 {
        Vec3::new(
            (f32::from(cell.gx) + 0.5) * self.cell_size,
            cell.y,
            (f32::from(cell.gz) + 0.5) * self.cell_size,
        )
    }

    /// Find the closest unblocked walkable cell index in this tile matching `local_pos` (`NAV-3`).
    #[must_use]
    pub fn find_nearest_cell(&self, local_pos: Vec3, max_radius: f32) -> Option<u32> {
        let dim = self.grid_dim as i32;
        let cx = (local_pos.x / self.cell_size).floor() as i32;
        let cz = (local_pos.z / self.cell_size).floor() as i32;
        let r_cells = (max_radius / self.cell_size).ceil() as i32;

        let x0 = (cx - r_cells).clamp(0, dim - 1);
        let x1 = (cx + r_cells).clamp(0, dim - 1);
        let z0 = (cz - r_cells).clamp(0, dim - 1);
        let z1 = (cz + r_cells).clamp(0, dim - 1);

        let mut best: Option<(f32, u32)> = None;
        let max_sq = max_radius * max_radius + 4.0;
        for gz in z0..=z1 {
            for gx in x0..=x1 {
                for ci in self.col_cells(gx as u16, gz as u16) {
                    let cell = &self.cells[ci];
                    if cell.blocked {
                        continue;
                    }
                    let center = self.cell_center_local(cell);
                    let d_sq = center.distance_squared(local_pos);
                    if d_sq <= max_sq && best.is_none_or(|(b, _)| d_sq < b) {
                        best = Some((d_sq, ci as u32));
                    }
                }
            }
        }
        best.map(|(_, idx)| idx)
    }

    /// Iterate walkable neighbor cell indices inside this tile from `cell_idx`.
    pub fn for_each_local_neighbor(&self, cell_idx: u32, mut visit: impl FnMut(u32, f32)) {
        let cell = self.cells[cell_idx as usize];
        if cell.blocked {
            return;
        }
        let dim = self.grid_dim as i32;
        let step_h = self.profile.step_height;
        for (dx, dz) in DIRS_8 {
            let nx = i32::from(cell.gx) + dx;
            let nz = i32::from(cell.gz) + dz;
            if nx < 0 || nx >= dim || nz < 0 || nz >= dim {
                continue;
            }
            if dx != 0 && dz != 0 {
                let ok_x = self.has_walkable_near(
                    (i32::from(cell.gx) + dx) as u16,
                    cell.gz,
                    cell.y,
                    step_h,
                );
                let ok_z = self.has_walkable_near(
                    cell.gx,
                    (i32::from(cell.gz) + dz) as u16,
                    cell.y,
                    step_h,
                );
                if !ok_x || !ok_z {
                    continue;
                }
            }
            for n_idx in self.col_cells(nx as u16, nz as u16) {
                let nc = self.cells[n_idx];
                if nc.blocked {
                    continue;
                }
                if (nc.y - cell.y).abs() <= step_h {
                    let step_dist = if dx != 0 && dz != 0 {
                        self.cell_size * core::f32::consts::SQRT_2
                    } else {
                        self.cell_size
                    };
                    visit(n_idx as u32, step_dist);
                }
            }
        }
    }

    #[inline]
    fn has_walkable_near(&self, gx: u16, gz: u16, y: f32, step_h: f32) -> bool {
        for ci in self.col_cells(gx, gz) {
            let c = self.cells[ci];
            if !c.blocked && (c.y - y).abs() <= step_h {
                return true;
            }
        }
        false
    }

    /// Recompute local component IDs, merged polygon estimate, and border portals (`NAV-2`).
    pub fn rebuild_local_connectivity(&mut self) {
        let n = self.cells.len();
        for c in &mut self.cells {
            c.component_id = u32::MAX;
        }
        let mut comp_id = 0u32;
        let mut queue = VecDeque::new();
        for start in 0..n {
            if self.cells[start].blocked || self.cells[start].component_id != u32::MAX {
                continue;
            }
            self.cells[start].component_id = comp_id;
            queue.push_back(start as u32);
            while let Some(cur) = queue.pop_front() {
                let c_cur = self.cells[cur as usize];
                for (dx, dz) in DIRS_4 {
                    let nx = i32::from(c_cur.gx) + dx;
                    let nz = i32::from(c_cur.gz) + dz;
                    if nx < 0
                        || nx >= i32::from(self.grid_dim)
                        || nz < 0
                        || nz >= i32::from(self.grid_dim)
                    {
                        continue;
                    }
                    for n_idx in self.col_cells(nx as u16, nz as u16) {
                        let nc = self.cells[n_idx];
                        if !nc.blocked
                            && nc.component_id == u32::MAX
                            && (nc.y - c_cur.y).abs() <= self.profile.step_height
                        {
                            self.cells[n_idx].component_id = comp_id;
                            queue.push_back(n_idx as u32);
                        }
                    }
                }
            }
            comp_id += 1;
        }

        self.polygon_count = count_greedy_rects(self);
        self.build_border_portals();
    }

    fn build_border_portals(&mut self) {
        self.portals.clear();
        let dim = self.grid_dim;
        let last = dim.saturating_sub(1);

        let borders: [(u8, ChunkCoord); 4] = [
            (
                0,
                ChunkCoord::new(self.chunk.x - 1, self.chunk.y, self.chunk.z),
            ),
            (
                1,
                ChunkCoord::new(self.chunk.x + 1, self.chunk.y, self.chunk.z),
            ),
            (
                2,
                ChunkCoord::new(self.chunk.x, self.chunk.y, self.chunk.z - 1),
            ),
            (
                3,
                ChunkCoord::new(self.chunk.x, self.chunk.y, self.chunk.z + 1),
            ),
        ];

        for (dir, neighbor_chunk) in borders {
            let mut active_runs: Vec<Vec<u32>> = Vec::new();
            for coord in 0..dim {
                let (gx, gz) = match dir {
                    0 => (0, coord),
                    1 => (last, coord),
                    2 => (coord, 0),
                    _ => (coord, last),
                };
                for ci in self.col_cells(gx, gz) {
                    let c = self.cells[ci];
                    if c.blocked {
                        continue;
                    }
                    let mut attached = false;
                    for run in &mut active_runs {
                        if let Some(&prev_idx) = run.last() {
                            let prev = self.cells[prev_idx as usize];
                            let prev_coord = if dir <= 1 { prev.gz } else { prev.gx };
                            if prev_coord + 1 == coord
                                && prev.component_id == c.component_id
                                && (prev.y - c.y).abs() <= self.profile.step_height
                            {
                                run.push(ci as u32);
                                attached = true;
                                break;
                            }
                        }
                    }
                    if !attached {
                        active_runs.push(vec![ci as u32]);
                    }
                }
            }

            for run in active_runs {
                if run.is_empty() {
                    continue;
                }
                let mid = run[run.len() / 2];
                let rep_local = self.cell_center_local(&self.cells[mid as usize]);
                let id = self.portals.len() as u32;
                self.portals.push(NavPortal {
                    id,
                    dir,
                    cell_indices: run,
                    rep_cell: mid,
                    rep_local,
                    neighbor_chunk,
                    neighbor_portal: None,
                    neighbor_portals: Vec::new(),
                    intra_edges: Vec::new(),
                });
            }
        }

        for i in 0..self.portals.len() {
            let ci = self.cells[self.portals[i].rep_cell as usize].component_id;
            let pi = self.portals[i].rep_local;
            for j in (i + 1)..self.portals.len() {
                let cj = self.cells[self.portals[j].rep_cell as usize].component_id;
                if ci == cj && ci != u32::MAX {
                    let dist = pi.distance(self.portals[j].rep_local).max(0.1);
                    self.portals[i].intra_edges.push((j as u32, dist));
                    self.portals[j].intra_edges.push((i as u32, dist));
                }
            }
        }
    }
}
