# Building Games with Mycelium (Agent Reference)

This is the entry point for AI coding agents creating, editing, testing, and exporting games built with Mycelium Engine. Read only the reference doc for your current task rather than loading the engine repository into context.

## Read by Task

| Task | Reference |
| --- | --- |
| Write gameplay components, events, tuners, systems, physics/nav queries, or probes in `crates/game-logic` | [Gameplay API Reference](gameplay-api.md) |
| Author `engine.ron`, `.prefab.ron`, `.region.ron`, procedural generators, `assets/`, `shaders/`, multiplayer roles, or release exports | [World, Content & Export Reference](world-and-content.md) |
| Supervise processes, inspect Director Mode, capture views, audit regions, run headless forks/sequences/probes/tapes, or manage `world.annotations.json` | [MCP Tools & Director Reference](mcp-and-director.md) |
| Follow session and Director workflow etiquette (skill) | [skills/mycelium/SKILL.md](../skills/mycelium/SKILL.md) |
| Modify the Mycelium Engine workspace itself | [AGENTS.md](../AGENTS.md) and [specs/README.md](../specs/README.md) |

## Generated Game Layout

`myce new <dir>` (or `myce init` in an existing repo) creates a standalone Cargo workspace:

```text
my-game/
├── Cargo.toml                      # Workspace root + SGL [patch.crates-io] pins
├── engine.ron                      # Port, chunk_size, tick_hz, seed, input bindings, roles
├── .mcp.json                       # Streamable HTTP MCP endpoint: http://127.0.0.1:<port>/mcp
├── AGENTS.md / CLAUDE.md           # Agent guide refreshed by `myce init`
├── world.annotations.json          # Shared human/agent notes, rules, and instructions (commit in Git)
├── crates/
│   ├── game-logic/                 # Pure safe Rust (#![forbid(unsafe_code)]) gameplay crate
│   └── game-logic-dylib/           # Thin cdylib hot-reload wrapper (do not add gameplay logic here)
├── shells/
│   ├── client/                     # Native (`standalone`/`client`) + browser (`web`) shell
│   ├── server/                     # Headless authoritative server shell (`server` role)
│   └── dev/                        # Version-pinned `mycelium-dev` host runner
├── world/
│   ├── prefabs/*.prefab.ron        # Reusable entity trees
│   ├── regions/*.region.ron        # Deterministic spatial stamps (terrain, scatter, prefabs)
│   └── tuning/*.ron                # Committed #[tune] resource values
├── shaders/*.wgsl                  # Hot-reloaded WGSL shaders
├── assets/                         # Source .glb/.gltf, textures, audio + optional LICENSES.ron
└── tapes/*.tape.ron                # Deterministic input + BLAKE3 state-digest regression replays
```

`.mycelium/` (build cache, live captures, per-process durable data) and `export/` are Git-ignored.

## `myce` CLI Reference

Install from a Mycelium checkout with `cargo install --path bins/myce --locked` (or run directly via `cargo run --manifest-path <engine>/bins/myce/Cargo.toml -- <args>`).

| Command | Purpose |
| --- | --- |
| `myce new <dir> [--2d] [--port <n>] [--engine <path>]` | Create a new game in a new or empty folder. Defaults to 3D, port `7801`, and the local engine checkout if `myce` was installed from one. |
| `myce init [dir] [--2d] [--port <n>] [--engine <path>]` | Initialize a game in a populated folder, or refresh `AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `.gitignore`, and `world.annotations.json` in an existing game (run without creation flags to refresh). |
| `myce [dev] [--web \| --host-only] [--port <n>] [--no-open]` | Start or reuse the background MCP host and launch the native window (`--web` for browser WebGPU, `--host-only` for MCP without a window). |
| `myce status` | Show the current checkout's supervised processes, connected agent thread (if any), and Director queue status. |
| `myce stop` | Shut down the current checkout's dev session without touching source files or Git. |
| `myce check` | Validate `engine.ron`, `.ron` files, WGSL shaders, `assets/`, `game-logic` dependency boundaries, native `cargo check --workspace`, and `wasm32` compilation (when the `wasm32-unknown-unknown` target is installed). |
| `myce test [filter]` | Run `cargo test` for the game workspace and replay matching `tapes/*.tape.ron` files headlessly. |
| `myce audit [--region <slug>] [--chunks <x0,y0,z0..x1,y1,z1>]` | Run offline spatial, NavMesh, lighting, and GPU performance QA checks (e.g. `--chunks -1,0,-1..1,0,1`). |
| `myce export <native\|macos-app\|web\|server>` | Build a static-linked release bundle into `export/<target>/` with `game.bundle` and `THIRD_PARTY_NOTICES.txt`. |

### Local Multiplayer Flags

When launching `shells/server` or `shells/client` directly (or via custom `engine.ron` roles):
- Server: `--listen 127.0.0.1:8801` (or `--port 8801`) binds UDP on `8801` and WebSocket on UDP port `+ 1` (`127.0.0.1:8802`, override with `--ws-listen <addr>`).
- Native client (UDP): `--connect 127.0.0.1:8801`
- Browser client (WebSocket): append `?connect=127.0.0.1:8802` to the launch URL

## Hard Invariants for Game Agents

1. **Keep `crates/game-logic` pure and fast:** `#![forbid(unsafe_code)]`; never add `wgpu`, `naga`, `sgl-3d`, `sgl-post-fx`, `sgl-2d`, `winit`, `rodio`, `symphonia`, `tokio`, or `rmcp` to `game-logic` (`myce check` enforces all 10).
2. **Use `#[repr(C)]` value components only:** Store strings, asset paths, and variable-length bytes in the host arena via `SymbolId`, `AssetId`, and `BlobId` — never heap pointers (`String`, `Vec`, `Box`) inside components.
3. **Never mutate the live world to experiment:** Use `fork_world` for playtesting, pass `target: <fork_id>` on every simulation call, and always call `dispose_fork` on exit or error.
4. **Respect shared annotations:** Call `list_annotations` before modifying world content, follow active `rule` entries, save lasting decisions with `add_annotation`, and commit `world.annotations.json` with related changes.
5. **Keep steady-state ticks allocation-free:** Prefer stack buffers and `for_each*` / `visit_overlap_sphere3d` / `nav_find_path` over per-tick heap allocations.
