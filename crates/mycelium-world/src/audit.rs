//! Deterministic spatial, NavMesh, and lighting/visual QA auditing (`AGT-8`).

use glam::{Mat3, Vec3};
use mycelium_api::builtins::{
    AuditPlacement3d, Collider3d, DirectionalLight3d, Environment3d, Mesh3d, PlacementMode3d,
    PointSpotLight3d, WorldTransform3d,
};
use mycelium_api::{Component, NavIslandSummary, WorldHost, WorldPos3d};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use sgl_physics::{ALL_LAYERS, ground_under};

use crate::physics::build_sgl_collider3d;
use crate::streamer::WorldManager;

const FLOATING_GAP_MIN_M: f32 = 0.02;
const FLOATING_GAP_MAX_M: f32 = 25.0;
const PENETRATION_MIN_M: f32 = 0.05;
const ZFIGHT_MAX_SEP_M: f32 = 0.002;
const ZFIGHT_MIN_AREA_M2: f32 = 0.01;

/// Spatial region queried by [`WorldManager::audit_region`] (`AGT-8`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AuditBounds {
    ChunkBox {
        min: ChunkCoord,
        max: ChunkCoord,
    },
    BoxVolume {
        center: WorldPos3d,
        half_extents: Vec3,
    },
    CylinderVolume {
        center: WorldPos3d,
        radius: f32,
        half_height: f32,
    },
    SphereVolume {
        center: WorldPos3d,
        radius: f32,
    },
}

impl AuditBounds {
    /// Returns `true` when `pos` lies inside (or on the boundary of) this volume.
    #[must_use]
    pub fn contains_pos(&self, mut pos: WorldPos3d, chunk_size: f32) -> bool {
        pos.normalize(chunk_size);
        match *self {
            Self::ChunkBox { min, max } => {
                (min.x.min(max.x)..=min.x.max(max.x)).contains(&pos.chunk.x)
                    && (min.y.min(max.y)..=min.y.max(max.y)).contains(&pos.chunk.y)
                    && (min.z.min(max.z)..=min.z.max(max.z)).contains(&pos.chunk.z)
            }
            Self::BoxVolume {
                center,
                half_extents,
            } => {
                let (d, h) = (center.delta_to(pos, chunk_size).abs(), half_extents.abs());
                d.x <= h.x && d.y <= h.y && d.z <= h.z
            }
            Self::CylinderVolume {
                center,
                radius,
                half_height,
            } => {
                let d = center.delta_to(pos, chunk_size);
                d.y.abs() <= half_height.abs() && (d.x * d.x + d.z * d.z) <= radius * radius
            }
            Self::SphereVolume { center, radius } => {
                center.delta_to(pos, chunk_size).length_squared() <= radius * radius
            }
        }
    }

    /// Inclusive `(min_chunk, max_chunk)` covering this volume.
    #[must_use]
    pub fn chunk_range(&self, chunk_size: f32) -> (ChunkCoord, ChunkCoord) {
        let range = |c: WorldPos3d, e: Vec3| {
            (
                c.add_offset(-e, chunk_size).chunk,
                c.add_offset(e, chunk_size).chunk,
            )
        };
        match *self {
            Self::ChunkBox { min, max } => (
                ChunkCoord::new(min.x.min(max.x), min.y.min(max.y), min.z.min(max.z)),
                ChunkCoord::new(min.x.max(max.x), min.y.max(max.y), min.z.max(max.z)),
            ),
            Self::BoxVolume {
                center,
                half_extents,
            } => range(center, half_extents.abs()),
            Self::CylinderVolume {
                center,
                radius,
                half_height,
            } => range(
                center,
                Vec3::new(radius.abs(), half_height.abs(), radius.abs()),
            ),
            Self::SphereVolume { center, radius } => range(center, Vec3::splat(radius.abs())),
        }
    }
}

/// Category of deterministic QA defect detected by [`WorldManager::audit_region`] (`AGT-8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AuditLintKind {
    FloatingProp,
    SolidPenetration,
    CoplanarZFighting,
    NavMeshDefect,
    LightingExposure,
}

