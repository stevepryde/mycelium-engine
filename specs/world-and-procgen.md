# World and Procedural Generation

`mycelium-world` owns large-world spatial partitioning, the deterministic `ProcGen ⊕ Stamps ⊕ Entities` chunk stack, `.prefab.ron` composition and `Lineage` tracking, partitioned `sgl-physics` collision worlds, and off-thread tiled NavMesh pathfinding (`D-15`..`D-19`).

## Spatial Coordinates & Chunk Streaming

- **WORLD-1 — Chunked coordinate space (`D-15`).** World space is right-handed with `+Y` up and units in metres (3D) or logical world units (2D). Every spatial 3D entity carries:
  - `WorldTransform3d`: `chunk: ChunkCoord` (`IVec3`, default `CHUNK_SIZE = 32.0 m` per axis, configurable per project in `engine.ron` as a power of two `16..=128`) and `local: Transform3d` (`position: Vec3` normalized into `[0.0, CHUNK_SIZE)` for root entities, `rotation: Quat`, `scale: Vec3`).
  - Relative offset between two `WorldTransform3d`s is computed in exact chunk-difference + local float arithmetic (`(b.chunk - a.chunk).as_vec3() * CHUNK_SIZE + (b.local.position - a.local.position)`), or via `DVec3`, avoiding catastrophic cancellation at any coordinate within `±2^20` chunks (`±33,554 km`).
  - Parented children store local `Transform3d` relative to their parent; `mycelium-world` maintains a dirty-flagged hierarchical world transform cache without per-frame heap allocation (`ARCH-4`).
- **WORLD-2 — Chunk Streaming Lifecycle.** Around active streaming anchors (local player / Director camera, connected players on a server, and active `AgentView` inspection anchors), chunks transition through a deterministic state machine:
  `Unloaded -> Queued -> Generating (worker pool) -> Meshing & NavBaking (worker pool) -> Admitting (main/sim barrier) -> Resident -> Evicting -> Unloaded`.
  - Configurable spherical/cylindrical radii: `sim_radius` (authoritative physics + NavMesh + entities active), `render_radius` (`>= sim_radius`, visual LOD meshes + irradiance active), and `hysteresis` (`+1` chunk before eviction to prevent boundary thrashing).
  - Evicting a chunk persists only dirty dynamic entity deltas (`Layer 2`) to the world's `ChunkDeltaStore`; unmodified procedural/stamped state is discarded and regenerated deterministically on re-entry.

## Deterministic Three-Layer Chunk Stack (`ProcGen ⊕ Stamps ⊕ Entities`)

Every chunk `(world_seed, ChunkCoord)` is evaluated deterministically by composing three layers (`D-16`):

- **PG-1 — Layer 0: Base Procedural Generators (`game-logic`).** Registered `ProcGenStage` functions in `game-logic` take `(ChunkGenCtx, ChunkCoord)` — seeded exclusively via `sgl_core::derive_stream_seed(world_seed, stage_id, chunk_hash_a, chunk_hash_b)` — and output deterministic chunk buffers on background worker threads:
  - `TerrainField`: heightmap grid (`HeightSample { y: f32, material_id: u16 }`) and/or 3D signed-distance / voxel density block (for caves, overhangs, arches, modular dungeons).
  - `BiomeScatter`: deterministic Poisson/grid instance placements (foliage, rocks, clutter, kit pieces) with seeded transforms and LOD group IDs.
  - `ProcMeshes`: procedural geometry buffers (spline extrusions for roads/rivers/walls/cliffs, surface-nets/dual-contouring meshes, modular kit assemblies) carrying per-submesh `material_key` PBR kits (`.mat.ron` or texture-stem kits with packed ORM and OpenGL green-up normals), automatic MikkTSpace tangent generation (with seam splitting in glTF V-down convention), and multi-submesh chunk `PreparedModel` batching by `MaterialId`.
  - `StaticColliders`: chunk-local authored solids, such as convex floor and wall volumes, registered with their generator lineage and used by physics and navmesh baking.
