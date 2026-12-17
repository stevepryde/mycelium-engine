//! Deterministic 3-layer chunk evaluator (`ProcGen ⊕ .region.ron Stamps`) producing
//! `ChunkVisualMesh`, `sgl_physics::HeightField`, `TriangleSet`, scatter, and stamped prefabs
//! (`PG-1`..`PG-3`, `WORLD-5`).

use std::sync::Arc;

use glam::{Quat, Vec2, Vec3};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, ChunkVisualMesh, ProcGenDescriptor, ProcMeshData,
    ScatterPlacement, TerrainSample, WorldPos3d,
};
use mycelium_schema::{ChunkCoord, LineageId, fnv1a_64};
use sgl_core::{SplitMix64, derive_stream_seed};
use sgl_physics::{Collider, HeightField, MAX_HEIGHT_SAMPLES, MAX_TRIANGLES, TriangleSet};

use crate::lineage::{LineageTable, OriginKind};
use crate::procgen_mesh::apply_terrain_stamp;
use crate::region::{RegionRegistry, StampOp};

pub use crate::procgen_mesh::{ensure_mikktspace_tangents, triangulate_height_grid};

/// Default terrain sample resolution per chunk axis when a region stamp creates terrain on an empty chunk.
pub const DEFAULT_TERRAIN_GRID_RES: u32 = 17;

/// Seeded scatter placement tagged with its resolved [`LineageId`] (`PG-1`, `WORLD-5`).
#[derive(Clone, Debug, PartialEq)]
pub struct EvaluatedScatter {
    pub tag: String,
    pub prefab_or_asset: String,
    pub local_position: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub instance_seed: u64,
    pub lineage: LineageId,
}

/// Prefab instantiation request emitted by a `.region.ron` `SpawnPrefab` stamp (`PG-2`, `WORLD-5`).
#[derive(Clone, Debug, PartialEq)]
pub struct StampedPrefabRequest {
    pub prefab: String,
    pub local_position: Vec3,
    pub rotation: Quat,
    pub lineage: LineageId,
    pub origin: OriginKind,
}

/// Complete deterministic output of evaluating one chunk (`PG-1`..`PG-3`).
#[derive(Clone, Debug)]
pub struct EvaluatedChunk {
    pub chunk: ChunkCoord,
    pub generation: u64,
    pub terrain_resolution: u32,
    pub terrain_heights: Vec<f32>,
    pub terrain_materials: Vec<u16>,
    pub terrain_lineage: LineageId,
    pub mesh_lineage: LineageId,
    pub visual_meshes: Vec<ChunkVisualMesh>,
    pub terrain_field: Option<Arc<HeightField>>,
    pub terrain_y_bounds: Option<(f32, f32)>,
    pub static_mesh: Option<Arc<TriangleSet>>,
    pub nav_bake_mesh: Option<Arc<TriangleSet>>,
    pub nav_walkable_mesh: Option<Arc<TriangleSet>>,
    pub has_custom_nav_mesh: bool,
    pub static_mesh_bounds: Option<(Vec3, Vec3)>,
    pub static_colliders: Vec<(Collider<Vec3>, LineageId, bool)>,
    pub scatter: Vec<EvaluatedScatter>,
    pub prefab_spawns: Vec<StampedPrefabRequest>,
}

/// Compute the collision-free bijection `(a, b)` chunk seed components for [`derive_stream_seed`].
#[inline]
#[must_use]
pub const fn chunk_seed_components(chunk: ChunkCoord) -> (u32, u64) {
    let a = chunk.x as u32;
    let b = (((chunk.y as u32) as u64) << 32) | ((chunk.z as u32) as u64);
    (a, b)
}

/// Derive the canonical deterministic seed for `(world_seed, stage_slug, chunk)` (`PG-1`).
#[inline]
#[must_use]
pub fn derive_chunk_stage_seed(world_seed: u64, stage_slug: &str, chunk: ChunkCoord) -> u64 {
    let (a, b) = chunk_seed_components(chunk);
    derive_stream_seed(world_seed, fnv1a_64(stage_slug.as_bytes()), a, b)
}

