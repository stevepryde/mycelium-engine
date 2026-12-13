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
  - Reuse the checkout's supervised game on subsequent starts. Attach the invoking T3 thread while preserving game credentials. A running or waiting thread with active work or queued requests cannot be displaced. Thread and worktree identity are checked before delivery.
  - Director and the CLI show offline, connected, busy or needs input, the active instruction and the waiting count. An unavailable agent holds authorized unsent work in order until it returns. Never replay uncertain sends automatically or infer consent from saved annotations.
  - Keep the last working logic during failed builds. Apply successful edits to native games by hot swap and to web games by rebuilding and reloading after pending edits are saved. Recover a crashed or hung native process with its existing route and data directory. Suppress repeated failures within 30 seconds and respect deliberate stops and clean closes.
- **DEV-2 — Outbound Control Channel.** Supervised native processes (given `MYCELIUM_CONTROL_URL` and `MYCELIUM_PROCESS_ID`) and browser tabs (`?control=ws://...&process=<id>`, strictly `Origin`-checked against the dev host's loopback web listener) connect *out* to `mycelium-dev` and exchange `Hello` / `Welcome` verifying exact `PROTOCOL_VERSION` and `ENGINE_VERSION`.
- **DEV-3 — Edit-Before-Tool Ordering.** Every MCP tool call immediately flushes file-watcher diffs before dispatching:
  - If only `.ron`, `.wgsl`, or ready assets changed: `FilesChanged` precedes the tool request on the same ordered WebSocket so the tool call always observes the saved edit.
  - If `crates/game-logic/**/*.rs` changed: `mycelium-dev` awaits the in-flight `dev-hot` incremental compile (`~200–450 ms`) and delivers `SwapLogic` (or returns structured `rustc` compiler errors immediately if the build failed) so an agent never accidentally inspects stale code after editing `.rs` files.
- **DEV-4 — Process Topology & Isolated Save Slots.** `mycelium-dev` starts, stops, restarts, and collects logs (`2,000`-line ring + structured diagnostics) for multiple simultaneous roles (`standalone`, `server`, `client-1..N`, `web`, `web-client`), assigning each native process ID a durable `.mycelium/data/<id>/` directory.

## In-Game Director Mode (`mycelium-director`, `feature = "dev"`)

Compiled only when `feature = "dev"` is enabled (`D-11`). Drawn on the `sgl-2d` screen channel using `UiTheme::tools_dark()` and `sgl_2d::Overlay`, and **never included in `AgentView` captures or clean `PlayerView` gameplay screenshots**.

- **DIR-1 — Non-Intrusive Co-Play & Status Bar.** During normal play, zero chrome covers the screen except a subtle single-line bottom status pill shown *only* when simulation is paused, rewound, input-locked by an agent test, or holding a failed compile/reload count.
- **DIR-2 — Entry and camera.** Tab pauses local simulation, releases gameplay input, and detaches the camera. Exiting restores the previous pause state at the live tick. A multiplayer client cannot pause a remote server. Hold the right mouse button for captured mouse look at gameplay sensitivity. Fly with WASD and Q/E, use Shift to boost and the wheel to adjust speed. F focuses a target, F1 shows help, H hides controls and Esc dismisses the current interaction. The game HUD is hidden by default.
- **DIR-3 — Selection.** Preview one hit with a ring and an outline where available. A click selects that preview and opens a focused text box. Small motion retains the pressed target. Dragging in Select, camera movement, clicking controls, or cancelling a draft never drops a pin. Shift-click adds targets. Choose Area to draw a volume. Teleport is an explicit live action.
- **DIR-4 — World annotations (`D-10`, `D-12`).**
  - Enter submits a human instruction, Shift-Enter inserts a line break. Save note (Cmd/Ctrl-S) and Save rule (Cmd/Ctrl-Shift-S) store reference material without dispatching work. Saved targets receive pins or a zone, with coordinates, source lineage, tick, component and camera context where available. Use source and position to resolve targets across sessions. A numeric entity ID alone is temporary.
  - The project owns `world.annotations.json`. Read it before changing the world. Review and commit changes alongside related code at session end. Agent-authored notes and rules appear in Director. The host and native editor use atomic, revision-checked edits. Local captures and tapes in `.mycelium/` stay out of Git. Exports omit the development records and captures.
  - Annotations opens saved items, conversation and status, including queued instructions. Review the saved view and comparison, reply, retry or copy context for manual handoff. The supervisor can forward explicit human submissions to the matching T3 thread for this checkout. Opening a project, loading a file and adding a note never initiate a turn. Browser submissions require the supervised tab's launch proof in addition to the loopback origin check.
- **DIR-5 — Read-only history.** Drag the timeline to inspect recorded ticks from the last minute. Arrow keys step one tick or one second with Shift. Space plays or pauses the recording while inspecting history. At the live edge it controls the local simulation. Select clip marks a range for annotation and playback. The timeline shows events and annotations.
  - Reconstruct history and saved tapes in a separate world with its own simulation and spatial state. Latest and exit discard the preview. Playback stops at the end. No action resumes the game from a past tick. Tuning and teleport are unavailable in history. Use a disposable fork to experiment at the viewed tick.
- **DIR-6 — `#[tune]` Live Scrub Drawer with Commit-to-Source (`D-10`).**
  - Pressing `F2` or receiving an agent `present_tuners` prompt opens a compact `sgl_2d::ui` drawer of `number_field`, checkbox, and color controls.
  - Drag-scrubbing updates live memory immediately at 60 FPS (`ephemeral: true`, highlighted with an amber dot).
  - Clicking **Commit to Source** (or asking the agent to commit) rewrites the owning `.ron` field or Rust `const` / `Default` literal span on disk and clears the ephemeral dirty flag; **Revert** restores the disk value.
- **DIR-7 — Optional `AgentView` Picture-in-Picture.** When an agent actively moves `AgentView`, a toggleable `240×135` corner inset lets the human watch where the agent is looking without losing control of `PlayerView` / `DirectorView`.

## MCP Capabilities & Agent Tool Suite

Tools take an optional `target` (`"live"` / process ID, or a `fork_id` from `fork_world`), defaulting to the active authoritative process. Code changes are made in the repository. The annotation tools manage the shared project file even with the game closed.

### 1. Lifecycle & Compilation (`mycelium-dev`)
- **AGT-1 — Process & export lifecycle:** `list_processes`, `start_process(role, name?, director_thread?)`, `stop_process`, `restart_process`, `read_logs(process?, tail?, errors_only?)`, and `export_game(target: "native" | "macos-app" | "web" | "server")`.
- **AGT-2 — `build_status`:** Latest `dev-hot` `game-logic` build generation, compile duration, `.ron`/`.wgsl`/asset reload summary, active `rustc` or content errors (`file:line:col` + compiler hints), and recent runtime panics/diagnostics.

### 2. Human-Agent Shared Context & Schema Introspection
- **AGT-3 — `get_director_focus`:** Returns the human's current mode (`Play` vs `Director`), camera eye/forward/frustum/chunk, play/pause/rewind tick, every active `@pin`, `@zone`, and `@clip` bookmark (with resolved `EntityId`, components, `Lineage`, coordinates, and thumbnail path), and any uncommitted `#[tune]` values.
  - `list_annotations` filters records by ID, kind, status, pin, entity, lineage or proximity. `add_annotation` saves a note or rule on an existing record, entity, position, pin, zone, clip or the whole world. `update_annotation` posts replies, sets progress or revises agent-authored text. `delete_annotation` removes agent-authored reference material. Text edits and deletion require the current revision. The human accepts results.
  - Start the host in the game's T3 thread or specify `director_thread` at process launch. An unbound process retains instructions for manual handoff or retry. All windows bound to the same T3 thread share a first-in, first-out queue in the dev host. Each instruction is a separate turn. Before sending the next one, wait for the thread, its active child agents and background work. The agent can delegate independent parts of the current request and integrates the results. Only a reply to the matching pending question may go ahead of waiting work. Resume the queue once the question clears.
  - A repeated send of the same queued revision does not duplicate it. Recheck each revision before sending. Deleted and superseded requests never start. Submissions persist in the project file. Scheduling lasts for the host session. After a host restart or uncertain delivery, check the thread and explicitly retry unsent work. Never automatically dispatch instructions found on disk.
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
  - `fork_world(from: "live" | "director" | "tick:<n>" | "rewind:<ticks_ago>" | "clip:<@clip>" | "fresh_seed:<u64>", name?)` creates a temporary isolated simulation. The Director source uses the inspected world. Ordinary live tools still address the live world.
  - Native `capture_clip` requests without a target record a disposable snapshot of the current live tick. Explicit `target: "live"` requests retain live stepping and Director pause protections. Live observations and audits use detached snapshots. Only the resulting camera pose and picture-in-picture pixels return to the window.
  - Native control requests run isolated simulations, offscreen fork captures and encoding on a bounded pool. Independent forks can progress concurrently. Requests for one fork run in order. The live loop never waits for completion and still owns gameplay, the window and watchdog replies. Browser builds and direct synchronous engine calls keep their existing execution model.
  - Call `dispose_fork` when the experiment ends. Forks have no merge or write-back operation. They also expire after five idle minutes and are released on disconnect, invalidation or failed use.
  - `step_sim(target, ticks, watchpoints?)`: Advances `ticks` (`1..=100_000`; runs at `100×–1,000×` real-time on headless forks, or frame-paced in the live window), halting early with exact tick and trace if any typed `watchpoint` predicate (`{ entity | component, field, op: "<" | "==" | "changed" | ..., value }`) or panic fires.
- **AGT-10 — `run_sequence(target, steps[], watchpoints?, capture_clip?)`:** Zero-compile 60 Hz closed-loop tactical controller executing sequences of:
  - `MoveTo { target: WorldPos | "@pin" | EntityId, arrival_radius, sprint?, timeout_ticks }` (NavMesh + `Mover` driven),
  - `LookAt { target }`, `HoldAction { action, ticks, value? }`, `TapAction { action }`, `Interact { target }`, `WaitTicks(n)`, `WaitUntil(predicate)`, `Assert(predicate)`.
- **AGT-11 — `run_probe` & `sim_batch`:** Executes a compiled Rust `#[mycelium::probe]` bot/scenario function from `game-logic` (single run or parallel multi-core Monte Carlo sweep returning aggregated JSON metrics, failure seeds, and `.tape.ron` repros).
- **AGT-12 — `save_tape` & `replay_tape`:** Saves (`from: "@clip" | fork_id`) or replays (`verify_digests: true`) deterministic `.tape.ron` regression files (`(world_seed | base_snapshot, tick_inputs, checkpoint_digests)`), integrated directly with `myce test`.

## Acceptance

- While a human flies around chunk `(0, 0, 0)` at 60 FPS, an agent calls `fork_world`, runs `10,000` ticks of a combat probe in `<200 ms`, moves `AgentView` to chunk `(2, 0, -3)` to take an `annotated` capture and run `audit_region`, and edits a `.rs` system — all without moving the human's camera, dropping the MCP session, or blocking keyboard input (`DEV-1`, `DIR-1`, `REN-11`, `ECS-8`).
- Clicking a procedurally scattered tree and cancelling leaves no pin. Saving a rule creates `@1`. After restart, `get_director_focus` returns the exact `ChunkCoord`, world position, and `Lineage::ProcGen` stage/rule that placed it (`DIR-4`, `WORLD-5`).
- Placing a crate `0.25 m` above the floor causes `audit_region` to report a `FloatingProp` lint naming that crate's `EntityId`, `0.25 m` gap, and `.prefab.ron` / `.region.ron` source (`AGT-8`).
- Saving a 5-second rewind bookmark `@clip_1` to `tapes/repro.tape.ron`, editing `game-logic`, and calling `replay_tape` deterministically replays the exact player inputs against the new code (`DIR-5`, `AGT-12`).
