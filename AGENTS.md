# Agent Instructions

Mycelium Engine is an AI-first Rust game engine built on [SGL](https://github.com/stevepryde/sgl) (`0.20`). AI coding agents are the sole authors and maintainers of both this engine and the games built on it; the human owner steers visually and spatially from inside the running game (`D-1`, `D-11`, `D-12`).

Never assume a person writes Rust/RON/WGSL by hand or performs authoring steps in a traditional GUI editor. Every build, hot-reload, spatial inspection, visual/audio capture, automated QA audit, simulation fork, playtest, and release export must be deterministic and drivable programmatically by agents.

## Non-Negotiable Invariants

1. **100% Rust + RON + WGSL (`D-1`):** There is no embedded scripting language. All gameplay logic, procedural generation, and custom playtest probes are safe Rust (`#![forbid(unsafe_code)]`) inside a game's `crates/game-logic`.
2. **Host-Owned State & Fast `cdylib` / Static `rlib` Dual Linkage (`D-2`..`D-7`):**
   - Authoritative state lives in `mycelium-ecs`'s 64 KiB Copy-on-Write archetype pages and host `Arena` (`#[repr(C)]` Pod/value components + `SymbolId`/`BlobId` handles — never dylib heap pointers).
   - `mycelium-api` and `game-logic` must **never** transitively depend on `wgpu`, `sgl-3d`, `sgl-2d`, `winit`, `rodio`, or `tokio` (`ARCH-2`). Incremental `dev-hot` reloads must stay `<450 ms` (`ARCH-3`).
   - Workspace root enforces `unsafe_code = "forbid"`. Runtime exceptions are confined to the native `dev-hot` loader shim and the single native 3D wgpu ray-query opt-in in `mycelium-render` (`ARCH-1`).
3. **Zero Steady-State Allocations (`ARCH-4`, `D-21`):** Warmed-up simulation ticks and render frames allocate zero CPU heap memory and create zero GPU resources/views/bind-groups.
4. **Large-World First (`D-15`..`D-20`):** Never build flat global scene or global `TriangleSet` assumptions. All spatial systems operate on `(ChunkCoord, LocalPos)` chunks, `ProcGen ⊕ .region.ron Stamps ⊕ Entities` layers, chunk-aligned `sgl_3d::Scene::move_origin`, chunk-local `sgl-physics` worlds (respecting `4,096` triangle/cell query caps), `Mobility::Static` defaults, and dirty-checked skeletal deformations.
5. **Native & Browser Parity (`ARCH-10`, `D-25`):** Desktop native and `wasm32-unknown-unknown` (`sgl-webgpu`) are both first-class targets. Headless servers (`server` feature) and headless simulation forks compile and run with zero `wgpu` or `winit`.
6. **SGL Upstream Boundary (`ARCH-11`, `D-26`):** Consume SGL crates at one shared version/revision (`~/projects/sgl` during co-development). Never fork or vendor patched SGL code; land reusable rendering, audio, physics, or transport primitives upstream in SGL under SGL's own `AGENTS.md` and `specs/`.

## Read by Task

| Task | Owning Contract |
| --- | --- |
| Plan or implement an engine crate, or check the 4-phase build order | [Spec Index & Roadmap](specs/README.md), [Architecture](specs/architecture.md), [Decisions](specs/decisions.md) |
| Work on ECS storage, `#[derive(Component, Tune)]`, `cdylib` hot-swap, CoW snapshots, rewind, or panic rollback | [ECS and Hot Reload](specs/ecs-and-hot-reload.md) |
| Work on chunk streaming, `ProcGen ⊕ Stamps`, prefabs, `Lineage`, `sgl-physics` integration, or tiled NavMesh | [World and Procedural Generation](specs/world-and-procgen.md) |
| Work on `sgl-3d`/`sgl-2d` rendering, `AgentView`, GPU `MAP_READ` capture ring, audio telemetry, or MP4 capture | [Rendering and Media](specs/rendering-and-media.md) |
| Work on `mycelium-dev` MCP server, Director Mode (`@pin`/`@zone`, rewind, `#[tune]`), `audit_region`, or bots/tapes | [Director and Agent Loop](specs/director-and-agent.md) |
| Work on `standalone`/`server`/`client` netcode, `Predictor`, or chunk-AOI replication | [Multiplayer](specs/multiplayer.md) |
| Work on `myce` CLI, game template, automated GLB/KTX2/LOD asset daemon, `game.bundle`, or exports | [Projects and Export](specs/projects-and-export.md) |
| Update game-agent reference documentation when public APIs, CLI flags, schemas, or MCP tools change | [Game Agent Reference](docs/README.md) |

## Workflow & Engineering Discipline

- **Spec before code:** If an implementation reveals a better boundary or contradicts a spec, amend the owning `specs/*.md` and record/supersede the decision in [specs/decisions.md](specs/decisions.md) in the same change. Leave no compatibility shims or dead paths behind (`ARCH-12`).
- **Cohesion:** Keep modules focused on a single responsibility (split Rust files before ~600 LoC where distinct concerns emerge).
- **Targeted validation:** Run focused checks for touched crates (`cargo fmt --check`, `cargo clippy -p <crate> --all-targets -- -D warnings`, targeted unit/integration tests, and `cargo check --target wasm32-unknown-unknown` when portable crates change). Keep individual unit tests `<10 s`; mark unavoidable heavy end-to-end benchmarks `#[ignore = "long: ..."]`.
- **Determinism & allocation guards:** Accompany ECS, physics, worldgen, and netcode features with cross-target `BLAKE3` `state_digest()` tests and counting-allocator zero-steady-state-allocation tests.