/// Severity level of an [`AuditFinding`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AuditSeverity {
    Warning,
    Error,
}

/// One deterministic spatial, navigation, or lighting/visual defect reported by [`WorldManager::audit_region`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditFinding {
    pub kind: AuditLintKind,
    pub severity: AuditSeverity,
    pub entity: Option<u64>,
    pub secondary_entity: Option<u64>,
    pub chunk: ChunkCoord,
    pub local_pos: Vec3,
    pub lineage: LineageId,
    pub metric_metres: f32,
    pub message: String,
}

/// Optional GPU/image statistics passed in when `RenderBridge` is attached (`AGT-8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VisualHealthInput {
    pub mean_luminance: f32,
    pub dark_pixel_ratio: f32,
    pub clipped_pixel_ratio: f32,
    pub triangle_count: u64,
    pub draw_calls: u32,
    pub gpu_frame_ms: Option<f32>,
}

/// Aggregate result returned by [`WorldManager::audit_region`] (`AGT-8`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub passed: bool,
    pub entities_checked: usize,
    pub chunks_checked: usize,
    pub nav_islands: NavIslandSummary,
    pub findings: Vec<AuditFinding>,
}

#[derive(Clone, Copy)]
struct StaticItem {
    entity: EntityId,
    lineage: LineageId,
    visible: bool,
    scale_max: f32,
    scale_y: f32,
    pos: WorldPos3d,
    col: Option<Collider3d>,
    col_pos: WorldPos3d,
    col_half: Vec3,
    mesh_visible: bool,
    mesh_half: Vec3,
    placement: Option<AuditPlacement3d>,
}

impl WorldManager {
    /// Run deterministic spatial, NavMesh, and lighting/visual QA checks over `bounds` (`AGT-8`).
    #[must_use]
    pub fn audit_region(
        &self,
        world: &World,
        bounds: &AuditBounds,
        visual: Option<&VisualHealthInput>,
    ) -> AuditReport {
        let (min_c, max_c) = bounds.chunk_range(self.chunk_size);
        let chunks_checked = self
            .resident_chunks()
            .into_iter()
            .chain(self.physics.static_chunks.keys().copied())
            .chain(self.nav.tiles.keys().map(|&(_, c)| c))
            .filter(|c| {
                (min_c.x..=max_c.x).contains(&c.x)
                    && (min_c.y..=max_c.y).contains(&c.y)
                    && (min_c.z..=max_c.z).contains(&c.z)
            })
            .collect::<FxHashSet<_>>()
            .len();

        let items = collect_static_items(world, bounds, self.chunk_size);
        let mut findings = Vec::new();
        check_floating_props(self, &items, &mut findings);
        check_pair_defects(&items, self.chunk_size, &mut findings);

        let nav_islands = self.connected_islands(0, min_c, max_c);
        if nav_islands.island_count > 1 || nav_islands.disconnected_polygons > 0 {
            let msg = format!(
                "NavMesh has {} islands ({} disconnected polys)",
                nav_islands.island_count, nav_islands.disconnected_polygons
            );
            let poly = nav_islands.disconnected_polygons as f32;
            push_f(
                &mut findings,
                AuditLintKind::NavMeshDefect,
                None,
                WorldPos3d::new(min_c, Vec3::ZERO),
                poly,
                msg,
            );
        }
        check_lighting(world, bounds, self.chunk_size, visual, min_c, &mut findings);

        AuditReport {
            passed: findings.is_empty(),
            entities_checked: items.len(),
            chunks_checked,
            nav_islands,
            findings,
        }
    }
}

fn push_f(
    out: &mut Vec<AuditFinding>,
    kind: AuditLintKind,
    pair: Option<(&StaticItem, Option<EntityId>)>,
    pos: WorldPos3d,
    metric_metres: f32,
    message: String,
) {
    let severity = if matches!(
        kind,
        AuditLintKind::FloatingProp | AuditLintKind::CoplanarZFighting
    ) {
        AuditSeverity::Warning
    } else {
        AuditSeverity::Error
    };
    out.push(AuditFinding {
        kind,
        severity,
        entity: pair.map(|(a, _)| a.entity.raw()),
        secondary_entity: pair.and_then(|(_, b)| b).map(EntityId::raw),
        chunk: pos.chunk,
        local_pos: pos.local,
        lineage: pair.map_or(LineageId::DYNAMIC, |(a, _)| a.lineage),
        metric_metres,
        message,
    });
}

