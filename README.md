# Mycelium Engine

An AI-first Rust game engine built on [SGL](https://github.com/stevepryde/sgl) (`0.16+`), designed for large 3D and 2D games authored by AI coding agents while the game runs.

## Core Design

- **100% Safe Rust + RON + WGSL (`#![forbid(unsafe_code)]`):** No embedded scripting language. Gameplay systems, procedural world generators, and custom playtest bots are written in strongly-typed Rust (`crates/game-logic`), giving AI agents `<0.5 s` `rustc` verification across 100k+ LoC and native multithreaded SoA performance.
- **Live Sub-Second Dev Loop:** The engine host process owns the window, `wgpu` device, `sgl_3d::Scene`, audio, network sessions, and **64 KiB Copy-on-Write (CoW) columnar ECS pages**. In development (`myce dev`), `game-logic` hot-compiles in the background as a thin `cdylib` (`~200–450 ms`) and swaps atomically between ticks with 3-way schema migration and `catch_unwind` panic rollback; `.ron` data, spatial stamps, and `.wgsl` shaders hot-patch in `0–5 ms`. On export, `game-logic` links statically into standalone native, macOS `.app`, headless server, and browser (`wasm32` + WebGPU) builds.
- **Large & Procedural Worlds First:** Chunked `(ChunkCoord, LocalPos)` spatial model (`32 m` chunks) with automatic `sgl_3d::Scene::move_origin` floating origin, deterministic **`ProcGen ⊕ Spatial Region Stamps ⊕ Dynamic Entities`** chunk evaluation, background `PreparedModel` streaming, partitioned per-chunk `sgl-physics` collision worlds, and automatic off-thread tiled NavMesh + HPA\* pathfinding.
- **In-Game Director Mode (No Traditional Editor):** Press `Tab` in development builds to enter God-Mode flycam, drop 3D spatial anchors (`@1`, `@zone_1`) highlighted with `sgl-3d` outlines and automatic source-file/procgen `Lineage` resolution, scrub a 60-second continuous rewind bar, or tweak `#[tune]` feel sliders that commit back to source files.
- **Multimodal Agent Superpowers:** An immortal out-of-process MCP supervisor (`mycelium-dev`) gives agents an independent offscreen `AgentView` camera (rendered in the same `sgl_3d::Renderer::render` pass without hijacking the human's view), stall-free triple-buffered GPU captures (RGB, Annotated `@id` Overlay, Depth, Normal, `SourceId` picking), `audit_region` spatial/NavMesh/lighting/GPU QA lints, `<1 ms` CoW headless `fork_world` simulations running at `100×–1,000×` real-time, closed-loop NavMesh tactical bots, deterministic `.tape.ron` regression replays, and fixed-`dt` MP4 + offline spatial PCM audio capture.

## Start Here

- **Implementing or modifying the engine:** Read [AGENTS.md](AGENTS.md) and the [Specification Index & 4-Phase Roadmap](specs/README.md).
- **Specifications:**
  - [specs/architecture.md](specs/architecture.md) — Crate DAG, `#![forbid(unsafe_code)]` boundary, Cargo profiles, threading, and performance budgets.
  - [specs/ecs-and-hot-reload.md](specs/ecs-and-hot-reload.md) — 64 KiB CoW archetype ECS, Pod/Arena components, `cdylib`/`rlib` hot-swap, rollback, 60s rewind, and forks.
  - [specs/world-and-procgen.md](specs/world-and-procgen.md) — Chunked coordinates, `ProcGen ⊕ Stamps` stack, prefabs, `Lineage`, partitioned `sgl-physics`, and tiled NavMesh.
  - [specs/rendering-and-media.md](specs/rendering-and-media.md) — SGL3D/SGL2D bridge, floating origin, multi-view `AgentView`, triple-buffered GPU readback, offline PCM audio, and MP4 capture.
  - [specs/director-and-agent.md](specs/director-and-agent.md) — `mycelium-dev` MCP host, Director Mode (`@pin`/`@zone`, rewind, `#[tune]`), `audit_region`, forks, and autonomous playtesting.
  - [specs/multiplayer.md](specs/multiplayer.md) — `standalone` / `server` / `client` roles, `sgl-core::prediction`, and chunk-AOI quantized delta replication over `sgl-net`.
  - [specs/projects-and-export.md](specs/projects-and-export.md) — Game repository layout, `myce` CLI, automated GLB/KTX2/LOD asset daemon, `game.bundle`, and release targets.
  - [specs/decisions.md](specs/decisions.md) — Durable architectural decisions (`D-1`..`D-28`) and rationale.
