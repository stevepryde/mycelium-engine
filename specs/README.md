# Mycelium Engine Specifications

Mycelium Engine is an AI-first Rust game engine built on [SGL](https://github.com/stevepryde/sgl) (`0.20+`). AI coding agents author all gameplay Rust, procedural generators, WGSL shaders, and RON data while the game runs; the human steers from inside the live game window via Director Mode (`@pin` / `@zone` spatial deixis, 60-second rewind, and `#[tune]` feel sliders).

Every boundary has one owning contract below. Keep requirement and decision identifiers stable when amending specs.

## Specification Index

| Boundary | Contract | Key Identifiers |
| --- | --- | --- |
| Crate DAG, safety boundary, Cargo profiles, threading, and budgets | [Architecture](architecture.md) | `ARCH-1`..`ARCH-12` |
| Columnar CoW ECS, Pod/Arena components, `cdylib`/`rlib` hot-reload, rollback, rewind, forks, and causal trace | [ECS and Hot Reload](ecs-and-hot-reload.md) | `ECS-1`..`ECS-12`, `HOT-1`..`HOT-5` |
| Chunked large-world coordinates, `ProcGen ⊕ Stamps` stack, prefabs, partitioned `sgl-physics`, and tiled NavMesh | [World and Procedural Generation](world-and-procgen.md) | `WORLD-1`..`WORLD-5`, `PG-1`..`PG-4`, `PHYS-1`..`PHYS-6`, `NAV-1`..`NAV-3` |
| SGL3D/SGL2D bridge, floating origin, multi-view `AgentView`, triple-buffered GPU readback, offline PCM audio, and MP4 capture | [Rendering and Media](rendering-and-media.md) | `REN-1`..`REN-12`, `CAP-1`..`CAP-6` |
| Out-of-process `mycelium-dev` MCP host, Director Mode (`@pin`/`@zone`, rewind, `#[tune]`), `audit_region`, forks, and autonomous play | [Director and Agent Loop](director-and-agent.md) | `DEV-1`..`DEV-4`, `DIR-1`..`DIR-7`, `AGT-1`..`AGT-12` |
| `standalone` / `server` / `client` roles, `sgl-core::prediction`, and chunk-AOI quantized replication over `sgl-net` | [Multiplayer](multiplayer.md) | `NET-1`..`NET-10` |
| Game repository structure, `myce` CLI, automated asset daemon, `game.bundle`, licence notices, and release exports | [Projects and Export](projects-and-export.md) | `PROJ-1`..`PROJ-8` |
| Durable architectural decisions and rationale | [Decisions](decisions.md) | `D-1`..`D-28` |

---

## Implementation Roadmap (Optimal Build Order)

Implementing agents should build the workspace in four strictly ordered phases so every phase produces a tested, runnable vertical slice with no throwaway scaffolding.

### Upstream SGL Prerequisites (`~/projects/sgl`, per `D-26`)
Land three small, game-independent additions in SGL alongside Phases 2–3 (none block Phase 1):
1. **`sgl-3d` opt-in `View` picking/depth attachment**: Per-`View` `Rg32Uint` `(instance_id, primitive_id)` + linear depth target and async readback helper available without enabling global `feature = "diagnostics"` upload/build counters (`REN-12`, `CAP-1`).
2. **`sgl-audio` offline PCM mixer (`AudioEngine::offline`)**: Deterministic `render_pcm(&mut [f32])` over decoded clips using `sgl_audio::spatialize` so headless simulations and video captures mix exact audio tracks and telemetry without hardware sinks (`CAP-5`).
3. **`sgl-physics` `HeightField` active-edge seam smoothing**: Port `TriangleSet`'s 5° active-edge classification to `HeightField` cell diagonals so `move_and_slide` capsules glide cleanly across compact terrain heightfields (`PHYS-2`).

### Phase 1 — Core ECS, Rust `cdylib` Hot-Reload, & Immortal MCP Supervisor
- **Crates:** `mycelium-api`, `mycelium-schema`, `mycelium-ecs`, `mycelium-loader`, `mycelium-protocol`, `mycelium-dev`, `mycelium-engine` (headless + minimal window shell), `bins/myce`.
- **Deliverables:**
  - 64 KiB CoW page-backed columnar archetype ECS (`ECS-1`..`ECS-12`), host `Arena` (`SymbolId`/`BlobId`), `#[derive(Component, Tune, Event)]`, `BLAKE3` canonical world digest, and causal trace ring.
  - Dual-linkage `LogicVTable` (`cdylib` under `dev-hot`, static `rlib` in release/WASM), 3-way schema migration, `catch_unwind` page rollback, and watchdog recovery (`HOT-1`..`HOT-5`).
  - `mycelium-dev` MCP HTTP server + loopback WebSocket control channel, background `cargo build` watcher, process supervision, `<1 ms` `fork_world` headless runner, and `.tape.ron` replay tests (`DEV-1`..`DEV-4`, `AGT-1`, `AGT-2`, `AGT-9`, `AGT-12`).
- **Exit Gate:** Editing a Rust system and component struct in a running game hot-swaps in `<450 ms`, migrates live entity state without closing the window, rolls back cleanly on an injected `panic!()`, and exports a static native + `wasm32` binary with zero dev symbols.

### Phase 2 — Chunked World, `ProcGen ⊕ Stamps`, Physics, NavMesh, & SGL3D Presentation
- **Crates:** `mycelium-world`, `mycelium-sim`, `mycelium-render`.
- **Deliverables:**
  - `(ChunkCoord, LocalPos)` coordinate space, streaming chunk state machine, `ProcGen ⊕ .region.ron Stamps ⊕ Entities` evaluation stack, and `.prefab.ron` `key`-matched live patching with `Lineage` tracking (`WORLD-1`..`WORLD-5`, `PG-1`..`PG-4`).
  - Partitioned per-chunk `sgl_physics::TriangleSet`/`HeightField` + `ColliderSet` broadphase, built-in 3D/2D `Mover` system, optional `physics-rigid` (`rapier3d`), and off-thread tiled NavMesh + HPA\* + crowd steering (`PHYS-1`..`PHYS-6`, `NAV-1`..`NAV-3`).
  - SGL3D + SGL2D renderer bridge: chunk-aligned `Scene::move_origin`, `16 chunks / 8 MiB` frame upload budget, `Mobility::Static` default, dirty-checked `Pose` + `SpringBones`, 4-cascade DDGI scrolling, background `Renderer::compile` workers, hot-swappable `.wgsl` shaders, and `sgl-audio` spatial playback (`REN-1`..`REN-10`, `CAP-4`).
- **Exit Gate:** A multi-kilometre procedural 3D terrain streams and remeshes live edits at 60 FPS with zero steady-state heap allocations, bit-identical native/WASM physics digests, automatic NavMesh pathfinding, and zero floating-origin shadow/TAA resets.

### Phase 3 — Director Mode (`@pin`/`@zone`) & Multimodal Agent Superpowers
- **Crates:** `mycelium-director`, media/capture & QA extensions in `mycelium-render`, `mycelium-world`, and `mycelium-dev`.
- **Deliverables:**
  - `Tab`-toggled Director Mode (`sgl_2d::ui` + `Overlay` + `sgl-3d` outlines): God-mode flycam, hybrid 3D ray + GPU `SourceId` picking, `@pin` / `@zone` spatial deixis with source `Lineage`, 60-second CoW rewind scrubber, `#[tune]` drawer with commit-to-source writer, and `AgentView` PiP (`DIR-1`..`DIR-7`).
  - Independent offscreen `AgentView` in single-pass `Renderer::render`, persistent triple-buffered `MAP_READ` capture ring (RGB, Annotated `@id` Overlay, Depth, Normal, `SourceId`), `audit_region` automated geometric/navmesh/lighting/GPU QA, tactical JSON action/watchpoint runner, deterministic fixed-`dt` MP4/WebM + offline PCM audio recorder, and automated GLB/KTX2/LOD asset daemon (`REN-11`, `REN-12`, `CAP-1`..`CAP-6`, `AGT-3`..`AGT-11`, `PROJ-3`..`PROJ-5`).
- **Exit Gate:** Human pins a floating prop `@1` and paints `@zone_1` in God Mode; an agent reads `get_director_focus`, inspects via `AgentView` without moving the human's camera, fixes the region/generator, passes `audit_region` with zero lints, autonomously navigates a bot across the edited area, and records a verified MP4 + audio telemetry clip.

### Phase 4 — Predicted Chunk-AOI Multiplayer & Production Export Pipeline
- **Crates:** Multiplayer netcode modules in `mycelium-sim` / `mycelium-engine`, full `myce export` targets in `mycelium-dev` and `bins/myce`.
- **Deliverables:**
  - `standalone`, `server`, and `client` runtime roles; `sgl_core::prediction::Predictor` local movement replay + `SnapshotBuffer::insert_recent` remote interpolation; chunk-based AOI interest management and quantized delta baselines over `sgl-net` UDP + WebSocket (`NET-1`..`NET-10`).
  - Complete `myce export native | macos-app | web | server` packaging `game.bundle` and combined `THIRD_PARTY_NOTICES.txt` (`PROJ-6`..`PROJ-8`).
- **Exit Gate:** A native UDP client and a browser WebGPU WebSocket client share a streamed 3D session of 100+ moving entities and >32 simulated players under `sgl-net`'s `SimulatedNetwork` (latency + packet loss) with zero prediction desyncs and verified standalone exports across all four targets.
