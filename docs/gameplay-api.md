# Gameplay API Reference (`mycelium-api`)

All gameplay code lives in `crates/game-logic` and imports `use mycelium_api::prelude::*;`. During `myce dev`, `crates/game-logic-dylib` hot-reloads `game-logic` automatically whenever files change; on export, `shells/*` link `game-logic` statically.

> **Crate-root vs. `prelude`:** `TerrainSample`, `ProcMeshData`, `ScatterPlacement`, `ChunkVisualMesh`, `ProceduralModels`, and `mycelium_api::bytemuck::{Pod, Zeroable}` are exported at the `mycelium_api` crate root, **not** inside `mycelium_api::prelude::*`.

## Exporting a Game Module (`export_game!`)

Every `crates/game-logic/src/lib.rs` must invoke `export_game!` once at the crate root:

```rust
use mycelium_api::prelude::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "player_move", replicated, predicted)]
#[repr(C)]
pub struct PlayerMove {
    #[tune(min = 1.0, max = 20.0, step = 0.5, unit = "m/s")]
    pub max_speed: f32,
    pub grounded: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Tune)]
#[tune_resource(slug = "movement_feel")]
#[repr(C)]
pub struct MovementFeel {
    #[tune(min = 1.0, max = 40.0, step = 0.5, unit = "m/s^2")]
    pub gravity: f32,
}

fn tick_player(ctx: &mut SystemCtx<'_>) {
    let feel = ctx.tuner::<MovementFeel>();
    let _dt = ctx.dt();
    ctx.for_each_mut::<PlayerMove>(|_entity, pm| {
        if feel.gravity > 0.0 && pm.max_speed <= 0.0 {
            pm.max_speed = 6.0;
        }
    });
}

fn smoke_probe(_ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
    (tick >= 10).then(|| ProbeOutcome {
        passed: true,
        ticks_run: tick,
        message: "ok".into(),
        metrics: serde_json::json!({ "ticks": tick }),
    })
}

export_game!(
    components: [PlayerMove],
    events: [],
    tuners: [MovementFeel],
    intents: [], // optional
    systems: [
        SystemDescriptor::new("tick_player", tick_player)
            .in_phase(SystemPhase::Gameplay)
            .in_domain(SystemDomain::Predicted),
    ],
    procgen: [],
    probes: [ProbeDescriptor {
        slug: "smoke_probe",
        description: "Baseline smoke probe",
        step_bot: smoke_probe,
    }],
    // optional: procedural_models: my_procedural_models,
);
```

## Derive Macros & Attributes

All derived ECS types **must** carry `#[repr(C)]` (or `#[repr(transparent)]`) and contain only fixed-size value fields (primitives, `glam` vectors/quats/matrices, fixed arrays, `Option<EntityId>`, `PodEntityId`, `SymbolId`, `AssetId`, `BlobId`, `ChunkCoord`, or nested `#[derive(SchemaValue)]` structs). `Component`, `Event`, `Tune`, and `ClientIntent` additionally require `Copy + Default + Send + Sync + 'static`.

| Macro | Container Attribute | Options |
| --- | --- | --- |
| `#[derive(Component)]` | `#[component(...)]` | `slug = "..."` (defaults to `snake_case`), `replicated`, `predicted`, `spatial`, `tuneable`, `pod` |
| `#[derive(Event)]` | `#[event(...)]` | `slug = "..."` |
| `#[derive(Tune)]` | `#[tune_resource(...)]` | `slug = "..."` (singleton feel/balance config editable in Director Mode and saved to `world/tuning/<slug>.ron`) |
| `#[derive(ClientIntent)]` | `#[client_intent(...)]` | `slug = "..."` (reliable client-to-server player intents) |
| `#[derive(SchemaValue)]` | *(none)* | Nested `#[repr(C)]` named-field value struct (slug is always `snake_case`) |

Field attribute for live Director Mode sliders on numeric fields in `Component`, `Tune`, or `SchemaValue`:
- `#[tune(min = 0.0, max = 100.0, step = 0.5, unit = "m/s")]`

## Systems: Phases, Domains & Ordering

Register systems via `SystemDescriptor::new("slug", fn_ptr)` with chainable builders:
- `.in_phase(phase)` — execution order per tick:
  1. `SystemPhase::PreSim`
  2. `SystemPhase::Gameplay` *(default)*
  3. `SystemPhase::Physics`
  4. `SystemPhase::PostSim`
- `.in_domain(domain)` — multiplayer role routing:
  - `SystemDomain::Authority` *(default)* — runs on `Standalone` and `Server`.
  - `SystemDomain::Predicted` — runs on `Standalone`, `Server`, and inside `Client` prediction/rollback replays.
  - `SystemDomain::Presentation` — runs on `Standalone` and `Client` presentation frames (HUD, camera smoothing, local VFX).
- `.before(&["other_slug"])` / `.after(&["other_slug"])` — explicit topological ordering within a phase.

