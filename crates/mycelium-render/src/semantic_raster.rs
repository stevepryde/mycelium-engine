//! Geometric ray-cast buffers (`Depth`, `Normal`, `Segmentation`), occlusion checks, and PNG encoding (`REN-12`).

use glam::{Mat4, Vec3};
use image::ImageEncoder;
use image::codecs::png::PngEncoder;
use mycelium_api::{
    Component, Mesh3d, SpatialQueryBackend, WorldHost, WorldPos3d, WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId};

use crate::agent_camera::AgentCameraPose;
use crate::origin::normalize_quat_or_identity;

/// Encode a tight `width x height` `Rgba8` buffer into PNG bytes.
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA8 buffer len {} does not match {width}x{height} ({expected})",
            rgba.len()
        ));
    }
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .map_err(|err| format!("PNG encode failed: {err}"))?;
    Ok(out)
}

#[derive(Clone, Copy)]
pub(crate) struct MeshPrimitiveProxy {
    pub entity: EntityId,
    pub kind: u32,
    pub center: WorldPos3d,
    pub half_extents: Vec3,
    pub bounding_radius: f32,
    pub model_to_rel: Mat4,
    pub rel_to_model: Mat4,
}

pub(crate) fn gather_mesh_proxies(
    world: &World,
    origin_chunk: ChunkCoord,
    chunk_size: f32,
) -> Vec<MeshPrimitiveProxy> {
    let (Some(mesh_cid), Some(wt_cid)) = (
        world.component_id_by_slug(Mesh3d::SCHEMA.slug),
        world.component_id_by_slug(WorldTransform3d::SCHEMA.slug),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let required = [mesh_cid, wt_cid];
    world.for_each_read_pages(&required, &[], &mut |entities, cols| {
        let mesh_sz = Mesh3d::SCHEMA.size;
        let wt_sz = WorldTransform3d::SCHEMA.size;
        for (row, &entity) in entities.iter().enumerate() {
            let mesh = Mesh3d::read_component_bytes(&cols[0][row * mesh_sz..(row + 1) * mesh_sz]);
            let visible_flag = world
                .entities()
                .get(entity)
                .is_none_or(|s| s.flags.contains(EntityFlags::VISIBLE));
            if !mesh.visible || mesh.shadow_only || !visible_flag {
                continue;
            }
            let wt =
                WorldTransform3d::read_component_bytes(&cols[1][row * wt_sz..(row + 1) * wt_sz]);
            let half_extents = match mesh.primitive_kind {
                2 => Vec3::new(0.5, 1.0, 0.5),
                _ => Vec3::splat(0.5),
            };
            let rel_pos = wt.relative_to_chunk(origin_chunk, chunk_size);
            let rot = normalize_quat_or_identity(wt.rotation);
            let safe_scale = Vec3::new(
                if wt.scale.x.abs() > 1e-4 {
                    wt.scale.x
                } else {
                    1e-4
                },
                if wt.scale.y.abs() > 1e-4 {
                    wt.scale.y
                } else {
                    1e-4
                },
                if wt.scale.z.abs() > 1e-4 {
                    wt.scale.z
                } else {
                    1e-4
                },
            );
            let model_to_rel = Mat4::from_scale_rotation_translation(safe_scale, rot, rel_pos);
            let rel_to_model = model_to_rel.inverse();
            let bounding_radius = (half_extents * safe_scale.abs()).length();
            out.push(MeshPrimitiveProxy {
                entity,
                kind: mesh.primitive_kind,
                center: WorldPos3d::from_chunk_and_local_normalized(
                    wt.chunk,
                    wt.local_position,
                    chunk_size,
                ),
                half_extents,
                bounding_radius,
                model_to_rel,
                rel_to_model,
            });
        }
    });
    out
}

#[must_use]
pub fn entity_badge_color(raw: u64) -> [u8; 4] {
    let mut h = raw ^ 0x9E37_79B9_7F4A_7C15;
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    let r = 80 + ((h & 0x7F) as u8);
    let g = 80 + (((h >> 8) & 0x7F) as u8);
    let b = 80 + (((h >> 16) & 0x7F) as u8);
    [r, g, b, 255]
}

pub(crate) fn is_entity_occluded(
    target: &MeshPrimitiveProxy,
    target_idx: usize,
    proxies: &[MeshPrimitiveProxy],
    spatial: Option<&dyn SpatialQueryBackend>,
    eye_world: WorldPos3d,
    eye_rel: Vec3,
    chunk_size: f32,
) -> bool {
    let delta = eye_world.delta_to(target.center, chunk_size);
    let dist = delta.length();
    if dist <= 1e-4 {
        return false;
    }
    let dir = delta / dist;

    if let Some(sp) = spatial
        && let Some(hit) = sp.pick_ray3d(eye_world, dir, dist, u32::MAX)
    {
        if hit.entity == Some(target.entity) {
            return false;
        }
        if hit.entity.is_some() || hit.distance + target.bounding_radius + 0.05 < dist {
            return true;
        }
    }

    let cutoff = (dist - target.bounding_radius - 0.02).max(0.0);
    for (idx, other) in proxies.iter().enumerate() {
        if idx != target_idx
            && let Some((t, _)) = intersect_proxy(other, eye_rel, dir)
            && t > 0.0
            && t < cutoff
        {
            return true;
        }
    }
    false
}

/// Geometric ray-cast buffers `(depth, normal, segmentation)` in `Rgba8` (`REN-12`).
pub type GeometricBuffers = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);