fn for_each_flag<C: Component>(
    world: &World,
    flag: EntityFlags,
    mut visit: impl FnMut(EntityId, C) -> bool,
) {
    let Some(cid) = world.components().id_by_slug(C::SCHEMA.slug) else {
        return;
    };
    let (sz, entities, mut stop) = (core::mem::size_of::<C>(), world.entities(), false);
    WorldHost::for_each_read_pages(world, &[cid], &[], &mut |ids, cols| {
        if stop {
            return;
        }
        for (i, &eid) in ids.iter().enumerate() {
            if entities.get(eid).is_some_and(|s| s.flags.contains(flag))
                && visit(eid, C::read_component_bytes(&cols[0][i * sz..(i + 1) * sz]))
            {
                stop = true;
                break;
            }
        }
    });
}

fn collect_static_items(world: &World, bounds: &AuditBounds, cs: f32) -> Vec<StaticItem> {
    let mut out = Vec::new();
    let entities = world.entities();
    for_each_flag::<WorldTransform3d>(world, EntityFlags::STATIC, |entity, mut wt| {
        if entity.is_local() {
            return false;
        }
        let slot = entities.get(entity).expect("live entity");
        if slot.flags.contains(EntityFlags::LOCAL_ONLY) {
            return false;
        }
        wt.normalize(cs);
        let pos = WorldPos3d::new(wt.chunk, wt.local_position);
        let col = world.get_component::<Collider3d>(entity);
        let mesh = world.get_component::<Mesh3d>(entity);
        let placement = world.get_component::<AuditPlacement3d>(entity);
        if !bounds.contains_pos(pos, cs) || (col.is_none() && mesh.is_none()) {
            return false;
        }
        let (half, rot) = (0.5 * wt.scale.abs(), Mat3::from_quat(wt.rotation));
        let mesh_half =
            rot.x_axis.abs() * half.x + rot.y_axis.abs() * half.y + rot.z_axis.abs() * half.z;
        let (col_pos, col_half) = col.map_or((pos, mesh_half), |c| {
            let sgl = build_sgl_collider3d(entity.raw(), &wt, &c);
            let cp = WorldPos3d::from_chunk_and_local_normalized(wt.chunk, sgl.position, cs);
            (cp, sgl.shape.half_extents())
        });
        out.push(StaticItem {
            entity,
            lineage: slot.lineage,
            visible: slot.flags.contains(EntityFlags::VISIBLE),
            scale_max: wt.scale.abs().max_element(),
            scale_y: wt.scale.y.abs(),
            pos,
            col,
            col_pos,
            col_half,
            mesh_visible: mesh.is_some_and(|m| m.visible),
            mesh_half,
            placement,
        });
        false
    });
    out.sort_unstable_by_key(|e| e.entity.raw());
    out
}