- **PG-2 — Layer 1: Spatial Region Modifiers & Splines (`world/regions/*.region.ron`).** Human-steered or agent-authored localized edits live in feature-named `.region.ron` files spatially indexed by world AABB (`ChunkRange`), never as monolithic coordinates dumps:
  - **Shapes:** `Box3d`, `Sphere`, `Cylinder`, `Polygon2dExtruded` (XZ polygon + Y range), and `CatmullRomSpline3d` (control points, width, falloff).
  - **Terrain Ops (ordered by `priority: i32`):** `Flatten { target_y, falloff }`, `AddHeight { delta, falloff }`, `Ramp { start, end, width }`, `SdfCarve` / `SdfUnion` (tunnels, craters, foundations), `PaintMaterial { material, mask }`.
  - **Scatter Ops:** `ClearScatter { tags, falloff }`, `OverrideDensity { tag, multiplier }`.
  - **Structure / Kit Stamps:** `SpawnPrefab { key, prefab, local_offset, rotation, overrides }` and `RunGenerator { key, generator_slug, seed_offset, params }`.
- **PG-3 — Layer 2: Persistent Dynamic Entities.** Runtime-spawned or stateful entities that move across chunks, carry mutable gameplay state (chests opened, NPCs killed, player-built structures), or persist in save slots.
- **PG-4 — Incremental Chunk Invalidation on Hot Reload.**
  - Editing a `.region.ron` stamp diffs old vs. new stamp AABBs and invalidates **only** the overlapping `ChunkCoord`s (`O(affected_chunks)`).
  - Editing a `ProcGenStage` in `game-logic` (or its `.ron` tuning asset) invalidates resident chunks subscribing to that stage, re-queuing them nearest-to-camera first so the world morphs smoothly around the viewer within frames without dropping below 60 FPS.

## Prefabs and Source Lineage

- **WORLD-3 — `.prefab.ron` Format.** A prefab describes an entity hierarchy template:
  - Optional base `inherit: "base_prefab"`,
  - `flags`: `static` (default `true` for non-mover props, `false` when `Mover3d`/`Mover2d` is attached), `visible`, `enabled`, `persistent`,
  - `components`: typed map of `component_slug -> { field: value }` validated against `SchemaDescriptor` with exact line/column diagnostics,
  - `children`: list of nested prefab/inline nodes, each with a mandatory or strongly-recommended unique sibling `key: "hinge_door"` (`WORLD-4`).
- **WORLD-4 — Stable Key Matching & 3-Way Live Patching (`D-8`).** On `.prefab.ron` or `.region.ron` reload, live entities instantiated from that definition are matched by `(root_origin, key_path)` and patched in place using the 3-way field rule (`HOT-3`), preserving live entity IDs and mutated gameplay components.
- **WORLD-5 — Mandatory `Lineage` Registry (`D-12`).** The host's `LineageTable` maps every `LineageId` to its exact provenance:
  - `OriginKind::Prefab { file, prefab_slug, key_path }`,
  - `OriginKind::RegionStamp { file, region_slug, stamp_key, prefab_or_generator }`,
  - `OriginKind::ProcGen { stage_slug, chunk: ChunkCoord, rule_tag, instance_seed }`.
  - Both entity headers and static GPU/collision instances carry their `LineageId`, so clicking *any* rock, wall, tree, or actor in Director Mode or `AgentView` immediately tells the agent which file, stamp, or Rust generator produced it.

## Partitioned Physics (`sgl-physics` + Optional `rapier3d`)

