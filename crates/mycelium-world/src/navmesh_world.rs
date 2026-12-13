//! Resident [`NavMeshWorld`], `<0.5 ms` cardinal portal stitching, and static/dynamic blocker
//! cutting (`NAV-1`, `NAV-2`, `NAV-3`).

use std::sync::{Arc, Mutex};

use mycelium_api::builtins::{Collider3d, NavLink3d, WorldTransform3d};
use mycelium_api::{Component, LAYER_WORLD_SOLID, NavAgentProfile, NavIslandSummary, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentId, EntityFlags};
use rustc_hash::FxHashMap;

use crate::navmesh::NavTile;
use crate::navmesh_query::{NavSearchScratch, resolve_cell_in_world};

const DIRS_4: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];

/// Resolved off-mesh / dynamic portal navigation link between two resident `NavTile` cells (`NAV-2`, `NAV-3`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyncedNavLink {
    pub profile_id: u32,
    pub start_chunk: ChunkCoord,
    pub start_cell: u32,
    pub start_pos: WorldPos3d,
    pub end_chunk: ChunkCoord,
    pub end_cell: u32,
    pub end_pos: WorldPos3d,
    pub cost: f32,
    pub bidirectional: bool,
    pub active: bool,
    pub traversable_in_audit: bool,
}

/// Complete tiled NavMesh world storing baked tiles per `(profile_id, ChunkCoord)` (`NAV-1`..`NAV-3`).
pub struct NavMeshWorld {
    pub chunk_size: f32,
    pub profiles: Vec<NavAgentProfile>,
    /// Unchanged tile geometry is shared between live state, history and temporary forks.
    pub tiles: FxHashMap<(u32, ChunkCoord), Arc<NavTile>>,
    pub links: Vec<SyncedNavLink>,
    pub(crate) scratch: Mutex<NavSearchScratch>,
    generation: u64,
    wt3_id: Option<ComponentId>,
    col3_id: Option<ComponentId>,
    link3_id: Option<ComponentId>,
    raw_links_scratch: Vec<NavLink3d>,
    last_link_digest: u64,
    links_dirty: bool,
    per_chunk_scratch: FxHashMap<ChunkCoord, Vec<(glam::Vec3, glam::Vec3)>>,
    chunk_digests_scratch: FxHashMap<ChunkCoord, u64>,
    tile_keys_scratch: Vec<(u32, ChunkCoord)>,
    dirty_tiles_scratch: Vec<(u32, ChunkCoord)>,
}