type SpatialRaySample = Option<(f32, Vec3, Option<EntityId>)>;

/// Generate deterministic `Depth`, `Normal`, and `Segmentation` `Rgba8` buffers (`REN-12`).
#[allow(clippy::too_many_arguments)]
pub fn render_geometric_buffers(
    width: u32,
    height: u32,
    world: &World,
    spatial: Option<&dyn SpatialQueryBackend>,
    pose: &AgentCameraPose,
    chunk_size: f32,
    want_depth: bool,
    want_normal: bool,
    want_seg: bool,
) -> GeometricBuffers {
    if !want_depth && !want_normal && !want_seg {
        return (None, None, None);
    }
    let w = width.max(1);
    let h = height.max(1);
    let px_count = (w as usize) * (h as usize);
    let mut depth_buf = want_depth.then(|| vec![0_u8; px_count * 4]);
    let mut normal_buf = want_normal.then(|| vec![0_u8; px_count * 4]);
    let mut seg_buf = want_seg.then(|| vec![0_u8; px_count * 4]);
    for buf in [&mut depth_buf, &mut normal_buf, &mut seg_buf]
        .into_iter()
        .flatten()
    {
        for px in buf.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    let origin_chunk = pose.eye.chunk;
    let proxies = gather_mesh_proxies(world, origin_chunk, chunk_size);
    let max_dist = (pose.far - pose.near).max(1.0);
    let spatial_max_dist = max_dist.min(160.0);
    let spatial_stride: u32 = if px_count > 65_536 {
        4
    } else if px_count > 16_384 {
        2
    } else {
        1
    };
    let grid_w = w.div_ceil(spatial_stride);
    let grid_h = h.div_ceil(spatial_stride);
    let spatial_cache: Option<Vec<SpatialRaySample>> = spatial.map(|sp| {
        let mut cache = Vec::with_capacity((grid_w * grid_h) as usize);
        for gy in 0..grid_h {
            let sy = (gy * spatial_stride + spatial_stride / 2).min(h - 1);
            for gx in 0..grid_w {
                let sx = (gx * spatial_stride + spatial_stride / 2).min(w - 1);
                let (ray_origin, ray_dir) = pose.unproject_pixel_ray(sx, sy, w, h, chunk_size);
                let sample = sp
                    .pick_ray3d(ray_origin, ray_dir, spatial_max_dist, u32::MAX)
                    .filter(|hit| hit.distance > 0.0)
                    .map(|hit| (hit.distance, hit.normal.normalize_or(Vec3::Y), hit.entity));
                cache.push(sample);
            }
        }
        cache
    });

    for y in 0..h {
        let gy = y / spatial_stride;
        for x in 0..w {
            let (ray_origin, ray_dir) = pose.unproject_pixel_ray(x, y, w, h, chunk_size);
            let origin_rel = ray_origin.relative_to(origin_chunk, chunk_size);

            let mut best: Option<(f32, Vec3, Option<EntityId>)> = None;
            for proxy in &proxies {
                if let Some((t, n)) = intersect_proxy(proxy, origin_rel, ray_dir)
                    && t > 0.0
                    && t <= max_dist
                    && best.is_none_or(|(bt, _, _)| t < bt)
                {
                    best = Some((t, n, Some(proxy.entity)));
                }
            }

            if let Some(cache) = &spatial_cache
                && let Some((dist, normal, entity)) =
                    cache[((gy * grid_w) + (x / spatial_stride)) as usize]
                && best.is_none_or(|(bt, _, _)| dist < bt)
            {
                best = Some((dist, normal, entity));
            }

            if let Some((dist, normal, entity)) = best {
                let off = ((y * w + x) as usize) * 4;
                if let Some(buf) = &mut depth_buf {
                    let norm = (1.0 - (dist / 100.0).clamp(0.0, 0.96)).sqrt();
                    let v = (norm * 255.0).round().clamp(12.0, 255.0) as u8;
                    buf[off..off + 4].copy_from_slice(&[v, v, v, 255]);
                }
                if let Some(buf) = &mut normal_buf {
                    let enc = ((normal.normalize_or(Vec3::Y) * 0.5 + 0.5) * 255.0)
                        .round()
                        .clamp(Vec3::ZERO, Vec3::splat(255.0));
                    buf[off..off + 4].copy_from_slice(&[
                        enc.x as u8,
                        enc.y as u8,
                        enc.z as u8,
                        255,
                    ]);
                }
                if let Some(buf) = &mut seg_buf {
                    let c = match entity {
                        Some(eid) => entity_badge_color(eid.raw()),
                        None => [80, 90, 100, 255],
                    };
                    buf[off..off + 4].copy_from_slice(&c);
                }
            }
        }
    }

    (depth_buf, normal_buf, seg_buf)
}

pub(crate) fn intersect_proxy(
    proxy: &MeshPrimitiveProxy,
    origin_rel: Vec3,
    dir_rel: Vec3,
) -> Option<(f32, Vec3)> {
    let local_o = proxy.rel_to_model.transform_point3(origin_rel);
    let local_d = proxy.rel_to_model.transform_vector3(dir_rel);
    let (t, local_n) = match proxy.kind {
        1 => intersect_sphere(local_o, local_d, 0.5)?,
        _ => intersect_aabb(local_o, local_d, -proxy.half_extents, proxy.half_extents)?,
    };
    let world_n = proxy
        .rel_to_model
        .transpose()
        .transform_vector3(local_n)
        .normalize_or(Vec3::Y);
    Some((t, world_n))
}

fn intersect_aabb(o: Vec3, d: Vec3, min: Vec3, max: Vec3) -> Option<(f32, Vec3)> {
    let mut tmin = 0.0_f32;
    let mut tmax = f32::INFINITY;
    let mut hit_n = Vec3::Y;

    for axis in 0..3 {
        let dir = d[axis];
        if dir.abs() < 1e-8 {
            if o[axis] < min[axis] || o[axis] > max[axis] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / dir;
        let mut t1 = (min[axis] - o[axis]) * inv;
        let mut t2 = (max[axis] - o[axis]) * inv;
        let mut n = Vec3::ZERO;
        n[axis] = if dir >= 0.0 { -1.0 } else { 1.0 };
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
        }
        if t1 > tmin {
            tmin = t1;
            hit_n = n;
        }
        tmax = tmax.min(t2);
        if tmin > tmax {
            return None;
        }
    }
    (tmin > 0.0).then_some((tmin, hit_n))
}

fn intersect_sphere(o: Vec3, d: Vec3, r: f32) -> Option<(f32, Vec3)> {
    let a = d.length_squared();
    if a < 1e-12 {
        return None;
    }
    let b = o.dot(d);
    let c = o.length_squared() - r * r;
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    (t > 0.0).then(|| (t, (o + d * t).normalize_or(Vec3::Y)))
}
