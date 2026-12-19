# MCP Tools & Director Mode Reference

`mycelium-dev` serves a streamable HTTP MCP endpoint at `http://127.0.0.1:<mcp_port>/mcp` (written to `.mcp.json` by `myce new` / `myce init`). Every MCP tool call automatically synchronizes pending file edits and hot-reloads before executing.

All forwarded game tools accept an optional `process` parameter (from `list_processes`; defaults to the sole running process) and, where applicable, a `target` parameter (a `fork_id` from `fork_world`; defaults to the live world).

## MCP Tool Catalogue

### 1. Host Supervision & Build Status
| Tool | Key Arguments | Purpose |
| --- | --- | --- |
| `list_processes` | *(none)* | List configured `engine.ron` roles and active processes (`id`, `role`, `state`, `pid`, `connected`, `url`). |
| `start_process` | `role` *(required)*, `name`, `director_thread` | Build and launch a supervised process (`standalone`, `server`, `client`, `web`). |
| `stop_process` | `process` | Stop a running process while preserving its captured logs. |
| `restart_process` | `process` | Rebuild and restart under the same process id and data directory. |
| `build_status` | *(none)* | Latest `dev-hot` compile generation, duration, `.ron`/`.wgsl`/asset reload summary, `rustc` diagnostics, and recent panics. |
| `read_logs` | `process`, `tail` *(default 200)*, `errors_only` | Read the 2,000-line stdout/stderr + game log ring buffer. |
| `export_game` | `target` (`native` \| `macos-app` \| `web` \| `server`) | Build a release export into `export/<target>/`. |

### 2. Shared Annotations (`world.annotations.json`, Works Offline)
| Tool | Key Arguments | Purpose |
| --- | --- | --- |
| `list_annotations` | `id`, `kind` (`note`\|`rule`\|`instruction`), `status` (`saved`\|`queued`\|`working`\|`needs_input`\|`ready`\|`resolved`), `entity`, `pin`, `lineage`, `near` (`{pos, radius}`) | Read saved rules, notes, and instructions. Prefer `lineage` over `entity` across sessions. |
| `add_annotation` | `text` *(required)*, `kind` (`note`\|`rule`), `from`, `entity`, `pos`, `pin`, `zone`, `clip` | Save an agent-authored note or rule; omit anchors for a world-wide entry. |
| `update_annotation` | `id` *(required)*, `revision`, `reply`, `text`, `status` (`working`\|`needs_input`\|`ready`) | Report progress/replies on human instructions or edit an agent note/rule (include `revision`). Humans accept/resolve results. |
| `delete_annotation` | `id` *(required)*, `revision` *(required)* | Delete an agent-authored note or rule at its current revision. |

### 3. Director Context, Introspection & Live Tuning
| Tool | Key Arguments | Purpose |
| --- | --- | --- |
| `get_director_focus` | *(none)* | Read active mode, camera chunk/pose, inspected tick, `@pin`s, `@zone`s, `@clip` bookmarks, relevant annotations, and dirty `#[tune]` values. |
| `describe_schemas` | `filter` | List registered components, events, tuners, procgen stages, probes, prefabs, and regions with fields and defaults. |
| `query_entities` | `target`, `components`, `without`, `name`, `lineage`, `near`, `limit` | Search entities in the live world or a fork. |
| `inspect_entity` | `target`, `entity` *(u64)* or `pin` *(e.g. `"@1"`)* | Full component values, hierarchy, transform, velocity, AABB, `Lineage`, and recent causal trace. |
| `read_trace` | `target`, `entity`, `component`, `event`, `system`, `kind`, `since_tick`, `limit` | Inspect recent spawns, despawns, events, panics, and component mutations. |
| `spatial_query` | `target`, `kind` (`raycast3d`\|`cast_sphere3d`\|`sweep_capsule`\|`ground_under`\|`overlap_sphere`\|`nav_path`\|`line_of_sight`), `params`, or `queries` *(batch)* | Run physics or NavMesh queries against the live world or a fork. |
| `present_tuners` | `fields` *(required, `["slug.field"]`)* | Open specific `#[tune]` sliders in the Director drawer. |
| `commit_tuners` | *(none)* | Write dirty live `#[tune]` values back to their `.ron` or `.rs` source files. |
| `patch_world` | `target`, `op` (`spawn`\|`despawn`\|`set_component`\|`teleport`\|`set_tuner`\|`set_time_scale`\|`pause`\|`resume`), `entity`, `component`, `tuner`, `fields`, `prefab`, `time_scale` | Ephemeral runtime edits to test hypotheses without changing files on disk. |

