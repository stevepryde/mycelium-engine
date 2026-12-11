# Director and Agent Loop

`mycelium-dev`, `mycelium-protocol`, and `mycelium-director` form the human-and-agent live development loop: an immortal out-of-process MCP supervisor, an in-game God-Mode Director HUD for high-bandwidth human spatial steering, and multimodal inspection, auditing, forked hyper-time simulation, and autonomous playtesting tools for AI agents (`D-9`..`D-14`, `D-23`, `D-24`).

## Out-of-Process Dev Host (`mycelium-dev`) & Control Channel

```text
AI Agent(s) ──HTTP MCP──► mycelium-dev ◄──Loopback WS── standalone | server | client | web
   │                           │
   └──edits .rs/.ron/.wgsl────►├── bg `cargo build --profile dev-hot` -> SwapLogic (cdylib)
                               ├── instant .ron / .wgsl / asset hot-patch notice
                               └── in-process headless `fork_world` worker pool
```

- **DEV-1 — Immortal MCP Endpoint (`D-9`).** `myce dev` starts `mycelium-dev`, serving streamable HTTP MCP on `127.0.0.1:<mcp_port>/mcp` (from `engine.ron`, no auth, loopback-only). Multiple concurrent AI agent threads/subagents may attach simultaneously and observe/steer the same supervised processes.
- **DEV-2 — Outbound Control Channel.** Supervised native processes (given `MYCELIUM_CONTROL_URL` and `MYCELIUM_PROCESS_ID`) and browser tabs (`?control=ws://...&process=<id>`, strictly `Origin`-checked against the dev host's loopback web listener) connect *out* to `mycelium-dev` and exchange `Hello` / `Welcome` verifying exact `PROTOCOL_VERSION` and `ENGINE_VERSION`.
- **DEV-3 — Edit-Before-Tool Ordering.** Every MCP tool call immediately flushes file-watcher diffs before dispatching:
  - If only `.ron`, `.wgsl`, or ready assets changed: `FilesChanged` precedes the tool request on the same ordered WebSocket so the tool call always observes the saved edit.
  - If `crates/game-logic/**/*.rs` changed: `mycelium-dev` awaits the in-flight `dev-hot` incremental compile (`~200–450 ms`) and delivers `SwapLogic` (or returns structured `rustc` compiler errors immediately if the build failed) so an agent never accidentally inspects stale code after editing `.rs` files.
- **DEV-4 — Process Topology & Isolated Save Slots.** `mycelium-dev` starts, stops, restarts, and collects logs (`2,000`-line ring + structured diagnostics) for multiple simultaneous roles (`standalone`, `server`, `client-1..N`, `web`, `web-client`), assigning each native process ID a durable `.mycelium/data/<id>/` directory.

## In-Game Director Mode (`mycelium-director`, `feature = "dev"`)

Compiled only when `feature = "dev"` is enabled (`D-11`). Drawn on the `sgl-2d` screen channel using `UiTheme::tools_dark()` and `sgl_2d::Overlay`, and **never included in `AgentView` captures or clean `PlayerView` gameplay screenshots**.

- **DIR-1 — Non-Intrusive Co-Play & Status Bar.** During normal play, zero chrome covers the screen except a subtle single-line bottom status pill shown *only* when simulation is paused, rewound, input-locked by an agent test, or holding a failed compile/reload count.
- **DIR-2 — God Mode Toggle (`Tab`).** Pressing `Tab` toggles **Director Mode**:
  - Detaches `DirectorView` free-cam from the player avatar (WASD + QE vertical + mouse look, mouse-wheel logarithmic speed from `0.5 m/s` to `500 m/s`, `Shift` 4× boost, double-click surface to glide-focus, `Ctrl+Click` to teleport player avatar to cursor).
  - Hold the right mouse button and move the pointer to turn the flycam. Pointer travel maps through the viewport projection from its center, so the turn matches the drag distance at the current field of view. Pressing or releasing the button keeps the current heading.
  - Simulation can either keep running while flying or toggle pause via `Space`.
- **DIR-3 — Hybrid Picking & `sgl-3d` Outlines.** Under the Director cursor, the engine resolves the hovered target using GPU `SourceId` + linear depth (`REN-12`, exact on skinned/shader-deformed meshes) combined with `SpatialQuery::pick_ray` (`PHYS-5`, catching invisible triggers, colliders, lights, and audio emitters), highlighting the hovered and selected targets via `sgl_3d::Outline` (`SelectionId`, including translucent occluded silhouette lines).
- **DIR-4 — Spatial Deixis: Pins (`@1`, `@<name>`) & Volumes (`@zone_1`) (`D-12`).**
  - **Left-Click** places a numbered 3D **Pin** (`@1`, `@2`, ..., renamable inline via `sgl_2d::ui::line_edit`, cleared with `Right-Click` or `Clear Pins`).
  - The cursor previews one target with a hover ring and a silhouette outline when it has a rendered mesh. A world click pins the preview under the pointer at press time, keeping that target through small pointer motions until release. All pinned meshes keep their outlines until their last pin is removed. Pin labels and their delete buttons consume clicks before world picking.
  - **Click-Drag** on terrain/surfaces paints an axis-aligned or camera-aligned 3D **Volume** (`@zone_1`: box or cylinder with draggable height/radius handles).
  - Every `@pin` and `@zone` immediately syncs to `mycelium-dev`'s `DirectorFocus` state with:
    - Exact `(ChunkCoord, LocalPos)`, global `DVec3`, surface normal, and surface material,
    - Hit `EntityId`, component values, world AABB, and full source `Lineage` (`WORLD-5`: exact `.prefab.ron` key path, `.region.ron` stamp key, or `ProcGenStage` rule + seed),
    - NavMesh walkability/island status at that point,
    - Auto-captured `384×384` context thumbnail centered on the pin.
- **DIR-5 — 60-Second Continuous Rewind Scrubber.** A bottom timeline slider scrubs across the ECS's 60-second CoW rewind ring (`ECS-8`, `3,600` ticks). The human can scrub backward to inspect a transient glitch, drop `@1` on the offending entity at tick `T - 240`, bookmark that window as `@clip_1` (`[t_start, t_end]`), and tell the agent *"fix what happened to `@1` in `@clip_1`"*.
- **DIR-6 — `#[tune]` Live Scrub Drawer with Commit-to-Source (`D-10`).**
  - Pressing `F2` (or selecting a pinned entity / `Environment3d` / `#[derive(Tune)]` resource, or receiving an agent `present_tuners` prompt) opens a compact `sgl_2d::ui` drawer of `number_field`, checkbox, and color controls.
  - Drag-scrubbing updates live memory immediately at 60 FPS (`ephemeral: true`, highlighted with an amber dot).
  - Clicking **Commit to Source** (or asking the agent to commit) rewrites the owning `.ron` field or Rust `const` / `Default` literal span on disk and clears the ephemeral dirty flag; **Revert** restores the disk value.
- **DIR-7 — Optional `AgentView` Picture-in-Picture.** When an agent actively moves `AgentView`, a toggleable `240×135` corner inset lets the human watch where the agent is looking without losing control of `PlayerView` / `DirectorView`.

## MCP Capabilities & Agent Tool Suite

Tools take an optional `target` (`"live"` / process ID, or a `fork_id` from `fork_world`), defaulting to the active authoritative process. There are no file-editing tools in MCP (`D-10`: coding agents edit the repository directly).

### 1. Lifecycle & Compilation (`mycelium-dev`)
- **AGT-1 — Process & export lifecycle:** `list_processes`, `start_process(role, name?)`, `stop_process`, `restart_process`, `read_logs(process?, tail?, errors_only?)`, and `export_game(target: "native" | "macos-app" | "web" | "server")`.
- **AGT-2 — `build_status`:** Latest `dev-hot` `game-logic` build generation, compile duration, `.ron`/`.wgsl`/asset reload summary, active `rustc` or content errors (`file:line:col` + compiler hints), and recent runtime panics/diagnostics.

### 2. Human-Agent Shared Context & Schema Introspection
- **AGT-3 — `get_director_focus`:** Returns the human's current mode (`Play` vs `Director`), camera eye/forward/frustum/chunk, play/pause/rewind tick, every active `@pin`, `@zone`, and `@clip` bookmark (with resolved `EntityId`, components, `Lineage`, coordinates, and thumbnail path), and any uncommitted `#[tune]` values.
- **AGT-4 — `describe_schemas` & `present_tuners`:** `describe_schemas(filter?)` lists registered `Component`, `Event`, `Tune` resource, `ProcGenStage`, `Prefab`, `Region`, and tactical action schemas with fields, types, defaults, and flags; `present_tuners(fields[])` opens specific `#[tune]` sliders in the human's Director HUD, and `commit_tuners()` writes current live values to disk.

### 3. World Inspection, Causal Trace, & Spatial Queries
- **AGT-5 — ECS & causal trace queries:**
  - `query_entities(components?, without?, name?, lineage?, near?: { pos | pin, radius }, limit?)`
  - `inspect_entity(entity | pin)`: All component fields, hierarchy, world transform, velocity, AABB, `Lineage`, and recent causal trace entries.
  - `read_trace(entity?, component?, event?, system?, since_tick?, limit?)`: Queries the causal trace ring (`ECS-12`).
- **AGT-6 — `spatial_query` & `patch_world`:**
  - `spatial_query`: Batch `raycast`, `sweep_capsule`, `ground_under`, `overlap_sphere`, `nav_path(from, to)`, and `line_of_sight` against the live or forked world.
  - `patch_world`: Ephemeral live mutations (`spawn_prefab`, `despawn`, `set_component`, `teleport`, `set_time_scale`) for rapid hypothesis testing before committing changes to `.rs`/`.ron`.

### 4. Multimodal Semantic Vision, Automated Spatial QA, & Video/Audio Capture
- **AGT-7 — `observe_view` & `pick_pixel`:**
  - `observe_view`: Moves `AgentView` (`pose: { eye, look_at, fov_y } | { orbit: entity | pin, distance, yaw, pitch } | { preset: "turntable_4" | "ortho_top_map" }`), renders offscreen without disturbing `PlayerView` (`REN-11`), and returns PNG path(s) for requested channels (`rgb`, `annotated`, `depth`, `normal`, `segmentation`) plus visible entity summary.
  - `pick_pixel(x, y, view?: "agent" | "director")`: Exact `(EntityId, WorldPos, normal, material, Lineage)` at image coordinates (`REN-12`).
- **AGT-8 — `audit_region(bounds: "@zone_1" | { center, radius } | { chunks })`:** Automated deterministic QA check returning structured pass/fail diagnostics with offending `EntityId`, `Lineage`, and coordinates:
  1. **Floating geometry:** Static non-flying props whose lowest support point sits `> 0.02 m` above `ground_under` / supporting surface.
  2. **Solid penetration / clipping:** Unintended overlapping solid static colliders (`penetration > 0.05 m`).
  3. **Coplanar Z-fighting:** Overlapping static mesh faces with parallel normals within `< 0.002 m` depth separation.
  4. **NavMesh defects:** Disconnected walkable islands, unreachable interactables/doors, or blocked choke points narrower than `NavAgentProfile::radius`.
  5. **Visual & GPU health:** Pitch-black unlit pockets, clipped auto-exposure blowout, shadow-atlas overflow (`View::local_shadow_stats`), triangle/draw counts (`View::geometry_stats`), and per-stage GPU frame times (`sgl_3d::timing::GpuTiming`).
  - `capture_clip(target?, camera, duration_ticks, sequence? | probe?, fps?, include_audio?)`: Renders deterministic fixed-`dt` `.mp4` + keyframe contact-sheet `.png` + `AudioTelemetry` + GPU timing summary (`CAP-5`, `CAP-6`).

### 5. Forked Hyper-Time Simulation, Autonomous Play, & Replay Tapes (`D-23`)
- **AGT-9 — `fork_world` & `step_sim`:**
  - `fork_world(from: "live" | "rewind:<ticks_ago>" | "clip:<@clip>" | "fresh_seed:<u64>", name?) -> fork_id`: Creates an isolated `<1 ms` CoW headless `SimWorld` in `mycelium-dev` (or child worker) without pausing the human's window (`ECS-8`).
  - `step_sim(target, ticks, watchpoints?)`: Advances `ticks` (`1..=100_000`; runs at `100×–1,000×` real-time on headless forks, or frame-paced in the live window), halting early with exact tick and trace if any typed `watchpoint` predicate (`{ entity | component, field, op: "<" | "==" | "changed" | ..., value }`) or panic fires.
- **AGT-10 — `run_sequence(target, steps[], watchpoints?, capture_clip?)`:** Zero-compile 60 Hz closed-loop tactical controller executing sequences of:
  - `MoveTo { target: WorldPos | "@pin" | EntityId, arrival_radius, sprint?, timeout_ticks }` (NavMesh + `Mover` driven),
  - `LookAt { target }`, `HoldAction { action, ticks, value? }`, `TapAction { action }`, `Interact { target }`, `WaitTicks(n)`, `WaitUntil(predicate)`, `Assert(predicate)`.
- **AGT-11 — `run_probe` & `sim_batch`:** Executes a compiled Rust `#[mycelium::probe]` bot/scenario function from `game-logic` (single run or parallel multi-core Monte Carlo sweep returning aggregated JSON metrics, failure seeds, and `.tape.ron` repros).
- **AGT-12 — `save_tape` & `replay_tape`:** Saves (`from: "@clip" | fork_id`) or replays (`verify_digests: true`) deterministic `.tape.ron` regression files (`(world_seed | base_snapshot, tick_inputs, checkpoint_digests)`), integrated directly with `myce test`.

## Acceptance

- While a human flies around chunk `(0, 0, 0)` at 60 FPS, an agent calls `fork_world`, runs `10,000` ticks of a combat probe in `<200 ms`, moves `AgentView` to chunk `(2, 0, -3)` to take an `annotated` capture and run `audit_region`, and edits a `.rs` system — all without moving the human's camera, dropping the MCP session, or blocking keyboard input (`DEV-1`, `DIR-1`, `REN-11`, `ECS-8`).
- Clicking a procedurally scattered tree in Director Mode drops `@1`; `get_director_focus` returns the exact `ChunkCoord`, world position, and `Lineage::ProcGen` stage/rule that placed it (`DIR-4`, `WORLD-5`).
- Placing a crate `0.25 m` above the floor causes `audit_region` to report a `FloatingProp` lint naming that crate's `EntityId`, `0.25 m` gap, and `.prefab.ron` / `.region.ron` source (`AGT-8`).
- Saving a 5-second rewind bookmark `@clip_1` to `tapes/repro.tape.ron`, editing `game-logic`, and calling `replay_tape` deterministically replays the exact player inputs against the new code (`DIR-5`, `AGT-12`).