- **PHYS-1 — Bit-Exact Cross-Target Kinematic Physics (`D-17`, `D-18`).** Gameplay movement, raycasts, sweeps, and triggers use `sgl-physics` in 2D and 3D so standalone, server, predicted client, and `wasm32` produce bit-equal results (`ARCH-5`).
- **PHYS-2 — Per-Chunk Collision Partitioning.** Each `Resident` chunk builds and owns:
  - `static_mesh: Option<Arc<sgl_physics::TriangleSet>>` for static 3D architectural/cave meshes (leveraging `TriangleSet`'s 5° active-edge floor seam classification), bounded strictly below `MAX_TRIANGLES` per chunk,
  - `terrain_field: Option<Arc<sgl_physics::HeightField>>` for regular terrain grids (using upstream active-edge smoothing once landed, or chunk `TriangleSet` until then),
  - `static_primitives: sgl_physics::ColliderSet<Vec3>` for static box/ramp/sphere/capsule/convex colliders in chunk-local coordinates.
  - Moving entities and triggers live in a dynamic chunk-bucketed spatial grid updated incrementally when an entity's AABB crosses a `4 m` cell or `32 m` chunk boundary.
- **PHYS-3 — Chunk-Local Composite `PhysicsWorld` (`Unanswered` Prevention) & Zero-Allocation `SystemCtx` Queries.** Every `move_and_slide`, `cast`, `ray`, `ground_under`, and `overlaps` query constructs a zero-allocation stack `RegionPhysicsWorld` spanning only the `ChunkCoord`s overlapped by the query's swept AABB (padded by tracked collider overhang, `1` entry per chunk), with all collider coordinates translated relative to the query's base `ChunkCoord`:
  - Guarantees local coordinates stay within `±128 m` of `(0,0,0)`, preserving sub-millimetre `MoverSettings::skin` precision anywhere in a `30,000 km` world (`D-15`). `RayHit3d::point`, `SphereCastHit3d::{center, point}`, and `GroundHit3d::point` are all normalized `WorldPos3d`.
  - Standard collision layers (`LAYER_WORLD_SOLID = 1 << 0`, `LAYER_ACTOR = 1 << 1`, `LAYER_WINDOW_BLOCK_SHOT = 1 << 2`, `LAYER_SENSOR = 1 << 3`, `LAYER_ALL = u32::MAX`) are enforced consistently across `HeightField`, `TriangleSet`, and `ColliderSet` (static terrain/meshes skip BVH/grid walks when masked out). `HeightField` cells encode `TerrainSample::material_id` in non-entity collider IDs so `GroundHit3d::material_id` reports the exact terrain material.
  - Enforces per-chunk triangle density validation during asset/chunk build so normal character/projectile sweeps never exceed `sgl-physics`'s `MAX_QUERY_TRIANGLES = 4,096` or `MAX_QUERY_CELLS = 4,096` caps; rays, sphere casts, and downward ground probes subdivide automatically on `Unanswered`.
  - `WorldHost` and `SystemCtx` expose `raycast3d`, `raycast3d_ignoring`, `cast_sphere3d`, `overlap_sphere3d` (writing sorted, deduplicated `OverlapHit3d` records into caller-owned stack slices with zero heap allocation), `visit_overlap_sphere3d`, and `ground_under3d`.
- **PHYS-4 — Built-in 3D & 2D `Mover` Systems, Moving-Platform Carry & Crush Detection.** Engine provides first-class `Mover3d` and `Mover2d` components wrapping `sgl_physics::MoverState`, `MoverSettings` (`up`, `skin`, `snap_distance`, `normal_threshold`, `block_epsilon`), `MoverOptions` (`step_height`, `ledge_drop`, `drop_through`, `mask`), body shape (`Box`, `Ball`, `Capsule`, `Convex`), and `Push` mode (`Rigid` or `Soft(limit)`). `mycelium-sim` steps movers in ascending `EntityId` order during the `Physics` phase:
  - `PhysicsPartition::sync_from_world` synthesizes per-tick kinematic collider velocities (`Collider::with_velocity`) for non-static `Collider3d` entities from dense slot-indexed pose history (with teleport clamping at `chunk_size`), enabling `sgl-physics` swept linear platform carry, moving-pusher push-out, and jump-off/walk-off platform velocity inheritance.
  - `step_movers_3d` complements `sgl-physics` carry with rotational turntable carry (plus tangential liftoff velocity inheritance) and a zero-double-carry fallback for high-speed horizontal platforms / mock backends (`contacts.carried_by.is_none()`).
  - Emits typed `CollisionEvent3d` records and typed `CrushEvent3d` records (`victim`, `crusher`, `support_entity`, `press_translation`, `from_carrier`) whenever a moving collider traps a `Mover3d` against opposing solid geometry (`Contacts::crushed`), readable by both `Gameplay` and `PostSim` systems.
- **PHYS-5 — Hybrid 3D Picking Rule.** Because `sgl_physics::ray_spans` intentionally omits 3D triangles and 3D convex hulls, engine 3D picking (`SpatialQuery::pick_ray`) combines `sgl_physics::ray` (against chunk `TriangleSet`/`HeightField`/hulls) and `sgl_physics::ray_spans` (against primitive/hitbox/trigger `ColliderSet`s), returning the nearest hit ordered by `t` and `EntityId`.
- **PHYS-6 — Optional `physics-rigid` (`rapier3d`).** Behind Cargo feature `physics-rigid`, `mycelium-sim` steps a chunk-origin-centered `rapier3d` pipeline (`enhanced-determinism`, `dt = FixedClock::fixed_dt()`) for entities carrying `RigidBody3d`, syncing poses back into `WorldTransform3d` at the end of the `Physics` phase.

## Tiled NavMesh & Spatial AI Queries

- **NAV-1 — Automatic Off-Thread Tiled NavMesh (`D-19`).** During a chunk's `Meshing & NavBaking` worker job, `mycelium-world` voxelizes/extracts walkable polygons from the chunk's `TriangleSet`, `HeightField`, and static `ColliderSet` (with 1-voxel border overlap into neighbor chunks) parameterized by project `NavAgentProfile`s (default humanoid matching `Mover3d` capsule `radius`, `height`, `step_height`, and `normal_threshold`).
- **NAV-2 — Dynamic Obstacle Cutting & Tile Stitching.** When a chunk becomes `Resident` or a dynamic blocker (`Door`, destructible barricade) toggles state, affected `32 m` nav-tiles stitch portal edges to their 6 cardinal neighbors in `<0.5 ms` without rebuilding neighboring tiles.
- **NAV-3 — Hierarchical Pathfinding & Crowd Steering.** `NavQuery` exposes zero-steady-state-alloc queries to both `game-logic` systems (via `SystemCtx::{nav_find_path, nav_closest_point, nav_is_reachable}`) and MCP tactical bots:
  - `nav_find_path(profile, start, goal, out_waypoints: &mut [WorldPos3d]) -> Option<&[WorldPos3d]>` (chunk-portal HPA\* coarse search with deterministic portal ordering + funnel string-pulling into pre-allocated scratch copied into caller-owned slices with zero heap allocation),
  - `nav_closest_point(profile, pos, search_radius) -> Option<WorldPos3d>`,
  - `nav_is_reachable(profile, a, b) -> bool` and `connected_islands(region_aabb) -> NavAudit` (used by `audit_region` to detect trapped spawns or broken stairs),
  - Built-in `NavAgent3d` steering component feeding desired velocity into `Mover3d` with `Push::Soft` local crowd separation and `find_ledge` / link traversal.

## Acceptance

- Two movers walking and colliding at chunk `(30_000, 0, -30_000)` (`960 km` from world zero) produce bit-identical local `MoverState` positions and `Contacts` to the same geometry placed at chunk `(0, 0, 0)`, on both native arm64 and `wasm32` (`WORLD-1`, `PHYS-1`, `PHYS-3`).
- Saving an edit to a `.region.ron` stamp covering `2×2` chunks in a `16×16` resident world remeshes and re-bakes NavMesh for only those 4 chunks (plus border stitch) on background workers while frame times stay `<16.6 ms` (`PG-2`, `PG-4`, `NAV-2`).
- Every rendered prop and terrain chunk returns a valid `Lineage` entry naming its `.prefab.ron`, `.region.ron` stamp key, or `ProcGenStage` rule (`WORLD-5`).
- `NavQuery::find_path` routes an agent smoothly across chunk boundaries, up stairs (`step_height`), and around a newly closed door within 1 tick of the door closing (`NAV-1`..`NAV-3`).