fn check_floating_props(mgr: &WorldManager, items: &[StaticItem], out: &mut Vec<AuditFinding>) {
    let cs = mgr.chunk_size;
    for item in items {
        if let Some(pl) = item.placement
            && matches!(
                PlacementMode3d::from_u32(pl.mode),
                PlacementMode3d::Mounted | PlacementMode3d::Floating
            )
        {
            continue;
        }
        let has_col = item.col.is_some_and(|c| c.active);
        if !has_col && !(item.visible && item.mesh_visible) {
            continue;
        }
        let (cpos, bottom_y) = if has_col {
            (item.col_pos, item.col_pos.local.y - item.col_half.y)
        } else if let Some(pl) = item.placement
            && pl.use_local_min_y
        {
            (item.pos, item.pos.local.y + pl.local_min_y * item.scale_y)
        } else {
            (item.pos, item.pos.local.y - item.mesh_half.y)
        };
        let probe = WorldPos3d::from_chunk_and_local_normalized(
            cpos.chunk,
            Vec3::new(cpos.local.x, bottom_y, cpos.local.z),
            cs,
        );
        let max_h = 0.05;
        let mut best_y: Option<f32> = None;

        if let Ok(reg) = mgr.physics.assemble_region(
            probe.chunk,
            probe.local - Vec3::new(0.05, FLOATING_GAP_MAX_M, 0.05),
            probe.local + Vec3::new(0.05, max_h, 0.05),
            item.entity.raw(),
            false,
        ) && let Ok(Some(g)) =
            ground_under(probe.local, max_h, FLOATING_GAP_MAX_M, &reg, ALL_LAYERS)
        {
            best_y = Some(g.height + ((probe.chunk.y - cpos.chunk.y) as f32) * cs);
        }

        for other in items {
            if other.entity == item.entity || !other.col.is_some_and(|c| c.active && !c.is_sensor) {
                continue;
            }
            let d = cpos.delta_to(other.col_pos, cs);
            if d.x.abs() <= other.col_half.x && d.z.abs() <= other.col_half.z {
                let top_y = other.col_pos.local.y
                    + ((other.col_pos.chunk.y - cpos.chunk.y) as f32) * cs
                    + other.col_half.y;
                if top_y <= bottom_y + max_h && top_y >= bottom_y - FLOATING_GAP_MAX_M {
                    best_y = Some(best_y.map_or(top_y, |cur| cur.max(top_y)));
                }
            }
        }

        if let Some(gap) = best_y
            .map(|sy| bottom_y - sy)
            .filter(|&g| g > FLOATING_GAP_MIN_M && g <= FLOATING_GAP_MAX_M)
        {
            let msg = format!("Prop {:?} floats {:.3} m above surface", item.entity, gap);
            push_f(
                out,
                AuditLintKind::FloatingProp,
                Some((item, None)),
                item.pos,
                gap,
                msg,
            );
        }
    }
}

fn check_pair_defects(items: &[StaticItem], cs: f32, out: &mut Vec<AuditFinding>) {
    for (i, a) in items.iter().enumerate() {
        let solid_a = a.col.filter(|c| c.active && !c.is_sensor);
        let vis_a = a.visible && a.mesh_visible;
        for b in &items[(i + 1)..] {
            let mut pen = 0.0;
            let skip_pen = a.placement.is_some_and(|p| p.skip_penetration)
                || b.placement.is_some_and(|p| p.skip_penetration);
            if !skip_pen
                && let (Some(ca), Some(cb)) = (solid_a, b.col.filter(|c| c.active && !c.is_sensor))
            {
                pen = collider_pen(a, ca, b, cb, cs);
                if pen > PENETRATION_MIN_M {
                    let m = format!(
                        "Colliders {:?} & {:?} overlap {pen:.3} m",
                        a.entity, b.entity
                    );
                    push_f(
                        out,
                        AuditLintKind::SolidPenetration,
                        Some((a, Some(b.entity))),
                        a.col_pos,
                        pen,
                        m,
                    );
                }
            }
            if vis_a && b.visible && b.mesh_visible {
                let delta = a.pos.delta_to(b.pos, cs);
                let identical = (a.mesh_half - b.mesh_half).abs().max_element() < 0.002
                    && delta.abs().max_element() < 0.01;
                if !identical && pen > PENETRATION_MIN_M {
                    continue;
                }
                let overlap = (a.mesh_half + b.mesh_half) - delta.abs();
                let mut best_sep: Option<f32> = None;
                for (u, v, ax) in [(1, 2, 0), (0, 2, 1), (0, 1, 2)] {
                    if overlap[u].max(0.0) * overlap[v].max(0.0) <= ZFIGHT_MIN_AREA_M2 {
                        continue;
                    }
                    let sep = ((delta[ax] + b.mesh_half[ax]) - a.mesh_half[ax])
                        .abs()
                        .min(((delta[ax] - b.mesh_half[ax]) + a.mesh_half[ax]).abs());
                    if sep < ZFIGHT_MAX_SEP_M && best_sep.is_none_or(|cur| sep < cur) {
                        best_sep = Some(sep);
                    }
                }
                if let Some(sep) = best_sep {
                    let m = format!("Meshes {:?} & {:?} coplanar {sep:.4} m", a.entity, b.entity);
                    push_f(
                        out,
                        AuditLintKind::CoplanarZFighting,
                        Some((a, Some(b.entity))),
                        a.pos,
                        sep,
                        m,
                    );
                }
            }
        }
    }
}