/// Deterministically evaluate Layer 0 (`ProcGenDescriptor` stages) and Layer 1 (`.region.ron` stamps)
/// for a single chunk (`PG-1`..`PG-3`).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_chunk(
    world_seed: u64,
    chunk: ChunkCoord,
    chunk_size: f32,
    generation: u64,
    stages: &[ProcGenDescriptor],
    regions: &RegionRegistry,
    lineage: &mut LineageTable,
) -> EvaluatedChunk {
    let mut ordered_stages: Vec<ProcGenDescriptor> = stages.to_vec();
    ordered_stages.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.slug.cmp(b.slug)));

    let mut terrain_res: u32 = 0;
    let mut terrain_samples: Vec<TerrainSample> = Vec::new();
    let mut terrain_stage_slug = String::from("terrain");
    let mut scatter_items: Vec<(ScatterPlacement, LineageId)> = Vec::new();
    let mut proc_meshes: Vec<(ProcMeshData, LineageId, bool)> = Vec::new();
    let mut static_colliders = Vec::new();

    // Layer 0: Base Procedural Generators (`PG-1`).
    for stage in &ordered_stages {
        let seed = derive_chunk_stage_seed(world_seed, stage.slug, chunk);
        let mut ctx = ChunkGenCtx {
            world_seed,
            chunk,
            chunk_size,
            rng: SplitMix64::new(seed),
        };
        let mut out = ChunkGenOutput::default();
        (stage.generate)(&mut ctx, &mut out);

        ingest_stage_output(
            stage.slug,
            chunk,
            &out,
            lineage,
            &mut terrain_res,
            &mut terrain_samples,
            &mut terrain_stage_slug,
            &mut scatter_items,
            &mut proc_meshes,
            &mut static_colliders,
        );
    }

    // Layer 1: Spatial Region Modifiers & Stamps (`PG-2`).
    let overlapping = regions.stamps_for_chunk(chunk);
    let mut prefab_spawns = Vec::new();
    let mut terrain_lineage = lineage.register(OriginKind::ProcGen {
        stage_slug: terrain_stage_slug.clone(),
        chunk,
        rule_tag: "terrain".to_string(),
        instance_seed: derive_chunk_stage_seed(world_seed, &terrain_stage_slug, chunk),
    });

    for (region, stamp) in &overlapping {
        match &stamp.op {
            StampOp::RunGenerator {
                generator_slug,
                seed_offset,
            } => {
                if let Some(stage) = ordered_stages.iter().find(|s| s.slug == generator_slug) {
                    let base_seed = derive_chunk_stage_seed(world_seed, stage.slug, chunk);
                    let mut ctx = ChunkGenCtx {
                        world_seed,
                        chunk,
                        chunk_size,
                        rng: SplitMix64::new(base_seed ^ *seed_offset),
                    };
                    let mut out = ChunkGenOutput::default();
                    (stage.generate)(&mut ctx, &mut out);
                    ingest_stage_output(
                        stage.slug,
                        chunk,
                        &out,
                        lineage,
                        &mut terrain_res,
                        &mut terrain_samples,
                        &mut terrain_stage_slug,
                        &mut scatter_items,
                        &mut proc_meshes,
                        &mut static_colliders,
                    );
                }
            }
            StampOp::SpawnPrefab {
                prefab,
                local_offset,
                rotation,
            } => {
                let anchor_world = stamp.shape.anchor_point() + *local_offset;
                let owner = WorldPos3d::from_chunk_and_local_normalized(
                    ChunkCoord::ZERO,
                    anchor_world,
                    chunk_size,
                );
                if owner.chunk == chunk {
                    let origin = OriginKind::RegionStamp {
                        file: region.file.clone(),
                        region_slug: region.def.slug.clone(),
                        stamp_key: stamp.key.clone(),
                        target: prefab.clone(),
                    };
                    let lin = lineage.register(origin.clone());
                    prefab_spawns.push(StampedPrefabRequest {
                        prefab: prefab.clone(),
                        local_position: owner.local,
                        rotation: *rotation,
                        lineage: lin,
                        origin,
                    });
                }
            }
            StampOp::ClearScatter { tags } => {
                let chunk_origin = chunk.to_ivec3().as_vec3() * chunk_size;
                scatter_items.retain(|(item, _)| {
                    let wp = chunk_origin + item.local_position;
                    let inside = stamp.shape.signed_distance_xz(Vec2::new(wp.x, wp.z)) <= 0.0;
                    if !inside {
                        return true;
                    }
                    !(tags.is_empty() || tags.iter().any(|t| t == item.tag))
                });
            }
            StampOp::OverrideDensity { tag, multiplier } => {
                let chunk_origin = chunk.to_ivec3().as_vec3() * chunk_size;
                let mult = multiplier.clamp(0.0, 1.0);
                scatter_items.retain(|(item, _)| {
                    if item.tag != tag {
                        return true;
                    }
                    let wp = chunk_origin + item.local_position;
                    if stamp.shape.signed_distance_xz(Vec2::new(wp.x, wp.z)) > 0.0 {
                        return true;
                    }
                    if mult <= 0.0 {
                        return false;
                    }
                    let keep_threshold = (mult * (u32::MAX as f32)) as u32;
                    let hashed = SplitMix64::new(item.instance_seed).next_u64() as u32;
                    hashed <= keep_threshold
                });
            }
            StampOp::Flatten { .. }
            | StampOp::AddHeight { .. }
            | StampOp::Ramp { .. }
            | StampOp::SdfCarve
            | StampOp::SdfUnion
            | StampOp::PaintMaterial { .. } => {
                if chunk.y == 0 {
                    if terrain_samples.is_empty() {
                        terrain_res = DEFAULT_TERRAIN_GRID_RES;
                        terrain_samples =
                            vec![TerrainSample::default(); (terrain_res * terrain_res) as usize];
                    }
                    if apply_terrain_stamp(
                        chunk,
                        chunk_size,
                        terrain_res,
                        &mut terrain_samples,
                        stamp,
                    ) {
                        terrain_lineage = lineage.register(OriginKind::RegionStamp {
                            file: region.file.clone(),
                            region_slug: region.def.slug.clone(),
                            stamp_key: stamp.key.clone(),
                            target: "terrain".to_string(),
                        });
                    }
                }
            }
        }
    }

    let mut visual_meshes = Vec::new();
    let mut terrain_field = None;
    let mut terrain_heights = Vec::new();
    let mut terrain_materials = Vec::new();

    if terrain_res >= 2 && terrain_samples.len() == (terrain_res * terrain_res) as usize {
        terrain_heights = terrain_samples.iter().map(|s| s.height).collect();
        terrain_materials = terrain_samples.iter().map(|s| s.material_id).collect();
        visual_meshes.push(triangulate_height_grid(
            chunk,
            chunk_size,
            generation,
            terrain_lineage,
            terrain_res,
            &terrain_samples,
        ));
        if terrain_heights.len() <= MAX_HEIGHT_SAMPLES {
            let cell = chunk_size / ((terrain_res - 1) as f32);
            let res = terrain_res as usize;
            let mut cell_ids = Vec::with_capacity((res - 1) * (res - 1));
            for row in 0..(res - 1) {
                for col in 0..(res - 1) {
                    let mat_id = terrain_samples[row * res + col].material_id;
                    cell_ids.push(crate::physics::encode_terrain_collider_id(mat_id));
                }
            }
            if let Ok(hf) =
                HeightField::new(&terrain_heights, res, res, cell, Vec3::ZERO, &cell_ids)
            {
                terrain_field = Some(Arc::new(hf));
            }
        }
    }

    let mut combined_positions: Vec<Vec3> = Vec::new();
    let mut combined_indices: Vec<u32> = Vec::new();
    let mut nav_positions: Vec<Vec3> = Vec::new();
    let mut nav_indices: Vec<u32> = Vec::new();
    let mut has_custom_nav_mesh = false;
    let mut mesh_lineage = terrain_lineage;

    let separates_collision = proc_meshes.iter().any(|(mesh, _, nav_only)| {
        mesh.walkable_collider && *nav_only
    });
    let mut physical_positions = Vec::new();
    let mut physical_indices = Vec::new();
    for (mut pm, lin, nav_only) in proc_meshes {
        mesh_lineage = lin;
        if pm.walkable_collider {
            let base = combined_positions.len() as u32;
            let tri_add = pm.indices.len() / 3;
            if combined_indices.len() / 3 + tri_add < MAX_TRIANGLES {
                combined_positions.extend(pm.positions.iter().map(|&p| Vec3::from_array(p)));
                combined_indices.extend(pm.indices.iter().map(|&idx| base + idx));
            }
            if separates_collision
                && !nav_only
                && physical_indices.len() / 3 + tri_add < MAX_TRIANGLES
            {
                let base = physical_positions.len() as u32;
                physical_positions.extend(pm.positions.iter().map(|&p| Vec3::from_array(p)));
                physical_indices.extend(pm.indices.iter().map(|&idx| base + idx));
            }
            if pm.nav_walkable {
                let nbase = nav_positions.len() as u32;
                if nav_indices.len() / 3 + tri_add < MAX_TRIANGLES {
                    nav_positions.extend(pm.positions.iter().map(|&p| Vec3::from_array(p)));
                    nav_indices.extend(pm.indices.iter().map(|&idx| nbase + idx));
                }
            } else {
                has_custom_nav_mesh = true;
            }
        }
        ensure_mikktspace_tangents(
            &mut pm.positions,
            &mut pm.normals,
            &mut pm.uvs,
            &mut pm.colors,
            &mut pm.indices,
            &mut pm.tangents,
        );
        visual_meshes.push(ChunkVisualMesh {
            chunk,
            generation,
            lineage: lin,
            material_key: pm.material_key,
            positions: pm.positions,
            normals: pm.normals,
            uvs: pm.uvs,
            tangents: pm.tangents,
            colors: pm.colors,
            indices: pm.indices,
            base_color: pm.base_color,
            emissive: pm.emissive,
            roughness: pm.roughness,
            metallic: pm.metallic,
            uv_scale: pm.uv_scale,
            alpha_cutoff: pm.alpha_cutoff,
            double_sided: pm.double_sided,
            alpha_masked: pm.alpha_masked,
            emits_into_gi: pm.emits_into_gi,
            ray_displacement: false,
        });
    }

    let terrain_y_bounds = if terrain_field.is_some() && !terrain_heights.is_empty() {
        let mut min_h = f32::INFINITY;
        let mut max_h = f32::NEG_INFINITY;
        for &h in &terrain_heights {
            if h.is_finite() {
                min_h = min_h.min(h);
                max_h = max_h.max(h);
            }
        }
        (min_h.is_finite() && max_h.is_finite()).then_some((min_h, max_h))
    } else {
        None
    };

    let static_mesh_bounds = if !combined_positions.is_empty() {
        let mut bmin = Vec3::splat(f32::INFINITY);
        let mut bmax = Vec3::splat(f32::NEG_INFINITY);
        for &p in &combined_positions {
            if p.is_finite() {
                bmin = bmin.min(p);
                bmax = bmax.max(p);
            }
        }
        (bmin.is_finite() && bmax.is_finite()).then_some((bmin, bmax))
    } else {
        None
    };

    let triangle_set = |positions: &[Vec3], indices: &[u32]| {
        if indices.is_empty() {
            return None;
        }
        TriangleSet::new(positions, indices, &[crate::physics::STATIC_MESH_COLLIDER_ID])
            .ok()
            .map(Arc::new)
    };
    let nav_bake_mesh = triangle_set(&combined_positions, &combined_indices);
    let static_mesh = if separates_collision {
        triangle_set(&physical_positions, &physical_indices)
    } else {
        nav_bake_mesh.clone()
    };

    let nav_walkable_mesh = if has_custom_nav_mesh {
        if !nav_indices.is_empty() {
            TriangleSet::new(
                &nav_positions,
                &nav_indices,
                &[crate::physics::STATIC_MESH_COLLIDER_ID],
            )
            .ok()
            .map(Arc::new)
        } else {
            None
        }
    } else {
        nav_bake_mesh.clone()
    };

    let scatter = scatter_items
        .into_iter()
        .map(|(item, lin)| EvaluatedScatter {
            tag: item.tag.to_string(),
            prefab_or_asset: item.prefab_or_asset.to_string(),
            local_position: item.local_position,
            rotation: item.rotation,
            scale: item.scale,
            instance_seed: item.instance_seed,
            lineage: lin,
        })
        .collect();

    EvaluatedChunk {
        chunk,
        generation,
        terrain_resolution: terrain_res,
        terrain_heights,
        terrain_materials,
        terrain_lineage,
        mesh_lineage,
        visual_meshes,
        terrain_field,
        terrain_y_bounds,
        static_mesh,
        nav_bake_mesh,
        nav_walkable_mesh,
        has_custom_nav_mesh,
        static_mesh_bounds,
        static_colliders,
        scatter,
        prefab_spawns,
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_stage_output(
    stage_slug: &str,
    chunk: ChunkCoord,
    out: &ChunkGenOutput,
    lineage: &mut LineageTable,
    terrain_res: &mut u32,
    terrain_samples: &mut Vec<TerrainSample>,
    terrain_stage_slug: &mut String,
    scatter_items: &mut Vec<(ScatterPlacement, LineageId)>,
    proc_meshes: &mut Vec<(ProcMeshData, LineageId, bool)>,
    static_colliders: &mut Vec<(Collider<Vec3>, LineageId, bool)>,
) {
    if out.height_grid_resolution >= 2
        && out.height_samples.len()
            == (out.height_grid_resolution * out.height_grid_resolution) as usize
    {
        *terrain_res = out.height_grid_resolution;
        *terrain_samples = out.height_samples.clone();
        *terrain_stage_slug = stage_slug.to_string();
    }

    for sp in &out.scatter {
        let lin = lineage.register(OriginKind::ProcGen {
            stage_slug: stage_slug.to_string(),
            chunk,
            rule_tag: sp.tag.to_string(),
            instance_seed: sp.instance_seed,
        });
        scatter_items.push((sp.clone(), lin));
    }

    if !out.static_colliders.is_empty() {
        let lin = lineage.register(OriginKind::ProcGen {
            stage_slug: stage_slug.to_string(),
            chunk,
            rule_tag: "static_colliders".to_string(),
            instance_seed: fnv1a_64(b"static_colliders"),
        });
        static_colliders.extend(
            out.static_colliders
                .iter()
                .map(|collider| (*collider, lin, !out.nav_from_meshes)),
        );
    }

    for pm in &out.meshes {
        let lin = lineage.register(OriginKind::ProcGen {
            stage_slug: stage_slug.to_string(),
            chunk,
            rule_tag: pm.tag.to_string(),
            instance_seed: fnv1a_64(pm.tag.as_bytes()),
        });
        proc_meshes.push((pm.clone(), lin, out.nav_from_meshes));
    }
}