**Common parameter shapes:**
- `patch_world`: `teleport` updates `world_transform3d` via `fields` (e.g. `{"chunk": [0,0,0], "local_position": [x,y,z]}`), not a `to` field; `spawn` accepts `pos: [x,y,z]` / `chunk: [x,y,z]` with `prefab`, or `name` when spawning a bare entity without `prefab`.
- `spatial_query` `params`: `raycast3d` uses `origin`, `dir`, `max_dist`; `line_of_sight` uses `from`, `to`; `nav_path` uses `start`, `goal`; `ground_under` / `overlap_sphere` use `chunk`, `local`, `radius`. Point arguments accept `[x,y,z]`, `"@1"`, or `{"chunk": [x,y,z], "local": [x,y,z]}`.

### 4. Offscreen Visuals, QA Audits & Media Capture
| Tool | Key Arguments | Purpose |
| --- | --- | --- |
| `observe_view` | `target`, camera (`pose`\|`orbit`\|`eye`+`look_at`\|`pin`\|`zone`), `width`/`height` *(64..=2048, default 384)*, `preset` (`single`\|`turntable_4`\|`ortho_top_map`\|`before_after`), `annotated`, `include_hud`, `channels` (`rgb`\|`annotated`\|`depth`\|`normal`\|`segmentation`) | Render an independent offscreen `AgentView` without moving the human's camera. `orbit` takes `{"pin"\|"entity"\|"center", "distance", "yaw_deg", "pitch_deg"}`. |
| `pick_pixel` | `target`, `x`, `y` *(required)*, `width`, `height`, `view` (`agent`\|`director`) | Resolve exact `EntityId`, `WorldPos`, normal, material, and `Lineage` at a pixel. |
| `audit_region` | `target`, `bounds` (`"@zone_1"`, `{center, radius}`, or `{chunks: [min, max]}`), or `zone` / `center_chunk` + `radius_chunks` | Detect floating props, solid penetrations, coplanar z-fighting, disconnected NavMesh islands, and exposure extremes. |
| `capture_clip` | `target`, `duration_ticks` *(required, 1..=3600)*, `camera`, `width`/`height` *(runtime default 256×144)*, `fps` *(default 30)*, `include_audio` *(default true)*, `probe`, `sequence` | Record fixed-`dt` contact sheet, offline WAV/audio telemetry, and MP4 (when `ffmpeg` is on `PATH`). Native calls without `target` run on a background snapshot; pass `target: <fork_id>` to advance a fork or `target: "live"` to step the live game. |

