# World, Content & Export Reference

Mycelium represents worlds as deterministic chunked layers: **`ProcGen ⊕ .region.ron Stamps ⊕ Dynamic Entities`**. Every `.ron` file, shader, and asset hot-reloads during `myce dev`.

## Chunked Coordinates

World positions use `WorldPos3d { chunk: ChunkCoord, local: Vec3 }` where `chunk_size` (from `engine.ron`) is a power of two in `16..=128` metres (default `32`). Large worlds automatically shift the renderer's floating origin across chunks without precision loss or shadow/GI resets.

## Project Manifest (`engine.ron`)

Located at the game root. All fields have defaults via `#[serde(default)]`:

```ron
(
    title: "My Game",
    mcp_port: 7801,
    chunk_size: 32,       // power of two in 16..=128
    tick_hz: 60,
    sim_radius: 3,        // active physics + NavMesh + simulation chunk radius
    render_radius: 5,     // visual streaming chunk radius (>= sim_radius)
    watchdog_ms: 500,
    canvas: (1280, 720),
    clear_color: (0.06, 0.08, 0.12),
    world_seed: 1,
    actions: {
        "move_forward": ["KeyW", "ArrowUp"],
        "jump": ["Space"],
    },
    input: (
        mouse_sensitivity: 0.0022,
        gamepad_look_speed: 2.6,
        stick_deadzone: 0.15,
        trigger_threshold: 0.35,
        invert_y: false,
        capture_cursor_on_start: false, // set true for immediate FPS mouse look
    ),
    roles: {
        "standalone": (package: "client", browser: false, args: []),
        "server": (package: "server", browser: false, args: ["--port", "8801"]),
        "client": (package: "client", browser: false, args: ["--connect", "127.0.0.1:8801"]),
        "web": (package: "client", browser: true, args: []),
    },
)
```

- **Default scaffolded actions:** `move_forward`, `move_back`, `move_left`, `move_right`, `jump`, `interact`, `sprint`, `primary`, `secondary`.
- **Accepted binding tokens:** keyboard (`KeyW`, `Space`, `ShiftLeft`, `ArrowUp`, `Key:KeyE`), mouse (`MouseLeft`, `Mouse:Right`), gamepad (`Gamepad:South`, `Gamepad:LeftStickY+`, `Gamepad:RightTriggerAxis`, or `Pad:...`).

## Prefabs (`world/prefabs/*.prefab.ron`)

Reusable entity trees with inheritance and stable child keys (keys preserve entity IDs and runtime state across live prefab hot-reloads). Use `world_transform3d` on root 3D entities and `transform3d` (`position`, not `local_position`) on child entities; set `primitive_kind: 3` on `mesh3d` when loading a `.glb` asset:

```ron
(
    slug: "guard_tower",
    inherit: Some("base_structure"), // optional parent prefab slug
    flags: (
        static: Some(true),          // defaults to true unless entity has a Mover
        visible: true,
        enabled: true,
        persistent: false,
        local_only: false,
    ),
    components: {
        "world_transform3d": (local_position: (0.0, 0.0, 0.0)),
        "mesh3d": (primitive_kind: 3, asset: "assets/tower.glb"),
    },
    children: [
        (
            key: "lantern",          // stable sibling key required for hot-reload matching
            prefab: Some("wall_lantern"),
            name: Some("tower_lantern"),
            components: {
                "transform3d": (position: (0.0, 4.2, 1.5)),
            },
            children: [],
        ),
    ],
)
```

## Region Stamps (`world/regions/*.region.ron`)

Spatial overrides evaluated deterministically on top of procedural chunks in `priority` order:

```ron
(
    slug: "courtyard",
    stamps: [
        (
            key: "flatten_plaza",
            priority: 0,
            shape: Box3d(center: (16.0, 0.0, 16.0), half_extents: (12.0, 4.0, 12.0)),
            op: Flatten(target_y: 0.0, falloff: 3.0),
        ),
        (
            key: "spawn_tower",
            priority: 10,
            shape: Box3d(center: (16.0, 0.0, 16.0), half_extents: (2.0, 2.0, 2.0)),
            op: SpawnPrefab(prefab: "guard_tower", local_offset: (0.0, 0.0, 0.0)),
        ),
    ],
)
```