**Tick lifecycle & deferred commands:** The first simulation tick runs at `ctx.tick() == 1`. Built-in `NavAgent3d` steering and `Mover3d`/`Mover2d` kinematic stepping run at the start of each tick *before* `PreSim` (emitting `CollisionEvent3d`/`CrushEvent3d`). `spawn`, `despawn`, `insert`, and `remove` are deferred and flush at the end of each phase.

## `SystemCtx` Reference

### Simulation State & RNG
- `ctx.tick() -> u64`, `ctx.dt() -> f32`, `ctx.dt_f64() -> f64`
- `ctx.role() -> SimRole` (`Standalone`, `Server`, `Client`; helpers `.is_authority()`, `.has_presentation()`)
- `ctx.chunk_size() -> f32`
- `ctx.random_u64() -> u64`, `ctx.random_f32() -> f32` (deterministic world RNG — never use wall-clock or thread RNG in simulation)

### ECS Queries & Entity Lifecycle
- `ctx.is_alive(entity) -> bool`
- `ctx.get::<C>(entity) -> Option<C>`
- `ctx.for_each1::<C1>(|e, c1| ...)`
- `ctx.for_each2::<C1, C2>(|e, c1, c2| ...)`
- `ctx.for_each_mut::<W>(|e, w| ...)`
- `ctx.for_each_mut_with1::<W, R1>(|e, w, r1| ...)`
- `ctx.for_each_pod_slice_mut::<W>(|entities, slice| ...)` (columnar slice iteration for `W: Component + mycelium_api::bytemuck::Pod`)
- `ctx.spawn()`, `ctx.spawn_static()`, `ctx.spawn_child(parent)` → `EntityBuilder` with `.with(component)` and `.id()`
- `ctx.despawn(entity)`, `ctx.insert(entity, component)`, `ctx.remove::<C>(entity)`

### Events, Intents, Tuners & Host Arena
- `ctx.emit(event)` / `ctx.read_events::<E>(|ev| ...)`
- `ctx.send_intent(intent)` / `ctx.send_intent_as(player, intent)` / `ctx.read_intents::<I>(|player, intent| ...)`
- `ctx.tuner::<T>() -> T`
- `ctx.intern_symbol(text) -> SymbolId` / `ctx.resolve_symbol(id) -> Option<&str>`
- `ctx.asset(path) -> AssetId` (interns a project-relative path such as `"assets/hero.glb"`)
- `ctx.alloc_blob(bytes) -> BlobId` / `ctx.read_blob(id) -> Option<&[u8]>`

### Input, Aim & Presentation
- `ctx.players() -> &[u32]`
- `ctx.action_held(player, action) -> bool` / `ctx.action_value(player, action) -> f32`
- `ctx.player_aim(player) -> PlayerAim` (clamped by `MAX_AIM_PITCH_RAD`; methods `.forward()`, `.flat_forward()`, `.flat_right()`, `.yaw_quat()`, `.look_quat()`; `yaw = 0, pitch = 0` faces `-Z`)
- `ctx.set_bot_action(player, action, held, value)` / `ctx.set_bot_aim(player, yaw, pitch)` (used inside `ProbeDescriptor` bots)
- `ctx.pointer_capture_requested() -> bool` / `ctx.set_pointer_capture_requested(bool)`
- `ctx.viewport_size() -> Vec2`, `ctx.cursor_position() -> Vec2`, `ctx.frame_time_ms() -> f32`
- `ctx.request_scene_load()` (holds gameplay behind the loading gate until preloaded assets and pipelines finish warming)

### 3D Spatial & NavMesh Queries (Zero Steady-State Allocation)
Collision layer bitmasks: `LAYER_WORLD_SOLID`, `LAYER_ACTOR`, `LAYER_WINDOW_BLOCK_SHOT`, `LAYER_SENSOR`, `LAYER_ALL`.

- `ctx.raycast3d(origin_chunk: ChunkCoord, origin_local: Vec3, dir: Vec3, max_dist: f32, mask: u32) -> Option<RayHit3d>`
- `ctx.raycast3d_ignoring(origin: WorldPos3d, dir: Vec3, max_dist: f32, mask: u32, ignore_entity: Option<EntityId>) -> Option<RayHit3d>`
- `ctx.cast_sphere3d(origin: WorldPos3d, radius: f32, dir: Vec3, max_dist: f32, mask: u32, ignore_entity: Option<EntityId>) -> Option<SphereCastHit3d>`
- `ctx.overlap_sphere3d(center: WorldPos3d, radius: f32, mask: u32, out: &mut [OverlapHit3d]) -> &[OverlapHit3d]`
- `ctx.visit_overlap_sphere3d(center: WorldPos3d, radius: f32, mask: u32, |hit| ...)` (128-slot stack buffer convenience wrapper)
- `ctx.ground_under3d(pos: WorldPos3d, radius: f32, max_drop: f32, mask: u32) -> Option<GroundHit3d>`
- `ctx.nav_find_path(profile_id: u32, start: WorldPos3d, goal: WorldPos3d, out_waypoints: &mut [WorldPos3d]) -> Option<&[WorldPos3d]>`
- `ctx.nav_closest_point(profile_id: u32, pos: WorldPos3d, search_radius: f32) -> Option<WorldPos3d>`
- `ctx.nav_is_reachable(profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool`