### 5. Isolated Forks, Playtesting & Regression Tapes
| Tool | Key Arguments | Purpose |
| --- | --- | --- |
| `fork_world` | `from` (`live` \| `director` \| `tick:<n>` \| `rewind:<n>` \| `clip:<name>` \| `fresh_seed:<u64>`), `name` | Clone an isolated `<1 ms` CoW fork. Expires after 5 idle minutes, disconnect, hot-swap, or tool error. |
| `dispose_fork` | `target` *(required `fork_id`)* | Destroy a fork and discard its state. Always call when done or on error. |
| `step_sim` | `target`, `ticks` *(1..=100000)*, `watchpoints` | Advance ticks (100×–1,000× real-time on forks), stopping early on watchpoint match or panic. |
| `run_sequence` | `target`, `steps` *(required)*, `watchpoints`, `capture_clip` | Run a zero-compile 60 Hz tactical script (see schema below). |
| `run_probe` | `target`, `probe` *(required slug)*, `max_ticks` *(default 600)* | Run a compiled Rust `ProbeDescriptor` bot and return its `ProbeOutcome`. |
| `sim_batch` | `probe` *(required)*, `seeds` *(required `[u64]`)*, `max_ticks` *(default 1200)* | Run a probe across many seeds in parallel headless forks. |
| `save_tape` | `path` *(required)*, `from` *(default `live`)* | Save a deterministic `.tape.ron` input + `BLAKE3` digest checkpoint file. |
| `replay_tape` | `path` *(required)*, `verify_digests` *(default true)* | Replay a `.tape.ron` in an isolated headless fork and verify every checkpoint digest. |

### `run_sequence` Step & Watchpoint Schemas

Each `steps` item uses `"step"` (`snake_case`) and `TargetRef` (`{"kind": "pin", "name": "@1"}`, `{"kind": "entity", "id": 42}`, or `{"kind": "world_pos", "chunk": [0,0,0], "local": [8.0, 1.0, 8.0]}`):
- `teleport`: `{ "step": "teleport", "entity": 42, "to": <TargetRef> }` (`entity` optional)
- `move_to`: `{ "step": "move_to", "to": <TargetRef>, "arrival_radius": 0.75, "sprint": false, "timeout_ticks": 600 }`
- `look_at`: `{ "step": "look_at", "target": <TargetRef> }`
- `hold_action`: `{ "step": "hold_action", "action": "jump", "ticks": 12, "value": 1.0 }`
- `tap_action`: `{ "step": "tap_action", "action": "interact" }`
- `interact`: `{ "step": "interact", "target": <TargetRef> }`
- `wait_ticks`: `{ "step": "wait_ticks", "ticks": 30 }`
- `wait_until`: `{ "step": "wait_until", "predicate": <WatchpointPredicate>, "timeout_ticks": 600 }`
- `assert`: `{ "step": "assert", "predicate": <WatchpointPredicate> }`

`WatchpointPredicate`: `{ "entity": null, "component": "player_move", "field": "grounded", "op": "eq", "value": true }` where `op` is `eq | ne | lt | le | gt | ge | changed`.

## Standard Agent Playbooks

- **Inspect what the human sees:** `list_processes` → `get_director_focus` → `inspect_entity` (for pins/lineage) → `observe_view` (extra angles without moving the human camera) or `pick_pixel(view: "director")`.
- **Safe playtest loop:** `fork_world(from: "director" | "live")` → `run_sequence` / `step_sim` / `run_probe` with `target: fork_id` → inspect results / `observe_view(target: fork_id)` → `dispose_fork(target: fork_id)`.
- **Handle a Director instruction:** Check `list_annotations` → `update_annotation(id, status: "working")` → implement & verify → `update_annotation(id, status: "ready", reply: "...")` (or `"needs_input"`).

## Director Mode Controls (In-Game Reference)

| Input | Action |
| --- | --- |
| `Tab` | Toggle Director Mode (pauses local play) |
| `F1` | Toggle in-game controls panel |
| `Click` / `Shift-click` | Select / add target pin |
| `Right mouse` (hold) | Look around with fly camera |
| `WASD` / `Q` `E` | Fly camera move / down & up (`Wheel` speed, `Shift` boost) |
| `F` / `F2` | Focus selection / open live `#[tune]` drawer |
| `Space` | Play or pause (live simulation at present, or replay in history) |
| `Left` / `Right` | Step 1 tick in history (`Shift` for 1 second) |
| `Enter` / `Shift-Enter` | Send instruction / new line |
| `Ctrl`/`Cmd + S` | Save note (`+ Shift` for rule) |
| `Delete` / `Ctrl`/`Cmd + Z` | Delete / undo |
| `Esc` / `H` | Cancel / hide controls |
