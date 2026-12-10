//! Resident [`NavMeshWorld`], `<0.5 ms` cardinal portal stitching, and dynamic blocker
//! cutting (`NAV-2`, `NAV-3`).

use std::sync::Mutex;

use mycelium_api::builtins::{Collider3d, WorldTransform3d};
use mycelium_api::{Component, NavAgentProfile, NavIslandSummary, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityFlags};
use rustc_hash::FxHashMap;

use crate::navmesh::NavTile;
use crate::navmesh_query::NavSearchScratch;

const DIRS_4: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

/// Complete tiled NavMesh world storing baked tiles per `(profile_id, ChunkCoord)` (`NAV-1`..`NAV-3`).
pub struct NavMeshWorld {
    pub chunk_size: f32,
    pub profiles: Vec<NavAgentProfile>,
    pub tiles: FxHashMap<(u32, ChunkCoord), NavTile>,
    pub(crate) scratch: Mutex<NavSearchScratch>,
    wt3_id: Option<ComponentId>,
    col3_id: Option<ComponentId>,
}

impl std::fmt::Debug for NavMeshWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavMeshWorld")
            .field("chunk_size", &self.chunk_size)
            .field("profiles", &self.profiles)
            .field("tile_count", &self.tiles.len())
            .finish_non_exhaustive()
    }
}

impl NavMeshWorld {
    #[must_use]
    pub fn new(chunk_size: f32) -> Self {
        Self {
            chunk_size,
            profiles: vec![NavAgentProfile::default()],
            tiles: FxHashMap::default(),
            scratch: Mutex::new(NavSearchScratch::new()),
            wt3_id: None,
            col3_id: None,
        }
    }

    pub fn add_profile(&mut self, profile: NavAgentProfile) {
        if !self.profiles.iter().any(|p| p.id == profile.id) {
            self.profiles.push(profile);
        }
    }

    /// Admit a baked [`NavTile`] and stitch portals to its 6 cardinal resident neighbors in `<0.5 ms` (`NAV-2`).
    pub fn insert_tile(&mut self, tile: NavTile) {
        let key = (tile.profile.id, tile.chunk);
        self.tiles.insert(key, tile);
        self.stitch_tile_portals(key.0, key.1);
    }

    pub fn remove_chunk(&mut self, chunk: ChunkCoord) {
        let keys: Vec<(u32, ChunkCoord)> = self.profiles.iter().map(|p| (p.id, chunk)).collect();
        for (pid, c) in keys {
            self.tiles.remove(&(pid, c));
            for (dx, dz) in DIRS_4 {
                self.stitch_tile_portals(pid, ChunkCoord::new(c.x + dx, c.y, c.z + dz));
            }
        }
    }

    /// Stitch border portals between `(profile_id, chunk)` and its cardinal neighbors without rebuilding neighbors (`NAV-2`).
    pub fn stitch_tile_portals(&mut self, profile_id: u32, chunk: ChunkCoord) {
        let Some(mut tile) = self.tiles.remove(&(profile_id, chunk)) else {
            return;
        };

        for portal in &mut tile.portals {
            portal.neighbor_portal = None;
            let n_chunk = portal.neighbor_chunk;
            let Some(neighbor) = self.tiles.get_mut(&(profile_id, n_chunk)) else {
                continue;
            };
            let opp_dir = match portal.dir {
                0 => 1,
                1 => 0,
                2 => 3,
                3 => 2,
                4 => 5,
                _ => 4,
            };
            let step_h = tile.profile.step_height.min(neighbor.profile.step_height);
            let mut best_match: Option<(f32, u32)> = None;
            for np in &neighbor.portals {
                if np.dir != opp_dir {
                    continue;
                }
                let p_coord = if portal.dir <= 1 {
                    portal.rep_local.z
                } else {
                    portal.rep_local.x
                };
                let np_coord = if portal.dir <= 1 {
                    np.rep_local.z
                } else {
                    np.rep_local.x
                };
                let mut overlaps = false;
                for &ca_idx in &portal.cell_indices {
                    let ca = tile.cells[ca_idx as usize];
                    let ca_pos = if portal.dir <= 1 { ca.gz } else { ca.gx };
                    for &cb_idx in &np.cell_indices {
                        let cb = neighbor.cells[cb_idx as usize];
                        let cb_pos = if portal.dir <= 1 { cb.gz } else { cb.gx };
                        if ca_pos == cb_pos && (ca.y - cb.y).abs() <= step_h {
                            overlaps = true;
                            break;
                        }
                    }
                    if overlaps {
                        break;
                    }
                }
                if overlaps {
                    let d = (p_coord - np_coord).abs();
                    if best_match.is_none_or(|(bd, _)| d < bd) {
                        best_match = Some((d, np.id));
                    }
                }
            }
            if let Some((_, np_id)) = best_match {
                portal.neighbor_portal = Some(np_id);
                if let Some(np) = neighbor.portals.get_mut(np_id as usize) {
                    np.neighbor_portal = Some(portal.id);
                }
            }
        }

        self.tiles.insert((profile_id, chunk), tile);
    }