## Core Built-In Component Conventions

- **Root vs. child 3D transforms:** Root 3D entities must carry `WorldTransform3d { chunk, local_position, rotation, scale, ..Default::default() }` (call `wt.normalize(ctx.chunk_size())` after moving). `Transform3d { position, rotation, scale, ..Default::default() }` is for child entities spawned with `ctx.spawn_child(parent)`.
- **`Mesh3d`:** `primitive_kind` selects geometry (`0 = Box`, `1 = Sphere`, `2 = Capsule`, `3 = Asset`). **Set `primitive_kind: 3` when assigning `asset: ctx.asset("assets/foo.glb")`** — otherwise the default `0` renders a unit box scaled by the entity's transform. Key fields: `base_color: Vec4`, `emissive: Vec3`, `casts_shadow`, `visible`.
- **`Camera3d`:** Attach to a `WorldTransform3d` entity (`fov_y_degrees`, `near`, `far`, `priority`, `active`). Right-handed Y-up; camera looks down local `-Z`.
- **Lights:** `DirectionalLight3d` (`color`, `illuminance` default `10_000.0` lx, `shadow_distance`, `shadow_cascades`, `visible`) shines along `rotation * Vec3::NEG_Z` (up to 2 active). `PointSpotLight3d` (`shape`: `0 = Point`, `1 = Spot`, `2 = Rect`; `color`, `intensity`, `range`, `casts_shadow`).
- **Physics & movers:** Write `mover.velocity` on `Mover3d` in `Gameplay` and read `mover.grounded`, `floor_normal`, and `floor_entity` after the engine's pre-tick kinematic step. `Collider3d` uses `shape_kind` (`0 = Box`, `1 = Sphere`, `2 = Capsule`, `3 = MeshAsset`), `half_extents` / `radius` / `half_height`, `layers` (default `LAYER_WORLD_SOLID`), `is_sensor`, and `active`. Use `ctx.spawn_static()` for static floors/walls and `ctx.spawn()` for dynamic actors or moving platforms.
- **2D & HUD:** Attach `Transform2d { position, scale, rotation, z_order }` with `Sprite2d::hud_rect(size, color)` / `Sprite2d::hud_textured(tex, size, color)` or `Text2d { text: ctx.intern_symbol("..."), font_size, color, align, screen_space: true, ..Default::default() }`.

## Built-In Component & Event Catalogue

Call `describe_schemas` over MCP on a running game to inspect every field, default value, and byte layout.

| Category | Rust Type (RON / MCP slug) |
| --- | --- |
| **Transforms** | `Transform3d` (`transform3d`), `WorldTransform3d` (`world_transform3d`), `Transform2d` (`transform2d`) |
| **Physics & Movement** | `Mover3d` (`mover3d`), `Mover2d` (`mover2d`), `Collider3d` (`collider3d`) |
| **3D Rendering & Animation** | `Mesh3d` (`mesh3d`), `Camera3d` (`camera3d`), `AnimationState3d` (`animation_state3d`), `BonePose3d` (`bone_pose3d`), `BoneAttachment3d` (`bone_attachment3d`), `PreloadAsset3d` (`preload_asset3d`) |
| **Lighting & Atmosphere** | `DirectionalLight3d` (`directional_light3d`), `PointSpotLight3d` (`light3d`), `Environment3d` (`environment3d`, also `Tune`), `GraphicsSettings3d` (`graphics_settings3d`, also `Tune`), `SkyLayer3d` (`sky_layer3d`), `LiveSpecularProbe3d` (`live_specular_probe3d`), `Decal3d` (`decal3d`), `Glow3d` (`glow3d`), `HdrEffect3d` (`hdr_effect3d`) |
| **Water & FX** | `Ocean3d` (`ocean3d`), `WaterField3d` (`water_field3d`), `WaterObstacle3d` (`water_obstacle3d`), `WaterCaustics3d` (`water_caustics3d`), `WaterMedium3d` (`water_medium3d`), `PlanarReflector3d` (`planar_reflector3d`), `ParticlePool3d` (`particle_pool3d`), `ParticleBurst3d` (`particle_burst3d`), `FogField3d` (`fog_field3d`), `RayEmission3d` (`ray_emission3d`) |
| **2D & HUD Overlay** | `Sprite2d` (`sprite2d`), `Text2d` (`text2d`, aligns `TEXT_ALIGN_LEFT` / `CENTER` / `RIGHT`) |
| **Audio** | `AudioEmitter3d` (`audio_emitter3d`), `AudioSettings` (`audio_settings`) |
| **Navigation & QA** | `NavAgent3d` (`nav_agent3d`), `NavLink3d` (`nav_link3d`), `AuditPlacement3d` (`audit_placement3d`), `GameplayPause` (`gameplay_pause`) |
| **Built-In Events** | `CollisionEvent3d` (`collision3d`), `CrushEvent3d` (`crush3d`), `PlaySoundEvent` (`play_sound`) |
