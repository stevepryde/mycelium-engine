# Mycelium Engine

An AI-first Rust game engine built on [SGL](https://github.com/stevepryde/sgl) (`0.16+`), designed for large 3D and 2D games authored by AI coding agents while the game runs.

## Core Design

- **100% Safe Rust + RON + WGSL (`#![forbid(unsafe_code)]`):** No embedded scripting language. Gameplay systems, procedural world generators, and custom playtest bots are written in strongly-typed Rust (`crates/game-logic`), giving AI agents `<0.5 s` `rustc` verification across 100k+ LoC and native multithreaded SoA performance.
- **Live Sub-Second Dev Loop:** The engine host process owns the window, `wgpu` device, `sgl_3d::Scene`, audio, network sessions, and **64 KiB Copy-on-Write (CoW) columnar ECS pages**. In development (`myce dev`), `game-logic` hot-compiles in the background as a thin `cdylib` (`~200–450 ms`) and swaps atomically between ticks with 3-way schema migration and `catch_unwind` panic rollback; `.ron` data, spatial stamps, and `.wgsl` shaders hot-patch in `0–5 ms`. On export, `game-logic` links statically into standalone native, macOS `.app`, headless server, and browser (`wasm32` + WebGPU) builds.
- **Large & Procedural Worlds First:** Chunked `(ChunkCoord, LocalPos)` spatial model (`32 m` chunks) with automatic `sgl_3d::Scene::move_origin` floating origin, deterministic **`ProcGen ⊕ Spatial Region Stamps ⊕ Dynamic Entities`** chunk evaluation, background `PreparedModel` streaming, partitioned per-chunk `sgl-physics` collision worlds, and automatic off-thread tiled NavMesh + HPA\* pathfinding.
- **Director Mode** pauses local play with `Tab`. Click an object to send a request or save a note or rule. Inspect the last minute of play without changing the live world. Humans and agents share `world.annotations.json` and commit it with the game. Press `F1` for controls.
- **Multimodal Agent Superpowers:** An immortal out-of-process MCP supervisor (`mycelium-dev`) gives agents an independent offscreen `AgentView` camera (rendered in the same `sgl_3d::Renderer::render` pass without hijacking the human's view), stall-free triple-buffered GPU captures (RGB, Annotated `@id` Overlay, Depth, Normal, `SourceId` picking), `audit_region` spatial/NavMesh/lighting/GPU QA lints, `<1 ms` CoW headless `fork_world` simulations running at `100×–1,000×` real-time, closed-loop NavMesh tactical bots, deterministic `.tape.ron` regression replays, and fixed-`dt` MP4 + offline spatial PCM audio capture.

## Set up Mycelium

From the engine checkout, install the CLI and link the optional global Codex skill. The link keeps the skill in sync with this checkout.

```sh
cargo install --path bins/myce --locked
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills"
ln -s "$PWD/skills/mycelium" "${CODEX_HOME:-$HOME/.codex}/skills/"
```

In a new agent session, ask **$mycelium create a game in this folder**. The CLI also works independently.

- `myce new <folder>` creates a game in a new or empty folder. A locally installed CLI uses its engine checkout when available. Use `--engine <path>` to select another checkout.
- `myce init` sets up an existing repository. With no game present, it adds the starter and leaves unrelated files in place. Creation supports `--2d`, `--port <n>` and `--engine <path>`. If the project already has a different Cargo workspace, choose a dedicated game folder.
- In a game with `engine.ron`, `myce init` refreshes the Mycelium section of `AGENTS.md` and the local MCP endpoint. It adds missing Claude instructions, ignore entries and the annotations file. Existing annotations, source files, dependencies and game configuration stay intact. Keep custom instructions outside the marked section. Unmarked legacy text stays yours.
- After an engine update, reinstall the CLI and run `myce init` in each game you want to refresh. Review and commit the resulting changes with that game.

## Start a game session

From a game folder, run `myce dev` or just `myce`. The game's own dev shell starts a background host, opens the native window and watches for edits. In a T3 game thread, ask **Start the game** to connect Director to that thread. Ask **Inspect what I'm looking at**, **Playtest this level** or **Process my Director queue** while working. Use **Finish the session** to have the agent review, test and commit the work with the world's notes and rules, then shut down.

- `myce dev --web` builds and opens the browser game. Add `--no-open` to print the URL without opening it.
- `myce dev --host-only` starts just the MCP host. Use `--port <n>` on startup to override the game's port.
- `myce status` shows the current checkout's processes, agent, instruction and queue.
- `myce stop` shuts down this checkout's session. It leaves source files and Git alone.

Running the same command again reuses the host and connected game. Outside T3 you can still save notes, rules and instructions. Start from the game thread to attach it, then explicitly retry any offline instructions.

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