    /// Cut dynamic non-sensor `Collider3d` blockers into affected resident NavTiles (`NAV-2`).
    pub fn sync_dynamic_blockers(&mut self, world: &World) {
        self.wt3_id = self
            .wt3_id
            .or_else(|| world.components().id_by_slug("world_transform3d"));
        self.col3_id = self
            .col3_id
            .or_else(|| world.components().id_by_slug("collider3d"));
        let (Some(wt_id), Some(c3_id)) = (self.wt3_id, self.col3_id) else {
            return;
        };

        let mut per_chunk: FxHashMap<ChunkCoord, Vec<(glam::Vec3, glam::Vec3)>> =
            FxHashMap::default();
        let mut chunk_digests: FxHashMap<ChunkCoord, u64> = FxHashMap::default();

        let wt_sz = core::mem::size_of::<WorldTransform3d>();
        let c3_sz = core::mem::size_of::<Collider3d>();
        for arch in &world.archetypes().archetypes {
            let (Some(wt_col), Some(c3_col)) = (
                arch.layout.column_index(wt_id),
                arch.layout.column_index(c3_id),
            ) else {
                continue;
            };
            for page in &arch.pages {
                if page.len == 0 {
                    continue;
                }
                let raw = page.as_bytes();
                let wt_off = arch.layout.columns[wt_col].offset;
                let c3_off = arch.layout.columns[c3_col].offset;
                for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                    let col = Collider3d::read_component_bytes(
                        &raw[c3_off + i * c3_sz..c3_off + (i + 1) * c3_sz],
                    );
                    if !col.active || col.is_sensor {
                        continue;
                    }
                    let is_static = world
                        .entities()
                        .get(entity)
                        .is_some_and(|s| s.flags.contains(EntityFlags::STATIC));
                    if is_static {
                        continue;
                    }
                    let mut wt = WorldTransform3d::read_component_bytes(
                        &raw[wt_off + i * wt_sz..wt_off + (i + 1) * wt_sz],
                    );
                    wt.normalize(self.chunk_size);
                    let sgl_col = crate::physics::build_sgl_collider3d(entity.raw(), &wt, &col);
                    let half = sgl_col.shape.half_extents();
                    let bmin = sgl_col.position - half;
                    let bmax = sgl_col.position + half;
                    per_chunk.entry(wt.chunk).or_default().push((bmin, bmax));
                    let entry = chunk_digests
                        .entry(wt.chunk)
                        .or_insert(0xcbf2_9ce4_8422_2325);
                    for f in [bmin.x, bmin.y, bmin.z, bmax.x, bmax.y, bmax.z] {
                        *entry ^= u64::from(f.to_bits());
                        *entry = entry.wrapping_mul(0x0100_0000_01b3);
                    }
                }
            }
        }

        let keys: Vec<(u32, ChunkCoord)> = self.tiles.keys().copied().collect();
        let mut dirty_tiles = Vec::new();
        for (pid, chunk) in keys {
            let new_digest = chunk_digests.get(&chunk).copied().unwrap_or(0);
            let Some(tile) = self.tiles.get_mut(&(pid, chunk)) else {
                continue;
            };
            if tile.blocker_digest == new_digest {
                continue;
            }
            tile.blocker_digest = new_digest;
            for c in &mut tile.cells {
                c.blocked = false;
            }
            if let Some(boxes) = per_chunk.get(&chunk) {
                let pad = tile.profile.radius * 0.85;
                let dim = tile.grid_dim as i32;
                for &(bmin, bmax) in boxes {
                    let gx0 = (((bmin.x - pad) / tile.cell_size).floor() as i32).clamp(0, dim - 1);
                    let gx1 = (((bmax.x + pad) / tile.cell_size).floor() as i32).clamp(0, dim - 1);
                    let gz0 = (((bmin.z - pad) / tile.cell_size).floor() as i32).clamp(0, dim - 1);
                    let gz1 = (((bmax.z + pad) / tile.cell_size).floor() as i32).clamp(0, dim - 1);
                    for gz in gz0..=gz1 {
                        for gx in gx0..=gx1 {
                            for ci in tile.col_cells(gx as u16, gz as u16) {
                                let cell = &mut tile.cells[ci];
                                if cell.y + tile.profile.step_height < bmax.y
                                    && cell.y + tile.profile.height > bmin.y
                                {
                                    cell.blocked = true;
                                }
                            }
                        }
                    }
                }
            }
            tile.rebuild_local_connectivity();
            dirty_tiles.push((pid, chunk));
        }

        for (pid, chunk) in dirty_tiles {
            self.stitch_tile_portals(pid, chunk);
        }
    }

    /// Analyze connected walkable islands across `[min_chunk..=max_chunk]` (`NAV-3`).
    #[must_use]
    pub fn connected_islands(
        &self,
        profile_id: u32,
        min_chunk: ChunkCoord,
        max_chunk: ChunkCoord,
    ) -> NavIslandSummary {
        crate::navmesh_audit::compute_connected_islands(self, profile_id, min_chunk, max_chunk)
    }

    pub fn find_path(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut Vec<WorldPos3d>,
    ) -> bool {
        crate::navmesh_query::find_path(self, profile_id, start, goal, out_waypoints)
    }

    pub fn find_path_slice(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        crate::navmesh_query::find_path_slice(self, profile_id, start, goal, out_waypoints)
    }

    #[must_use]
    pub fn closest_nav_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d> {
        crate::navmesh_query::closest_nav_point(self, profile_id, pos, search_radius)
    }

    #[must_use]
    pub fn is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool {
        crate::navmesh_query::is_reachable(self, profile_id, start, goal)
    }
}
