//! Zero-allocation stack queries (`step_mover3d`, `step_mover2d`, `pick_ray3d`,
//! `ground_under3d`, `overlap_sphere3d`) over [`PhysicsPartition`] (`PHYS-1`..`PHYS-5`).

use glam::{Vec2, Vec3};
use mycelium_api::builtins::{Mover2d, Mover3d};
use mycelium_api::module::RayHit3d;
use mycelium_api::{GroundHit3d, WorldPos3d};
use mycelium_schema::ChunkCoord;
use sgl_physics::{
    Collider, ColliderSet, Contacts, MoverConfig, MoverOptions, MoverSettings, MoverState, Shape,
    Unanswered, World as PhysicsWorld, distance, ground_under, move_and_slide, ray, ray_spans,
};

use crate::physics::{MAX_REGION_CHUNKS, PhysicsPartition, RegionChunkEntry, RegionPhysicsWorld};

impl PhysicsPartition {
    pub(crate) fn assemble_region<'a>(
        &'a self,
        base_chunk: ChunkCoord,
        local_min: Vec3,
        local_max: Vec3,
        ignore_id: u64,
        sensors_only: bool,
    ) -> Result<RegionPhysicsWorld<'a>, Unanswered> {
        let mut region = RegionPhysicsWorld::new(ignore_id).with_sensors_only(sensors_only);
        let inv = 1.0 / self.chunk_size;
        let min_dc = (local_min * inv).floor().as_ivec3() - glam::IVec3::ONE;
        let max_dc = (local_max * inv).floor().as_ivec3() + glam::IVec3::ONE;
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
                    let static_data = self.static_chunks.get(&c);
                    let dynamic_bucket = self.dynamic_3d.get(&c);
                    let static_ecs = self.static_ecs_3d.get(&c);
                    let offset = Vec3::new(dx as f32, dy as f32, dz as f32) * self.chunk_size;
                    if static_data.is_some() || dynamic_bucket.is_some() {
                        region.push(RegionChunkEntry {
                            chunk: c,
                            static_data,
                            dynamic_bucket,
                            offset,
                        });
                    }
                    if let Some(sec) = static_ecs {
                        region.push(RegionChunkEntry {
                            chunk: c,
                            static_data: None,
                            dynamic_bucket: Some(sec),
                            offset,
                        });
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
        let region = self.assemble_region(base_chunk, min, max, ignore_collider_id, false)?;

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
        mut origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        let dir = dir.normalize_or_zero();
        if dir == Vec3::ZERO || !max_dist.is_finite() || max_dist <= 0.0 {
            return None;
        }
        origin.normalize(self.chunk_size);
        self.pick_ray_segment(origin, dir, max_dist, mask, 0)
    }

    fn pick_ray_segment(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        dist: f32,
        mask: u32,
        depth: u32,
    ) -> Option<RayHit3d> {
        let motion = dir * dist;
        let min = origin.local.min(origin.local + motion);
        let max = origin.local.max(origin.local + motion);

        let region = match self.assemble_region(origin.chunk, min, max, 0, false) {
            Ok(r) => r,
            Err(Unanswered) => return self.subdivide_pick_ray(origin, dir, dist, mask, depth),
        };

        let solid_hit = match ray(origin.local, motion, &region, mask) {
            Ok(h) => h,
            Err(Unanswered) => return self.subdivide_pick_ray(origin, dir, dist, mask, depth),
        };

        let mut best: Option<(f32, u64, Vec3)> = solid_hit.map(|h| (h.t, h.id, h.normal));

        if region.has_any_sensors()
            && let Ok(sensor_region) = self.assemble_region(origin.chunk, min, max, 0, true)
            && let Ok(spans) = ray_spans(origin.local, motion, &sensor_region, mask)
            && let Some(first) = spans.first()
        {
            let normal = first.enter_normal.unwrap_or(-dir);
            let replace = match best {
                None => true,
                Some((bt, bid, _)) => first.enter < bt || (first.enter == bt && first.id < bid),
            };
            if replace {
                best = Some((first.enter, first.id, normal));
            }
        }

        best.map(|(t, id, normal)| {
            let hit_local = origin.local + motion * t;
            let (entity, lineage) = region.lookup_owner(id, hit_local, self.chunk_size);
            let mut hit_world = WorldPos3d::new(origin.chunk, hit_local);
            hit_world.normalize(self.chunk_size);
            let point = hit_world.relative_to(ChunkCoord::ZERO, self.chunk_size);
            RayHit3d {
                entity,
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
        depth: u32,
    ) -> Option<RayHit3d> {
        if depth >= 10 {
            return None;
        }
        let half = dist * 0.5;
        if let Some(hit) = self.pick_ray_segment(origin, dir, half, mask, depth + 1) {
            return Some(hit);
        }
        let mid = origin.add_offset(dir * half, self.chunk_size);
        self.pick_ray_segment(mid, dir, half, mask, depth + 1)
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
        pos.normalize(self.chunk_size);
        let max_height = radius.max(0.05);
        let min = pos.local - Vec3::new(radius, max_drop, radius);
        let max = pos.local + Vec3::new(radius, max_height, radius);
        let region = self.assemble_region(pos.chunk, min, max, 0, false).ok()?;
        let g = ground_under(pos.local, max_height, max_drop, &region, mask).ok()??;
        let hit_local = Vec3::new(pos.local.x, g.height, pos.local.z);
        let (_entity, lineage) = region.lookup_owner(g.id, hit_local, self.chunk_size);
        let hit_pos =
            WorldPos3d::from_chunk_and_local_normalized(pos.chunk, hit_local, self.chunk_size);
        Some(GroundHit3d {
            distance: pos.local.y - g.height,
            point: hit_pos,
            normal: g.normal,
            collider_id: g.id,
            lineage,
        })
    }

    pub fn overlap_sphere3d(
        &self,
        mut center: WorldPos3d,
        radius: f32,
        mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
        if !radius.is_finite() || radius < 0.0 {
            return;
        }
        center.normalize(self.chunk_size);
        let ext = Vec3::splat(radius + 0.01);
        let Ok(region) = self.assemble_region(
            center.chunk,
            center.local - ext,
            center.local + ext,
            0,
            false,
        ) else {
            return;
        };
        let sphere = Shape::Ball { radius };
        let _ = region.colliders_near(center.local - ext, center.local + ext, &mut |c| {
            if (c.layers & mask) == 0 {
                return;
            }
            if let Some(sep) = distance(&sphere, center.local, c)
                && sep.distance <= 0.0
                && !out_ids.contains(&c.id)
            {
                out_ids.push(c.id);
            }
        });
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