All non-unit `StampShape` and `StampOp` variants use **named RON fields**. `Vec3` serializes as `(x, y, z)`, `Quat` as `(x, y, z, w)`, and `Polygon2dExtruded.points` as `[(x, z), ...]`. Optional fields (`falloff`, `tags`, `local_offset`, `rotation`, `seed_offset`) default automatically when omitted.

### `StampShape` Variants
- `Box3d(center, half_extents)`
- `Sphere(center, radius)`
- `Cylinder(center, radius, half_height)`
- `Polygon2dExtruded(points, min_y, max_y)`
- `CatmullRomSpline3d(control_points, width, falloff)`

### `StampOp` Variants
- **Terrain:** `Flatten(target_y, falloff)`, `AddHeight(delta, falloff)`, `Ramp(start, end, width)`, `SdfCarve`, `SdfUnion`, `PaintMaterial(material_id)`
- **Scatter:** `ClearScatter(tags)`, `OverrideDensity(tag, multiplier)`
- **Placement & Generators:** `SpawnPrefab(prefab, local_offset, rotation)`, `RunGenerator(generator_slug, seed_offset)`

## Procedural Generation (`ProcGenDescriptor`)

Import chunk output types from the `mycelium_api` crate root (not `prelude`) and register stages in `export_game!(..., procgen: [...])`:

```rust
use mycelium_api::prelude::*;
use mycelium_api::{ProcMeshData, ScatterPlacement, TerrainSample};

fn gen_terrain(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    let res = 17_u32; // (res * res) heightfield samples covering [0, chunk_size]
    out.height_grid_resolution = res;
    out.height_samples.resize((res * res) as usize, TerrainSample { height: 0.0, material_id: 0 });
    let _ = ctx.chunk; // use ctx.chunk, ctx.chunk_size, ctx.world_seed, ctx.rng
}

// Inside export_game!(...):
// procgen: [ProcGenDescriptor { slug: "terrain", priority: 0, generate: gen_terrain }],
```

`ChunkGenOutput` also accepts:
- `meshes: Vec<ProcMeshData>` — chunk geometry (auto-generates MikkTSpace tangents when `tangents` is empty; set `walkable_collider: true` for physics and `nav_walkable: false` for non-playable caps/roofs)
- `scatter: Vec<ScatterPlacement>` — seeded prop/foliage placements
- `static_colliders: Vec<mycelium_api::sgl_physics::Collider<Vec3>>` and `nav_from_meshes: bool` — explicit chunk-local static collision volumes paired with mesh-baked navigation

Every generated, stamped, or prefab entity automatically receives a `LineageId` so `inspect_entity` and Director Mode trace any object back to its exact `.prefab.ron`, `.region.ron`, or `ProcGenStage`.

## Assets, Shaders, Tuning & Tapes

- **`assets/`**: Drop `.glb`/`.gltf` models, PBR textures, and audio clips here. `mycelium-dev` watches, validates, and hot-swaps them automatically. Add `assets/LICENSES.ron` (`[("filename.glb", "CC0-1.0")]`) so `myce export` includes asset credits in `THIRD_PARTY_NOTICES.txt`.
- **`shaders/*.wgsl`**: Validated on save and by `myce check`; hot-patched into the running renderer without restarting.
- **`world/tuning/*.ron`**: Written by `commit_tuners` (or Director Mode save) for `#[derive(Tune)]` resources.
- **`tapes/*.tape.ron`**: Deterministic input + `BLAKE3` `state_digest()` replay files created via `save_tape`, replayed via `replay_tape` or `myce test`.

## Multiplayer & Release Exports

- **Roles:** `standalone` (single-player host), `server` (headless authoritative server), `client` (native predicted client), `web` (WebGPU browser client).
- **Exports:** Run `myce export <target>` (or MCP `export_game`):
  - `native` — static-linked executable + `game.bundle` + `THIRD_PARTY_NOTICES.txt` in `export/native/`
  - `macos-app` — ad-hoc signed `.app` bundle with `Contents/Resources/game.bundle` in `export/macos-app/`
  - `web` — `wasm32` + WebGPU static site (`index.html`, `game.js`, `game_bg.wasm`, `game.bundle`, COOP/COEP headers) in `export/web/`
  - `server` — headless server executable + `game.bundle` (no `wgpu`/`winit`) in `export/server/`
