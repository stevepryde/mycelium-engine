//! Large-world chunk streaming, `ProcGen ⊕ Stamps ⊕ Entities`, prefabs & `Lineage`,
//! partitioned `sgl-physics`, and tiled NavMesh (`mycelium-world`).

pub mod audit;
pub mod bundle;
pub mod hierarchy;
pub mod lineage;
pub mod navmesh;
mod navmesh_audit;
mod navmesh_bake;
pub mod navmesh_query;
mod navmesh_world;
pub mod physics;
mod physics_queries;
pub mod prefab;
mod prefab_patch;
mod prefab_types;
pub mod procgen;
mod procgen_mesh;
pub mod region;
mod region_types;
pub mod streamer;
mod streamer_delta;

pub use audit::*;
pub use bundle::{
    BUNDLE_ALIGNMENT, BUNDLE_FILENAME, BUNDLE_MAGIC, BUNDLE_VERSION, BundleEntry, BundleReader,
};
pub use hierarchy::{CachedWorldPose, HierarchyTransformCache};
pub use lineage::{LineageRecord, LineageTable, OriginKind};
pub use navmesh::{NAV_CELL_SIZE, NavCell, NavMeshWorld, NavPortal, NavTile, bake_chunk_nav_tile};
pub use navmesh_query::NavSearchScratch;
pub use physics::{
    COLLIDER_CELL_SIZE, ChunkPhysicsData, DynamicChunkBucket, MAX_REGION_CHUNKS, PhysicsPartition,
    RegionChunkEntry, RegionPhysicsWorld, STATIC_MESH_COLLIDER_ID, TERRAIN_COLLIDER_ID_PREFIX,
    build_sgl_collider3d, decode_terrain_material_id, encode_terrain_collider_id,
};
pub use prefab::{
    PrefabChildDef, PrefabDef, PrefabError, PrefabFlags, PrefabInstance, PrefabLiveNode,
    PrefabPatchReport, PrefabRegistry, ron_value_to_json,
};
pub use procgen::{
    DEFAULT_TERRAIN_GRID_RES, EvaluatedChunk, EvaluatedScatter, StampedPrefabRequest,
    chunk_seed_components, derive_chunk_stage_seed, evaluate_chunk, triangulate_height_grid,
};
pub use region::{
    ChunkRange, LoadedRegion, RegionDef, RegionError, RegionRegistry, RegionStamp, StampOp,
    StampShape,
};
pub use streamer::{ChunkDeltaStore, ChunkState, PersistedEntityDelta, WorldManager};