fn check_lighting(
    world: &World,
    bounds: &AuditBounds,
    cs: f32,
    visual: Option<&VisualHealthInput>,
    chunk: ChunkCoord,
    out: &mut Vec<AuditFinding>,
) {
    let mut env_comp = None;
    for_each_flag::<Environment3d>(world, EntityFlags::ENABLED, |_, e| {
        env_comp = Some(e);
        true
    });
    let env = if world
        .tuners()
        .get_by_slug(Environment3d::SCHEMA.slug)
        .is_some()
    {
        world.get_tuner::<Environment3d>()
    } else {
        env_comp.unwrap_or_default()
    };

    let mut has_light = false;
    for_each_flag::<DirectionalLight3d>(world, EntityFlags::ENABLED, |_, dl| {
        has_light = dl.visible && dl.illuminance > 0.0 && dl.color.max_element() > 0.0;
        has_light
    });
    if !has_light {
        for_each_flag::<PointSpotLight3d>(world, EntityFlags::ENABLED, |eid, pl| {
            has_light = pl.visible
                && pl.intensity > 0.0
                && pl.range > 0.0
                && pl.color.max_element() > 0.0
                && world
                    .get_component::<WorldTransform3d>(eid)
                    .is_none_or(|mut wt| {
                        wt.normalize(cs);
                        bounds.contains_pos(WorldPos3d::new(wt.chunk, wt.local_position), cs)
                    });
            has_light
        });
    }

    let checks = [
        (
            !has_light && env.hemisphere_intensity < 0.01,
            env.hemisphere_intensity,
            "Unlit ambient",
        ),
        (
            !(-8.0..=8.0).contains(&env.exposure_stops),
            env.exposure_stops,
            "Extreme exposure stops",
        ),
        (
            visual.is_some_and(|v| v.dark_pixel_ratio > 0.92),
            visual.map_or(0.0, |v| v.dark_pixel_ratio),
            "Pitch-black frame",
        ),
        (
            visual.is_some_and(|v| v.clipped_pixel_ratio > 0.35),
            visual.map_or(0.0, |v| v.clipped_pixel_ratio),
            "Exposure blowout",
        ),
    ];
    let p = WorldPos3d::new(chunk, Vec3::ZERO);
    for (cond, m, tag) in checks {
        if cond {
            push_f(
                out,
                AuditLintKind::LightingExposure,
                None,
                p,
                m,
                format!("{tag}: {m:.3}"),
            );
        }
    }
}

fn collider_pen(a: &StaticItem, ca: Collider3d, b: &StaticItem, cb: Collider3d, cs: f32) -> f32 {
    let delta = a.col_pos.delta_to(b.col_pos, cs);
    let (ra, rb) = (ca.radius * a.scale_max, cb.radius * b.scale_max);
    let sb = |rel: Vec3, r: f32, half: Vec3| {
        let d2 = (rel - rel.clamp(-half, half)).length_squared();
        if d2 > 0.0 {
            r - d2.sqrt()
        } else {
            r + (half - rel.abs()).min_element()
        }
    };
    match (ca.shape_kind, cb.shape_kind) {
        (1, 1) => ra + rb - delta.length(),
        (1, _) => sb(-delta, ra, b.col_half),
        (_, 1) => sb(delta, rb, a.col_half),
        _ => {
            let ov = (a.col_half + b.col_half) - delta.abs();
            if ov.min_element() > 0.0 {
                ov.min_element()
            } else {
                0.0
            }
        }
    }
}
