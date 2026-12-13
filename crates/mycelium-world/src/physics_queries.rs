//! Zero-allocation stack queries (`step_mover3d`, `step_mover2d`, `pick_ray3d`,
//! `pick_ray3d_ignoring`, `cast_sphere3d`, `ground_under3d`, `overlap_sphere3d_slice`,
//! `overlap_sphere3d`) over [`PhysicsPartition`] (`PHYS-1`..`PHYS-5`).

use glam::{Vec2, Vec3};
use mycelium_api::builtins::{Mover2d, Mover3d};
use mycelium_api::module::RayHit3d;
use mycelium_api::{GroundHit3d, OverlapHit3d, SphereCastHit3d, WorldPos3d};
use mycelium_schema::{ChunkCoord, LineageId};
use sgl_physics::{
    Collider, ColliderKind, ColliderSet, Contacts, MoverConfig, MoverOptions, MoverSettings,
    MoverState, Shape, Unanswered, World as PhysicsWorld, cast, distance, ground_under,
    move_and_slide, ray,
};

use crate::physics::{
    MAX_REGION_CHUNKS, PhysicsPartition, RegionChunkEntry, RegionPhysicsWorld,
    decode_terrain_material_id,
};

impl PhysicsPartition {
    pub(crate) fn assemble_region<'a>(
        &'a self,
        base_chunk: ChunkCoord,
        local_min: Vec3,
        local_max: Vec3,
        ignore_id: u64,
        sensors_only: bool,
    ) -> Result<RegionPhysicsWorld<'a>, Unanswered> {
        self.assemble_region_masked(
            base_chunk,
            local_min,
            local_max,
            ignore_id,
            sensors_only,
            u32::MAX,
        )
    }

    pub(crate) fn assemble_region_masked<'a>(
        &'a self,
        base_chunk: ChunkCoord,
        local_min: Vec3,
        local_max: Vec3,
        ignore_id: u64,
        sensors_only: bool,
        mask: u32,
    ) -> Result<RegionPhysicsWorld<'a>, Unanswered> {
        let mut region = RegionPhysicsWorld::new(ignore_id)
            .with_sensors_only(sensors_only)
            .with_mask(mask);
        let inv = 1.0 / self.chunk_size;
        let pad = Vec3::splat(self.max_overhang);
        let min_dc = ((local_min - pad) * inv).floor().as_ivec3();
        let max_dc = ((local_max + pad) * inv).floor().as_ivec3();
        let span = max_dc - min_dc + glam::IVec3::ONE;
        if span.x <= 0 || span.y <= 0 || span.z <= 0 {
            return Ok(region);
        }
        let total = (span.x as i64) * (span.y as i64) * (span.z as i64);
        if total > MAX_REGION_CHUNKS as i64 {
            return Err(Unanswered);
        }

        for dy in min_dc.y..=max_dc.y {
            for dz in min_dc.z..=max_dc.z {
                for dx in min_dc.x..=max_dc.x {
                    let c =
                        ChunkCoord::new(base_chunk.x + dx, base_chunk.y + dy, base_chunk.z + dz);
                    let static_data = self.static_chunks.get(&c).map(AsRef::as_ref);
                    let dynamic_bucket = self.dynamic_3d.get(&c);
                    let static_ecs_bucket = self.static_ecs_3d.get(&c);
                    if static_data.is_some()
                        || dynamic_bucket.is_some()
                        || static_ecs_bucket.is_some()
                    {
                        let offset = Vec3::new(dx as f32, dy as f32, dz as f32) * self.chunk_size;
                        if !region.push(RegionChunkEntry {
                            chunk: c,
                            static_data,
                            dynamic_bucket,
                            static_ecs_bucket,
                            offset,
                        }) {
                            return Err(Unanswered);
                        }
                    }
                }
            }
        }

        // Terrain HeightFields live on `chunk.y == 0` chunks even when heights extend into
        // `chunk.y != 0` (tall hills or deep valleys). Include `(cx, 0, cz)` columns whenever
        // `chunk.y == 0` fell outside `[min_dc.y, max_dc.y]` and the query's world-Y interval
        // overlaps that chunk's terrain height bounds.
        let min_world_cy = base_chunk.y + min_dc.y;
        let max_world_cy = base_chunk.y + max_dc.y;
        if min_world_cy > 0 || max_world_cy < 0 {
            let base_y = (base_chunk.y as f32) * self.chunk_size;
            let q_min_y = base_y + local_min.y - 2.0;
            let q_max_y = base_y + local_max.y + 2.0;
            let dy_zero = -base_chunk.y;
            for dz in min_dc.z..=max_dc.z {
                for dx in min_dc.x..=max_dc.x {
                    let c = ChunkCoord::new(base_chunk.x + dx, 0, base_chunk.z + dz);
                    let Some(s) = self.static_chunks.get(&c) else {
                        continue;
                    };
                    if s.terrain_field.is_none() || (s.terrain_layers & mask) == 0 {
                        continue;
                    }
                    let y_overlaps = s
                        .terrain_y_bounds
                        .is_none_or(|(tmin, tmax)| tmax >= q_min_y && tmin <= q_max_y);
                    if y_overlaps {
                        let offset =
                            Vec3::new(dx as f32, dy_zero as f32, dz as f32) * self.chunk_size;
                        if !region.push(RegionChunkEntry {
                            chunk: c,
                            static_data: Some(s),
                            dynamic_bucket: None,
                            static_ecs_bucket: None,
                            offset,
                        }) {
                            return Err(Unanswered);
                        }
                    }
                }
            }
        }

        Ok(region)
    }

    pub fn step_mover3d(
        &self,
        base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        let body = Shape::Capsule {
            half_axis: Vec3::Y * mover.half_height,
            radius: mover.radius,
        };
        let half = body.half_extents();
        let motion = mover.velocity * dt;
        let min = local_pos.min(local_pos + motion)
            - half
            - Vec3::splat(mover.snap_distance + mover.step_height + 1.0);
        let max = local_pos.max(local_pos + motion) + half + Vec3::splat(mover.step_height + 1.0);
        let region = self.assemble_region_masked(
            base_chunk,
            min,
            max,
            ignore_collider_id,
            false,
            mover.collision_mask,
        )?;

        let config = MoverConfig::new(MoverSettings {
            up: Vec3::Y,
            skin: mover.skin.max(1e-4),
            snap_distance: mover.snap_distance.max(0.0),
            normal_threshold: mover.normal_threshold.clamp(0.01, 0.99),
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height.max(0.0),
            ledge_drop: (mover.ledge_drop > 0.0).then_some(mover.ledge_drop),
            drop_through: mover.drop_through,
            mask: mover.collision_mask,
        };
        let floor = mover.grounded.then(|| sgl_physics::Floor {
            normal: mover.floor_normal,
            id: mover
                .floor_entity
                .get()
                .map_or(0, mycelium_schema::EntityId::raw),
        });
        let mut state = MoverState {
            position: local_pos,
            velocity: mover.velocity,
            floor,
        };
        *out_contacts = move_and_slide(&mut state, &body, dt, &region, &config, &options)?;
        Ok(state)
    }

    pub fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        let body = if mover.radius > 0.0 {
            Shape::Ball {
                radius: mover.radius,
            }
        } else {
            Shape::Box {
                half: mover.half_extents,
            }
        };
        let config = MoverConfig::new(MoverSettings {
            up: Vec2::Y,
            skin: mover.skin.max(1e-4),
            snap_distance: mover.snap_distance.max(0.0),
            normal_threshold: 0.7,
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height.max(0.0),
            ledge_drop: None,
            drop_through: false,
            mask: mover.collision_mask,
        };
        let mut state = MoverState {
            position: pos,
            velocity: mover.velocity,
            floor: None,
        };
        let filtered = Filtered2dWorld {
            set: &self.world_2d,
            ignore_id: ignore_collider_id,
        };
        *out_contacts = move_and_slide(&mut state, &body, dt, &filtered, &config, &options)?;
        Ok(state)
    }

    pub fn pick_ray3d(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        self.pick_ray3d_ignoring(origin, dir, max_dist, mask, 0)
    }

    pub fn pick_ray3d_ignoring(
        &self,
        mut origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<RayHit3d> {
        let dir = dir.normalize_or_zero();
        if dir == Vec3::ZERO || !max_dist.is_finite() || max_dist <= 0.0 || mask == 0 {
            return None;
        }
        origin.normalize(self.chunk_size);
        self.pick_ray_segment(origin, dir, max_dist, mask, ignore_collider_id, 0)
    }

    fn pick_ray_segment(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        dist: f32,
        mask: u32,
        ignore_id: u64,
        depth: u32,
    ) -> Option<RayHit3d> {
        let motion = dir * dist;
        let min = origin.local.min(origin.local + motion);
        let max = origin.local.max(origin.local + motion);

        let region =
            match self.assemble_region_masked(origin.chunk, min, max, ignore_id, false, mask) {
                Ok(r) => r,
                Err(Unanswered) => {
                    return self.subdivide_pick_ray(origin, dir, dist, mask, ignore_id, depth);
                }
            };

        let solid_hit = match ray(origin.local, motion, &region, mask) {
            Ok(h) => h,
            Err(Unanswered) => {
                return self.subdivide_pick_ray(origin, dir, dist, mask, ignore_id, depth);
            }
        };

        let mut best: Option<(f32, u64, Vec3)> = solid_hit.map(|h| (h.t, h.id, h.normal));

        if region.has_any_sensors()
            && let Ok(sensor_region) =
                self.assemble_region_masked(origin.chunk, min, max, ignore_id, true, mask)
        {
            // Zero-allocation sensor pick: first check sensors containing the ray origin, then
            // sweep sensor exteriors via `sgl_physics::ray` (with `sensors_only` treating them as solid).
            let point_shape = Shape::Box { half: Vec3::ZERO };
            let mut inside_id: Option<u64> = None;
            let _ = sensor_region.colliders_near(origin.local, origin.local, &mut |c| {
                if (c.layers & mask) != 0
                    && distance(&point_shape, origin.local, c).is_some_and(|s| s.distance <= 0.0)
                    && inside_id.is_none_or(|cur| c.id < cur)
                {
                    inside_id = Some(c.id);
                }
            });

            if let Some(sid) = inside_id {
                let replace = match best {
                    None => true,
                    Some((bt, bid, _)) => 0.0 < bt || (bt == 0.0 && sid < bid),
                };
                if replace {
                    best = Some((0.0, sid, -dir));
                }
            } else if let Ok(Some(sh)) = ray(origin.local, motion, &sensor_region, mask) {
                let replace = match best {
                    None => true,
                    Some((bt, bid, _)) => sh.t < bt || (sh.t == bt && sh.id < bid),
                };
                if replace {
                    best = Some((sh.t, sh.id, sh.normal));
                }
            }
        }

        best.map(|(t, id, normal)| {
            let hit_local = origin.local + motion * t;
            let (entity, lineage) = region.lookup_owner(id, hit_local, self.chunk_size);
            let point = WorldPos3d::from_chunk_and_local_normalized(
                origin.chunk,
                hit_local,
                self.chunk_size,
            );
            RayHit3d {
                entity,
                collider_id: id,
                distance: dist * t,
                point,
                normal,
                lineage,
            }
        })
    }

    fn subdivide_pick_ray(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        dist: f32,
        mask: u32,
        ignore_id: u64,
        depth: u32,
    ) -> Option<RayHit3d> {
        if depth >= 10 {
            return None;
        }
        let half = dist * 0.5;
        if let Some(hit) = self.pick_ray_segment(origin, dir, half, mask, ignore_id, depth + 1) {
            return Some(hit);
        }
        let mid = origin.add_offset(dir * half, self.chunk_size);
        self.pick_ray_segment(mid, dir, half, mask, ignore_id, depth + 1)
            .map(|mut h| {
                h.distance += half;
                h
            })
    }

    pub fn cast_sphere3d(
        &self,
        mut origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        if !radius.is_finite()
            || radius < 0.0
            || !max_dist.is_finite()
            || max_dist <= 0.0
            || mask == 0
        {
            return None;
        }
        let dir = dir.normalize_or_zero();
        if dir == Vec3::ZERO {
            return None;
        }
        origin.normalize(self.chunk_size);
        self.cast_sphere_segment(origin, radius, dir, max_dist, mask, ignore_collider_id, 0)
            .map(|mut hit| {
                hit.toi = (hit.distance / max_dist).clamp(0.0, 1.0);
                hit
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn cast_sphere_segment(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        dist: f32,
        mask: u32,
        ignore_id: u64,
        depth: u32,
    ) -> Option<SphereCastHit3d> {
        let motion = dir * dist;
        let pad = Vec3::splat(radius);
        let min = origin.local.min(origin.local + motion) - pad;
        let max = origin.local.max(origin.local + motion) + pad;

        let region =
            match self.assemble_region_masked(origin.chunk, min, max, ignore_id, false, mask) {
                Ok(r) => r,
                Err(Unanswered) => {
                    return self
                        .subdivide_cast_sphere(origin, radius, dir, dist, mask, ignore_id, depth);
                }
            };

        let body = if radius > 0.0 {
            Shape::Ball { radius }
        } else {
            Shape::Box { half: Vec3::ZERO }
        };

        let hit = match cast(&body, origin.local, motion, &region, mask) {
            Ok(Some(h)) => h,
            Ok(None) => return None,
            Err(Unanswered) => {
                return self
                    .subdivide_cast_sphere(origin, radius, dir, dist, mask, ignore_id, depth);
            }
        };

        let distance = dist * hit.t;
        let center_local = origin.local + motion * hit.t;
        let normal = hit.normal.normalize_or(-dir);
        let point_local = center_local - normal * radius;
        let (entity, lineage) = region.lookup_owner(hit.id, point_local, self.chunk_size);
        let center = WorldPos3d::from_chunk_and_local_normalized(
            origin.chunk,
            center_local,
            self.chunk_size,
        );
        let point =
            WorldPos3d::from_chunk_and_local_normalized(origin.chunk, point_local, self.chunk_size);
        Some(SphereCastHit3d {
            entity,
            collider_id: hit.id,
            toi: hit.t,
            distance,
            center,
            point,
            normal,
            lineage,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn subdivide_cast_sphere(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        dist: f32,
        mask: u32,
        ignore_id: u64,
        depth: u32,
    ) -> Option<SphereCastHit3d> {
        if depth >= 10 {
            return None;
        }
        let half = dist * 0.5;
        if let Some(hit) =
            self.cast_sphere_segment(origin, radius, dir, half, mask, ignore_id, depth + 1)
        {
            return Some(hit);
        }
        let mid = origin.add_offset(dir * half, self.chunk_size);
        self.cast_sphere_segment(mid, radius, dir, half, mask, ignore_id, depth + 1)
            .map(|mut h| {
                h.distance += half;
                h
            })
    }

    pub fn ground_under3d(
        &self,
        mut pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d> {
        if !radius.is_finite()
            || radius < 0.0
            || !max_drop.is_finite()
            || max_drop <= 0.0
            || mask == 0
        {
            return None;
        }
        pos.normalize(self.chunk_size);
        let max_height = radius.max(0.05);
        self.ground_under_segment(pos, radius, max_height, max_drop, mask, 0)
    }

    fn ground_under_segment(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_height: f32,
        max_drop: f32,
        mask: u32,
        depth: u32,
    ) -> Option<GroundHit3d> {
        let min = pos.local - Vec3::new(radius, max_drop, radius);
        let max = pos.local + Vec3::new(radius, max_height, radius);
        let region = match self.assemble_region_masked(pos.chunk, min, max, 0, false, mask) {
            Ok(r) => r,
            Err(Unanswered) => {
                return self.subdivide_ground_under(pos, radius, max_height, max_drop, mask, depth);
            }
        };
        let g = match ground_under(pos.local, max_height, max_drop, &region, mask) {
            Ok(Some(g)) => g,
            Ok(None) => return None,
            Err(Unanswered) => {
                return self.subdivide_ground_under(pos, radius, max_height, max_drop, mask, depth);
            }
        };
        let hit_local = Vec3::new(pos.local.x, g.height, pos.local.z);
        let (entity, lineage) = region.lookup_owner(g.id, hit_local, self.chunk_size);
        let hit_pos =
            WorldPos3d::from_chunk_and_local_normalized(pos.chunk, hit_local, self.chunk_size);
        Some(GroundHit3d {
            entity,
            distance: pos.local.y - g.height,
            point: hit_pos,
            normal: g.normal,
            collider_id: g.id,
            material_id: decode_terrain_material_id(g.id).unwrap_or(0),
            lineage,
        })
    }

    fn subdivide_ground_under(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_height: f32,
        max_drop: f32,
        mask: u32,
        depth: u32,
    ) -> Option<GroundHit3d> {
        if depth >= 8 {
            return None;
        }
        let half = max_drop * 0.5;
        if let Some(hit) = self.ground_under_segment(pos, radius, max_height, half, mask, depth + 1)
        {
            return Some(hit);
        }
        let lower = pos.add_offset(Vec3::new(0.0, -half, 0.0), self.chunk_size);
        self.ground_under_segment(lower, radius, 0.0, half, mask, depth + 1)
            .map(|mut h| {
                h.distance += half;
                h
            })
    }

    pub fn overlap_sphere3d_slice(
        &self,
        mut center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &mut [OverlapHit3d],
    ) -> usize {
        if !radius.is_finite() || radius < 0.0 || mask == 0 || out.is_empty() {
            return 0;
        }
        center.normalize(self.chunk_size);
        let ext = Vec3::splat(radius + 0.01);
        let inv = 1.0 / self.chunk_size;
        let pad = Vec3::splat(self.max_overhang);
        let min_dc = ((center.local - ext - pad) * inv).floor().as_ivec3();
        let max_dc = ((center.local + ext + pad) * inv).floor().as_ivec3();
        let sphere = Shape::Ball { radius };
        let mut count = 0usize;

        let mut record = |hit: OverlapHit3d| {
            let pos = out[..count].partition_point(|h| h.collider_id < hit.collider_id);
            if pos < count && out[pos].collider_id == hit.collider_id {
                return;
            }
            if count < out.len() {
                out.copy_within(pos..count, pos + 1);
                out[pos] = hit;
                count += 1;
            } else if pos < out.len() {
                out.copy_within(pos..(out.len() - 1), pos + 1);
                out[pos] = hit;
            }
        };

        for dy in min_dc.y..=max_dc.y {
            for dz in min_dc.z..=max_dc.z {
                for dx in min_dc.x..=max_dc.x {
                    let chunk = ChunkCoord::new(
                        center.chunk.x + dx,
                        center.chunk.y + dy,
                        center.chunk.z + dz,
                    );
                    let offset = Vec3::new(dx as f32, dy as f32, dz as f32) * self.chunk_size;
                    let local_center = center.local - offset;
                    let cmin = local_center - ext;
                    let cmax = local_center + ext;

                    if let Some(s) = self.static_chunks.get(&chunk) {
                        let _ = s.colliders_near_masked(cmin, cmax, mask, &mut |c| {
                            if (c.layers & mask) != 0
                                && c.id != 0
                                && distance(&sphere, local_center, c)
                                    .is_some_and(|sep| sep.distance <= 0.0)
                            {
                                let (entity, lineage) =
                                    s.owner_of(c.id).unwrap_or((None, LineageId::DYNAMIC));
                                record(OverlapHit3d {
                                    entity,
                                    collider_id: c.id,
                                    is_sensor: c.kind == ColliderKind::Sensor,
                                    lineage,
                                });
                            }
                        });
                    }

                    for bucket in [self.dynamic_3d.get(&chunk), self.static_ecs_3d.get(&chunk)]
                        .into_iter()
                        .flatten()
                    {
                        let mut visit_bucket = |c: &Collider<Vec3>| {
                            if (c.layers & mask) != 0
                                && c.id != 0
                                && distance(&sphere, local_center, c)
                                    .is_some_and(|sep| sep.distance <= 0.0)
                            {
                                let (entity, lineage) = bucket
                                    .owners
                                    .get(&c.id)
                                    .map_or((None, LineageId::DYNAMIC), |&(e, l)| (Some(e), l));
                                record(OverlapHit3d {
                                    entity,
                                    collider_id: c.id,
                                    is_sensor: c.kind == ColliderKind::Sensor,
                                    lineage,
                                });
                            }
                        };
                        let _ = bucket
                            .colliders
                            .colliders_near(cmin, cmax, &mut visit_bucket);
                        let _ = bucket.sensors.colliders_near(cmin, cmax, &mut visit_bucket);
                    }
                }
            }
        }

        // Also check `chunk.y == 0` terrain HeightField columns when the sphere sits in `chunk.y != 0`.
        let min_world_cy = center.chunk.y + min_dc.y;
        let max_world_cy = center.chunk.y + max_dc.y;
        if min_world_cy > 0 || max_world_cy < 0 {
            let base_y = (center.chunk.y as f32) * self.chunk_size;
            let q_min_y = base_y + center.local.y - ext.y - 2.0;
            let q_max_y = base_y + center.local.y + ext.y + 2.0;
            let dy_zero = -center.chunk.y;
            for dz in min_dc.z..=max_dc.z {
                for dx in min_dc.x..=max_dc.x {
                    let chunk = ChunkCoord::new(center.chunk.x + dx, 0, center.chunk.z + dz);
                    let Some(s) = self.static_chunks.get(&chunk) else {
                        continue;
                    };
                    if s.terrain_field.is_none() || (s.terrain_layers & mask) == 0 {
                        continue;
                    }
                    let y_overlaps = s
                        .terrain_y_bounds
                        .is_none_or(|(tmin, tmax)| tmax >= q_min_y && tmin <= q_max_y);
                    if !y_overlaps {
                        continue;
                    }
                    let offset = Vec3::new(dx as f32, dy_zero as f32, dz as f32) * self.chunk_size;
                    let local_center = center.local - offset;
                    let cmin = local_center - ext;
                    let cmax = local_center + ext;
                    let _ = s.colliders_near_masked(cmin, cmax, mask, &mut |c| {
                        if (c.layers & mask) != 0
                            && c.id != 0
                            && distance(&sphere, local_center, c)
                                .is_some_and(|sep| sep.distance <= 0.0)
                        {
                            let (entity, lineage) =
                                s.owner_of(c.id).unwrap_or((None, LineageId::DYNAMIC));
                            record(OverlapHit3d {
                                entity,
                                collider_id: c.id,
                                is_sensor: c.kind == ColliderKind::Sensor,
                                lineage,
                            });
                        }
                    });
                }
            }
        }

        count
    }

    pub fn overlap_sphere3d(
        &self,
        mut center: WorldPos3d,
        radius: f32,
        mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
        if !radius.is_finite() || radius < 0.0 || mask == 0 {
            return;
        }
        center.normalize(self.chunk_size);
        let ext = Vec3::splat(radius + 0.01);
        let inv = 1.0 / self.chunk_size;
        let pad = Vec3::splat(self.max_overhang);
        let min_dc = ((center.local - ext - pad) * inv).floor().as_ivec3();
        let max_dc = ((center.local + ext + pad) * inv).floor().as_ivec3();
        let sphere = Shape::Ball { radius };

        for dy in min_dc.y..=max_dc.y {
            for dz in min_dc.z..=max_dc.z {
                for dx in min_dc.x..=max_dc.x {
                    let chunk = ChunkCoord::new(
                        center.chunk.x + dx,
                        center.chunk.y + dy,
                        center.chunk.z + dz,
                    );
                    let offset = Vec3::new(dx as f32, dy as f32, dz as f32) * self.chunk_size;
                    let local_center = center.local - offset;
                    let cmin = local_center - ext;
                    let cmax = local_center + ext;

                    let mut visit_col = |c: &Collider<Vec3>| {
                        if (c.layers & mask) != 0
                            && c.id != 0
                            && distance(&sphere, local_center, c)
                                .is_some_and(|sep| sep.distance <= 0.0)
                        {
                            let pos = out_ids.partition_point(|&id| id < c.id);
                            if pos == out_ids.len() || out_ids[pos] != c.id {
                                out_ids.insert(pos, c.id);
                            }
                        }
                    };

                    if let Some(s) = self.static_chunks.get(&chunk) {
                        let _ = s.colliders_near_masked(cmin, cmax, mask, &mut visit_col);
                    }
                    for bucket in [self.dynamic_3d.get(&chunk), self.static_ecs_3d.get(&chunk)]
                        .into_iter()
                        .flatten()
                    {
                        let _ = bucket.colliders.colliders_near(cmin, cmax, &mut visit_col);
                        let _ = bucket.sensors.colliders_near(cmin, cmax, &mut visit_col);
                    }
                }
            }
        }
    }
}

struct Filtered2dWorld<'a> {
    set: &'a ColliderSet<Vec2>,
    ignore_id: u64,
}

impl PhysicsWorld<Vec2> for Filtered2dWorld<'_> {
    fn colliders_near(
        &self,
        min: Vec2,
        max: Vec2,
        visit: &mut dyn FnMut(&Collider<Vec2>),
    ) -> Result<(), Unanswered> {
        self.set.colliders_near(min, max, &mut |c| {
            if self.ignore_id == 0 || c.id != self.ignore_id {
                visit(c);
            }
        })
    }

    fn colliders_along(
        &self,
        min: Vec2,
        max: Vec2,
        motion: Vec2,
        visit: &mut dyn FnMut(&Collider<Vec2>),
    ) -> Result<(), Unanswered> {
        self.set.colliders_along(min, max, motion, &mut |c| {
            if self.ignore_id == 0 || c.id != self.ignore_id {
                visit(c);
            }
        })
    }
}