impl std::fmt::Debug for NavMeshWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavMeshWorld")
            .field("chunk_size", &self.chunk_size)
            .field("profiles", &self.profiles)
            .field("tile_count", &self.tiles.len())
            .field("generation", &self.generation)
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
            links: Vec::new(),
            scratch: Mutex::new(NavSearchScratch::new()),
            generation: 1,
            wt3_id: None,
            col3_id: None,
            link3_id: None,
            raw_links_scratch: Vec::new(),
            last_link_digest: 0,
            links_dirty: true,
            per_chunk_scratch: FxHashMap::default(),
            chunk_digests_scratch: FxHashMap::default(),
            tile_keys_scratch: Vec::new(),
            dirty_tiles_scratch: Vec::new(),
        }
    }

    /// Retain topology and blocker state, but give each simulation fresh query scratch.
    pub(crate) fn fork(&self) -> Self {
        Self {
            profiles: self.profiles.clone(),
            tiles: self.tiles.clone(),
            links: self.links.clone(),
            generation: self.generation,
            last_link_digest: self.last_link_digest,
            links_dirty: self.links_dirty,
            ..Self::new(self.chunk_size)
        }
    }

    /// Monotonically increasing topology generation bumped whenever any tile is inserted, removed, or re-cut (`NAV-2`, `NAV-3`).
    #[inline]
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn add_profile(&mut self, profile: NavAgentProfile) {
        if !self.profiles.iter().any(|p| p.id == profile.id) {
            self.profiles.push(profile);
        }
    }

    /// Admit a baked [`NavTile`] and stitch portals to its cardinal resident neighbors in `<0.5 ms` (`NAV-2`).
    pub fn insert_tile(&mut self, tile: NavTile) {
        let key = (tile.profile.id, tile.chunk);
        self.tiles.insert(key, Arc::new(tile));
        self.stitch_tile_portals(key.0, key.1);
        self.links_dirty = true;
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn remove_chunk(&mut self, chunk: ChunkCoord) {
        self.tile_keys_scratch.clear();
        self.tile_keys_scratch
            .extend(self.profiles.iter().map(|p| (p.id, chunk)));
        let mut removed_any = false;
        for idx in 0..self.tile_keys_scratch.len() {
            let (pid, c) = self.tile_keys_scratch[idx];
            if self.tiles.remove(&(pid, c)).is_some() {
                removed_any = true;
                self.clear_neighbor_backlinks(pid, c);
                for (dx, dz) in DIRS_4 {
                    self.stitch_tile_portals(pid, ChunkCoord::new(c.x + dx, c.y, c.z + dz));
                }
            }
        }
        if removed_any {
            self.links_dirty = true;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn clear_neighbor_backlinks(&mut self, profile_id: u32, chunk: ChunkCoord) {
        for (dx, dz) in DIRS_4 {
            let n_chunk = ChunkCoord::new(chunk.x + dx, chunk.y, chunk.z + dz);
            if let Some(neighbor) = self.tiles.get_mut(&(profile_id, n_chunk))
                && neighbor.portals.iter().any(|p| p.neighbor_chunk == chunk)
            {
                let neighbor = Arc::make_mut(neighbor);
                for np in &mut neighbor.portals {
                    if np.neighbor_chunk == chunk {
                        np.neighbor_portal = None;
                        np.neighbor_portals.clear();
                    }
                }
            }
        }
    }

    /// Stitch border portals between `(profile_id, chunk)` and its cardinal neighbors without rebuilding neighbors (`NAV-2`).
    pub fn stitch_tile_portals(&mut self, profile_id: u32, chunk: ChunkCoord) {
        self.clear_neighbor_backlinks(profile_id, chunk);
        let Some(mut shared) = self.tiles.remove(&(profile_id, chunk)) else {
            return;
        };

        let tile = Arc::make_mut(&mut shared);
        for portal in &mut tile.portals {
            portal.neighbor_portal = None;
            portal.neighbor_portals.clear();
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
            let mut matched_ids: Vec<u32> = Vec::new();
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
                    matched_ids.push(np.id);
                    let d = (p_coord - np_coord).abs();
                    if best_match.is_none_or(|(bd, _)| d < bd) {
                        best_match = Some((d, np.id));
                    }
                }
            }
            if let Some((_, best_np_id)) = best_match {
                portal.neighbor_portal = Some(best_np_id);
            }
            for np_id in matched_ids {
                if !portal.neighbor_portals.contains(&np_id) {
                    portal.neighbor_portals.push(np_id);
                }
                if let Some(np) = Arc::make_mut(neighbor).portals.get_mut(np_id as usize) {
                    if np.neighbor_portal.is_none() {
                        np.neighbor_portal = Some(portal.id);
                    }
                    if !np.neighbor_portals.contains(&portal.id) {
                        np.neighbor_portals.push(portal.id);
                    }
                }
            }
        }

        self.tiles.insert((profile_id, chunk), shared);
    }

    /// Cut static ECS/prefab and dynamic non-sensor `Collider3d` blockers into affected resident NavTiles (`NAV-1`, `NAV-2`).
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

        if self.tiles.is_empty() {
            return;
        }

        for boxes in self.per_chunk_scratch.values_mut() {
            boxes.clear();
        }
        self.chunk_digests_scratch.clear();
        self.tile_keys_scratch.clear();
        self.dirty_tiles_scratch.clear();

        let cs = self.chunk_size;
        let pad_border = 1.0_f32;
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
                    if entity.is_local() {
                        continue;
                    }
                    let col = Collider3d::read_component_bytes(
                        &raw[c3_off + i * c3_sz..c3_off + (i + 1) * c3_sz],
                    );
                    if !col.active || col.is_sensor || (col.layers & LAYER_WORLD_SOLID) == 0 {
                        continue;
                    }
                    if world
                        .entities()
                        .get(entity)
                        .is_none_or(|s| !s.flags.contains(EntityFlags::ENABLED))
                    {
                        continue;
                    }
                    let mut wt = WorldTransform3d::read_component_bytes(
                        &raw[wt_off + i * wt_sz..wt_off + (i + 1) * wt_sz],
                    );
                    wt.normalize(cs);
                    let sgl_col = crate::physics::build_sgl_collider3d(entity.raw(), &wt, &col);
                    let half = sgl_col.shape.half_extents();
                    let bmin = sgl_col.position - half;
                    let bmax = sgl_col.position + half;
                    if !bmin.is_finite() || !bmax.is_finite() {
                        continue;
                    }

                    let min_dx = if bmin.x - pad_border < 0.0 { -1 } else { 0 };
                    let max_dx = if bmax.x + pad_border > cs { 1 } else { 0 };
                    let min_dy = if bmin.y - pad_border < 0.0 { -1 } else { 0 };
                    let max_dy = if bmax.y + pad_border > cs { 1 } else { 0 };
                    let min_dz = if bmin.z - pad_border < 0.0 { -1 } else { 0 };
                    let max_dz = if bmax.z + pad_border > cs { 1 } else { 0 };

                    for dy in min_dy..=max_dy {
                        for dz in min_dz..=max_dz {
                            for dx in min_dx..=max_dx {
                                let target_chunk = ChunkCoord::new(
                                    wt.chunk.x + dx,
                                    wt.chunk.y + dy,
                                    wt.chunk.z + dz,
                                );
                                let has_tile = self
                                    .profiles
                                    .iter()
                                    .any(|p| self.tiles.contains_key(&(p.id, target_chunk)));
                                if !has_tile {
                                    continue;
                                }
                                let shift = glam::Vec3::new(dx as f32, dy as f32, dz as f32) * cs;
                                let lmin = bmin - shift;
                                let lmax = bmax - shift;
                                self.per_chunk_scratch
                                    .entry(target_chunk)
                                    .or_default()
                                    .push((lmin, lmax));
                                let entry = self
                                    .chunk_digests_scratch
                                    .entry(target_chunk)
                                    .or_insert(0xcbf2_9ce4_8422_2325);
                                for f in [lmin.x, lmin.y, lmin.z, lmax.x, lmax.y, lmax.z] {
                                    *entry ^= u64::from(f.to_bits());
                                    *entry = entry.wrapping_mul(0x0100_0000_01b3);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.tile_keys_scratch.extend(self.tiles.keys().copied());
        for idx in 0..self.tile_keys_scratch.len() {
            let (pid, chunk) = self.tile_keys_scratch[idx];
            let new_digest = match self.chunk_digests_scratch.get(&chunk).copied() {
                Some(0) => 1,
                Some(d) => d,
                None => 0,
            };
            let Some(tile) = self.tiles.get_mut(&(pid, chunk)) else {
                continue;
            };
            if tile.blocker_digest == new_digest {
                continue;
            }
            let tile = Arc::make_mut(tile);
            tile.blocker_digest = new_digest;
            for c in &mut tile.cells {
                c.blocked = false;
            }
            if let Some(boxes) = self.per_chunk_scratch.get(&chunk) {
                let pad = tile.profile.radius * 0.85;
                let dim = tile.grid_dim as i32;
                for &(bmin, bmax) in boxes {
                    let gx0 = ((bmin.x - pad) / tile.cell_size).floor() as i32;
                    let gx1 = ((bmax.x + pad) / tile.cell_size).floor() as i32;
                    let gz0 = ((bmin.z - pad) / tile.cell_size).floor() as i32;
                    let gz1 = ((bmax.z + pad) / tile.cell_size).floor() as i32;
                    if gx1 < 0 || gx0 >= dim || gz1 < 0 || gz0 >= dim {
                        continue;
                    }
                    let gx0 = gx0.clamp(0, dim - 1);
                    let gx1 = gx1.clamp(0, dim - 1);
                    let gz0 = gz0.clamp(0, dim - 1);
                    let gz1 = gz1.clamp(0, dim - 1);
                    for gz in gz0..=gz1 {
                        let cz = (gz as f32 + 0.5) * tile.cell_size;
                        let dz = (bmin.z - cz).max(0.0).max(cz - bmax.z);
                        for gx in gx0..=gx1 {
                            let cx = (gx as f32 + 0.5) * tile.cell_size;
                            let dx = (bmin.x - cx).max(0.0).max(cx - bmax.x);
                            if dx * dx + dz * dz > pad * pad {
                                continue;
                            }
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
            self.dirty_tiles_scratch.push((pid, chunk));
        }

        let tiles_changed = !self.dirty_tiles_scratch.is_empty();
        if tiles_changed {
            for idx in 0..self.dirty_tiles_scratch.len() {
                let (pid, chunk) = self.dirty_tiles_scratch[idx];
                self.stitch_tile_portals(pid, chunk);
            }
        }
        let links_changed = self.sync_nav_links(world, tiles_changed);
        if tiles_changed || links_changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn sync_nav_links(&mut self, world: &World, force_resolve: bool) -> bool {
        self.link3_id = self
            .link3_id
            .or_else(|| world.components().id_by_slug("nav_link3d"));
        let Some(link_id) = self.link3_id else {
            if !self.links.is_empty() {
                self.links.clear();
                self.last_link_digest = 0;
                self.links_dirty = false;
                return true;
            }
            return false;
        };

        self.raw_links_scratch.clear();
        let link_sz = core::mem::size_of::<NavLink3d>();
        let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
        for arch in &world.archetypes().archetypes {
            let Some(l_col) = arch.layout.column_index(link_id) else {
                continue;
            };
            let l_off = arch.layout.columns[l_col].offset;
            for page in &arch.pages {
                if page.len == 0 {
                    continue;
                }
                let raw = page.as_bytes();
                for (i, &entity) in page.entities[..page.len].iter().enumerate() {
                    if entity.is_local() {
                        continue;
                    }
                    if world
                        .entities()
                        .get(entity)
                        .is_none_or(|s| !s.flags.contains(EntityFlags::ENABLED))
                    {
                        continue;
                    }
                    let slice = &raw[l_off + i * link_sz..l_off + (i + 1) * link_sz];
                    let link = NavLink3d::read_component_bytes(slice);
                    if !link.active && !link.traversable_in_audit {
                        continue;
                    }
                    for &b in slice {
                        digest ^= u64::from(b);
                        digest = digest.wrapping_mul(0x0100_0000_01b3);
                    }
                    self.raw_links_scratch.push(link);
                }
            }
        }
        if self.raw_links_scratch.is_empty() {
            digest = 0;
        } else if digest == 0 {
            digest = 1;
        }

        if !force_resolve && !self.links_dirty && digest == self.last_link_digest {
            return false;
        }
        self.last_link_digest = digest;
        self.links_dirty = false;
        self.links.clear();

        let cs = self.chunk_size;
        for idx in 0..self.raw_links_scratch.len() {
            let raw = self.raw_links_scratch[idx];
            let start_wp =
                WorldPos3d::from_chunk_and_local_normalized(raw.start_chunk, raw.start_local, cs);
            let end_wp =
                WorldPos3d::from_chunk_and_local_normalized(raw.end_chunk, raw.end_local, cs);
            let (Some((sc, s_cell)), Some((ec, e_cell))) = (
                resolve_cell_in_world(self, raw.profile_id, start_wp, 2.5),
                resolve_cell_in_world(self, raw.profile_id, end_wp, 2.5),
            ) else {
                continue;
            };
            let s_tile = &self.tiles[&(raw.profile_id, sc)];
            let e_tile = &self.tiles[&(raw.profile_id, ec)];
            let s_pos = WorldPos3d::from_chunk_and_local_normalized(
                sc,
                s_tile.cell_center_local(&s_tile.cells[s_cell as usize]),
                cs,
            );
            let e_pos = WorldPos3d::from_chunk_and_local_normalized(
                ec,
                e_tile.cell_center_local(&e_tile.cells[e_cell as usize]),
                cs,
            );
            let mult = if raw.cost_multiplier.is_finite() && raw.cost_multiplier > 0.0 {
                raw.cost_multiplier
            } else {
                1.0
            };
            let dist = s_pos.delta_to(e_pos, cs).length().max(0.25);
            self.links.push(SyncedNavLink {
                profile_id: raw.profile_id,
                start_chunk: sc,
                start_cell: s_cell,
                start_pos: s_pos,
                end_chunk: ec,
                end_cell: e_cell,
                end_pos: e_pos,
                cost: dist * mult,
                bidirectional: raw.bidirectional,
                active: raw.active,
                traversable_in_audit: raw.traversable_in_audit,
            });
        }
        true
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
