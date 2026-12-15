# Architecture

Mycelium Engine is a Rust game engine library and out-of-process MCP development supervisor built on [SGL](https://github.com/stevepryde/sgl) (`0.16+`). AI coding agents build and verify large 3D and 2D games in typed Rust, RON data, and WGSL shaders while the game runs (`D-1`, `D-3`), and export standalone native, browser (`wasm32` + WebGPU), and headless server executables (`D-25`, `D-27`).

## Crate DAG

Dependencies flow strictly downward. Cycles, upward imports, and heavy-crate leakage into `mycelium-api` are forbidden and must be guarded by an automated dependency-boundary check.

```text
                       ┌──────────────────────┐
                       │  sgl-core / physics  │
                       └──────────┬───────────┘
                                  ▼
                       ┌──────────────────────┐
                       │    mycelium-schema   │  (Pod types, SchemaDescriptor, hashes)
                       └──────────┬───────────┘
                                  ▼
                       ┌──────────────────────┐
                       │     mycelium-api     │◄─── linked by game's `crates/game-logic`
                       └──────────┬───────────┘     (NO wgpu, sgl-3d, sgl-2d, winit, tokio)
                                  ▼
                       ┌──────────────────────┐
                       │     mycelium-ecs     │  (64 KiB CoW pages, archetypes, arena, trace)
                       └──────────┬───────────┘
                                  ▼
                       ┌──────────────────────┐
                       │    mycelium-world    │  (Chunks, ProcGen ⊕ Stamps, physics, NavMesh)
                       └──────────┬───────────┘
                                  ▼
        ┌──────────────┬──────────┴───────────┬──────────────────┐
        ▼              ▼                      ▼                  ▼
┌───────────────┐ ┌──────────┐      ┌──────────────────┐ ┌───────────────┐
│mycelium-loader│ │ sgl-net  │      │ sgl-3d / 2d /    │ │mycelium-proto │
│(dev-hot dylib)│ └────┬─────┘      │ audio / input /  │ │(MCP + control │
└───────┬───────┘      │            │ webgpu           │ │ wire schema)  │
        │              ▼            └────────┬─────────┘ └───────┬───────┘
        └────────►┌──────────────┐           │                   │
                  │ mycelium-sim │           │                   │
                  └──────┬───────┘           │                   │
                         ├───────────────────┘                   │
                         ▼                                       │
                  ┌───────────────┐                              │
                  │mycelium-render│  (Multi-View, readback ring, │
                  └──────┬────────┘   audio/video capture)       │
                         ▼                                       │
                  ┌─────────────────┐                            │
                  │mycelium-director│◄───────────────────────────┤ (feature = "dev")
                  └──────┬──────────┘                            │
                         ▼                                       ▼
                  ┌───────────────┐                       ┌──────────────┐
                  │mycelium-engine│                       │ mycelium-dev │
                  │ (game facade) │                       │ (MCP host)   │
                  └───────────────┘                       └──────┬───────┘
                                                                 ▼
                                                          ┌──────────────┐
                                                          │  bins/myce   │
                                                          └──────────────┘
```

| Crate | Owns | Forbidden Dependencies |
| --- | --- | --- |
| `mycelium-schema` | `SchemaDescriptor`, `FieldType`, `TuneMeta`, stable FNV-64 / `BLAKE3` schema hashes, `#[repr(C)]` Pod/Arena layout rules, 3-way migration descriptors. | `wgpu`, `winit`, `tokio`, `sgl-3d`, `sgl-2d` |
| `mycelium-api` | Public surface imported by `game-logic`: `#[derive(Component, Tune, Event)]` proc-macros, typed `Query`/`Commands`/`Res` views, `ChunkGenCtx`, `Mover`/`SpatialQuery`/`NavQuery` traits, `BotCtx`, and `LogicVTable` ABI types (`D-5`). | `wgpu`, `winit`, `tokio`, `sgl-3d`, `sgl-2d`, `sgl-audio` playback, `libloading` |
| `mycelium-ecs` | 64 KiB Copy-on-Write page allocator, columnar archetype tables, host `Arena` (`SymbolId`, `BlobId`, `SliceId`), `WorldSnapshot`, 60s rewind ring, `<1 ms` `World::fork()`, `StateHasher` digest, causal trace ring. | `wgpu`, `winit`, `tokio`, `sgl-3d`, `sgl-2d` |
| `mycelium-world` | `(ChunkCoord, LocalPos)` math, chunk streaming state machine, `ProcGen ⊕ .region.ron ⊕ Entities` evaluator, `.prefab.ron` loader & `Lineage` table, partitioned `sgl-physics` chunk broadphase, tiled NavMesh + HPA\* + crowd steering, CPU spatial `audit_region` lints. | `wgpu`, `winit`, `tokio`, `sgl-2d` (`sgl_3d::PreparedModel` / `content` allowed only if GPU-free; otherwise pure mesh buffers converted in `mycelium-render`) |
| `mycelium-loader` | Isolated `libloading` `cdylib` loader, epoch-numbered temp copies (`libgame_logic_gen<N>.dylib`), ABI handshake verification (`D-4`). Compiled only on native `dev-hot`. | None beyond `libloading` and `mycelium-api` |
| `mycelium-sim` | Fixed-step authoritative/predicted simulation loop (`sgl-core::FixedClock`), system scheduler, `catch_unwind` tick transaction, 3D/2D `sgl-physics` mover systems, optional `rapier3d` (`physics-rigid`), `sgl-net` + `Predictor` chunk-AOI replication, tactical goal runner, `.tape.ron` recorder/player. Builds headless on native and `wasm32`. | `wgpu`, `winit` |
| `mycelium-render` | `winit` / canvas lifecycle, `sgl-3d` (`Scene`, `Renderer`, multi-`View`) + `sgl-2d` HUD bridge, `Scene::move_origin`, chunk GPU upload throttling, `Renderer::compile` worker queue, `.wgsl` shader hot-swap, `sgl-audio` live & offline PCM driver, triple-buffered `MAP_READ` capture ring, MP4/WebM encoder. | `tokio`, `mycelium-dev` |
| `mycelium-director` | In-game `Tab` Director Mode (`sgl_2d::ui` + `Overlay` + `sgl-3d` outlines: flycam, `@pin`/`@zone`, rewind bar, `#[tune]` drawer, PiP) and outbound WebSocket control-channel client (`D-11`). | `tokio` |
| `mycelium-protocol` | Shared JSON/postcard schemas for the loopback WebSocket control channel and MCP tool definitions. | `wgpu`, `winit`, `sgl-3d` |
| `mycelium-engine` | Thin feature-gated facade crate linked by game `shells/client` and `shells/server` (`D-27`). No default features. | `mycelium-dev` |
| `mycelium-dev` | Out-of-process MCP HTTP server, WebSocket control hub, file watcher, background `cargo build` `cdylib` compiler, hang watchdog, headless fork worker pool, automated asset ingestion daemon, and release exporter (`D-9`, `D-28`). Never linked into a game binary. | `winit` |
| `bins/myce` | CLI executable (`myce new`, `myce dev`, `myce check`, `myce test`, `myce audit`, `myce export`). Inside a game repo, delegates to that repo's pinned dev host. | — |

## Requirements

- **ARCH-1 — Safety boundary (`D-4`).** Workspace root `Cargo.toml` must set `[workspace.lints.rust] unsafe_code = "forbid"`. Every runtime crate inherits `lints.workspace = true` except `mycelium-loader` and `mycelium-render`. The loader sets `#![deny(unsafe_code)]` and restricts `#[allow(unsafe_code)]` to the single `dlopen` / symbol-resolution function (`<50` LoC) behind `#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]`. The renderer denies unsafe code and permits only the `wgpu::ExperimentalFeatures::enabled()` expression for native 3D adapters offering ray queries (REN-1). A dev-only test helper crate `mycelium-test-alloc` (used exclusively in `[dev-dependencies]` for `ARCH-4` zero-allocation tests, never linked into runtime or game targets) may implement `std::alloc::GlobalAlloc` over `std::alloc::System` in `<25` LoC. Game crates (`crates/game-logic` and `shells/*`) always enforce `#![forbid(unsafe_code)]`.
- **ARCH-2 — Fast-compile gameplay boundary (`D-5`).** `mycelium-api` and `game-logic` must have zero transitive dependency on `wgpu`, `naga`, `sgl-3d`, `sgl-post-fx`, `sgl-2d`, `winit`, `rodio`, `symphonia`, `rmcp`, or `tokio`. An automated CI test (`cargo tree -p game-logic`) must fail if any forbidden crate enters `game-logic`'s graph.
- **ARCH-3 — Incremental reload latency budget.** On reference Apple Silicon hardware (M-series), modifying one function in a 25k-LoC `game-logic` workspace under the `dev-hot` profile must recompile, link `cdylib`, migrate schemas, and swap into the running process in `<450 ms` wall-clock time without dropping the window or resetting GPU resources.
- **ARCH-4 — Zero steady-state allocations (`D-21`).** Once warmed up at a resolution, active chunk count, and entity high-water mark, per-tick simulation (`mycelium-ecs`, `mycelium-world`, `mycelium-sim`) and per-frame presentation (`mycelium-render`, `mycelium-director`) must perform **zero CPU heap allocations** and **zero GPU buffer/texture/view/bind-group creations**. Pre-allocate scratch buffers and clear with `.clear()`; grow only on high-water-mark transitions, chunk admissions, or live reloads.
- **ARCH-5 — Fixed-step determinism.** Authoritative simulation steps via `sgl_core::time::FixedClock` using integer tick counters and `sgl_core::SplitMix64` (`derive_stream_seed`), completely decoupled from frame rate, `wgpu`, `winit`, and wall-clock time. Identical seeds, content, and player input streams must produce identical `BLAKE3` world digests (`sgl_core::StateHasher`) across native desktop, headless Linux server, and `wasm32-unknown-unknown`.
- **ARCH-6 — Cargo features on `mycelium-engine`.** `mycelium-engine` exposes explicit orthogonal features with `default = []`:
  - `client`: window/canvas, `mycelium-render`, `sgl-2d`, `sgl-input`, `sgl-audio` playback.
  - `render-3d`: enables `sgl-3d` 3D rendering in `mycelium-render`.
  - `server`: headless authoritative server loop (`mycelium-sim` + `sgl-net`, zero `wgpu`/`winit`).
  - `dev`: outbound control channel, `mycelium-director` HUD, `.ron`/`.wgsl`/asset hot reload, `AgentView`, and capture ring.
  - `dev-hot`: enables `dev` plus native `mycelium-loader` `cdylib` hot-swapping (no-op on `wasm32`).
  - `physics-rigid`: optional `rapier3d` deterministic rigid-body integration in `mycelium-sim` (`D-18`).
- **ARCH-7 — Release stripping (`D-11`).** Builds compiled without `dev` / `dev-hot` must contain zero control-channel sockets, zero file watchers, zero `libloading`, zero Director UI code, and zero MCP schemas.
- **ARCH-8 — Threading model.**
  - **Main / Render Thread:** Owns `winit` / browser event loop, `wgpu` surface, `sgl_3d::View`s (`!Send`), `mycelium-director` UI, and frame encoding.
  - **Simulation Execution:** Runs deterministic fixed steps between frames (or on a dedicated tick thread in `server` and `fork_world` workers); read-only parallel archetype queries dispatch over a bounded deterministic worker pool where system write ordering stays canonical.
  - **Background Compute Pool:** Native bounded worker pool executes off-thread `Chunk` procedural generation, `sgl_3d::PreparedModel` meshing/QBVH4 construction, `PreparedIrradianceRegion` packing, tiled `TriangleSet` & NavMesh building, and `sgl_3d::CompileJob` pipeline compilation. On `wasm32`, compute tasks execute in frame-budgeted slices or Web Workers / async browser decode hooks (`sgl_3d::asset::load_slice_in_browser`, `sgl-webgpu` async pipeline jobs).
- **ARCH-9 — Standard Cargo profiles.** Every generated game workspace tunes its profiles for fast AI iteration and smooth live playback:
  - `[profile.dev]` + `[profile.dev.package."*"] opt-level = 3`: fast incremental game-crate debug builds while all dependencies (including `mycelium-*`, `sgl-*`, and `wgpu`) run fully optimized.
  - `[profile.dev-hot]`: `inherits = "dev"`, `opt-level = 1`, `debug = "line-tables-only"`, `codegen-units = 16`, `incremental = true`, `[profile.dev-hot.package."*"] opt-level = 3` (fast engine/SGL execution with sub-second `game-logic` incremental builds and preserved file:line backtraces).
  - `[profile.release]`: `opt-level = 3`, `lto = "thin"`, `strip = "symbols"`.
  - `[profile.web]`: `inherits = "release"`, `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"` (matching SGL3D's verified WASM distribution profile).
- **ARCH-10 — Native and Browser parity (`D-25`).** Native desktop and browser (`wasm32-unknown-unknown` via `sgl_webgpu::instance`) are both first-class targets. Portable engine features must work on both; platform-specific capabilities (`dev-hot` `cdylib`, hardware ray tracing, native `VideoToolbox`/`ffmpeg` encoding) degrade or switch cleanly by target contract.
- **ARCH-11 — SGL upstream rule (`D-26`).** Mycelium consumes SGL crates at a single shared version or Git revision. Never copy, fork, or monkey-patch SGL internals; build general rendering, audio, math, netcode, or kinematic physics primitives in SGL and world/ECS/streaming/agent orchestration in Mycelium.
- **ARCH-12 — Coherence over legacy shims.** Follows SGL's clean-evolution rule: when an internal or public engine contract changes, migrate specs, guides, templates, and tests in one change; leave no deprecated aliases or compatibility shims behind.

## Acceptance

- `cargo tree` on a template game's `game-logic` crate lists zero graphics, windowing, audio-device, or async-runtime crates (`ARCH-2`).
- `cargo check --workspace` and `cargo check --target wasm32-unknown-unknown` pass with `#![forbid(unsafe_code)]` violated nowhere outside the gated native loader and native 3D ray-query opt-in (`ARCH-1`, `ARCH-10`).
- A headless server build (`--features server --no-default-features`) links neither `wgpu` nor `winit` (`ARCH-6`).
- A release client build (`--features client,render-3d --no-default-features`) links neither `mycelium-director`, `mycelium-loader`, nor `mycelium-protocol` (`ARCH-7`).
- Touching one system in a 25k-LoC benchmark game under `dev-hot` reloads into a running process in `<450 ms` (`ARCH-3`), and 600 steady-state frames perform zero heap allocations inside `World::step` and `Renderer::render` (`ARCH-4`).
