# Projects and Export

How a game repository is structured, how the automated asset daemon prepares GPU/physics-ready content, and how `myce` builds standalone distributions (`D-10`, `D-25`, `D-27`, `D-28`).

## Game Repository Layout

One Git repository holds one game (`D-27`). `myce new <name>` scaffolds a self-contained workspace that compiles, launches a 3D window, and serves MCP with zero manual edits.

```text
my-game/
  Cargo.toml                  # Workspace; Cargo.lock pins exact mycelium-engine & sgl-* revision
  Cargo.lock                  # Committed
  engine.ron                  # Project manifest: title, mcp_port, chunk_size, tick_hz, roles, input actions
  .mcp.json                   # MCP server URL entry (`http://127.0.0.1:<mcp_port>/mcp`) for coding agents
  world.annotations.json      # Tracked Director notes, rules and instructions, excluded from exports
  AGENTS.md                   # Concise agent guide pointing to `read_guide` / live MCP schema tools
  CLAUDE.md                   # `@AGENTS.md`
  crates/
    game-logic/               # Pure safe Rust (#![forbid(unsafe_code)]): components, systems, procgen, probes
      Cargo.toml              # Depends only on mycelium-api, sgl-core, sgl-physics (ARCH-2)
      src/lib.rs
    game-logic-dylib/         # Auto-managed 10-line cdylib wrapper compiled only by `myce dev` (HOT-1)
  shells/
    client/                   # Thin binary linking mycelium-engine (standalone or `--connect` client; native & wasm32)
    server/                   # Thin headless binary linking mycelium-engine (`server` feature, no wgpu/winit)
    dev/                      # Thin binary invoking pinned `mycelium_dev::main()` so host == pinned engine
  world/                      # Instant (0–5 ms) hot-reloaded RON data
    prefabs/                  # `*.prefab.ron` entity templates
    regions/                  # `*.region.ron` spatial stamps, splines, and procgen modifiers
    tuning/                   # `*.ron` balance tables & #[derive(Tune)] configs
  shaders/                    # `*.wgsl` validated sgl-3d programmable surface and HDR effect shaders
  assets/                     # Author/generator drop-zone: *.glb, *.png, *.hdr/*.exr, *.wav/*.mp3, *.ttf
  tapes/                      # `*.tape.ron` deterministic input + state-digest regression replays
```

## `myce` CLI Commands

- **PROJ-1 — Version-Pinned Dev Host Delegation.** Running `myce dev` (or bare `myce`) inside a game repository builds and executes `shells/dev` so the MCP server, asset compiler, and `LogicVTable` ABI always match the exact `mycelium-engine` revision pinned in the game's `Cargo.lock`.
- **PROJ-2 — Non-Interactive Agent & CI Subcommands.** Every workflow operation works both via MCP and via stateless CLI commands:
  - `myce new <dir> [--engine <path>] [--port <n>] [--2d]` uses an explicit checkout, the local checkout the CLI was built from when available, or the Git source. Copy the selected engine’s SGL patches into the new Cargo workspace so the renderer uses the same revision.
  - `myce init [dir]` shares the starter and agent integration with `myce new`. In a populated folder without a game, allow the same creation options and reject conflicting starter paths before writing. In an existing game, preserve the workspace, engine selection, manifest, world and annotations. Refresh only the marked Mycelium section in `AGENTS.md`, the local MCP server entry, missing Claude import and ignore entries. Repeat runs with unchanged inputs leave files untouched.
  - The optional global `$mycelium` skill lives in `skills/mycelium` in the engine checkout. It covers project creation, session control, inspection, isolated playtesting and Director delivery. Each game's agent guide works independently.
  - `myce dev [--web | --host-only] [--port <n>] [--no-open]` starts or reuses a background host and the requested game. Default to native standalone. Web opens the page unless suppressed or already connected. Host-only (also `--headless`) launches no game.
  - `myce status` reports the MCP endpoint, game connections, agent availability, current instruction and waiting count. `myce stop` shuts down only this checkout. Both work without invoking Cargo, including during compilation or with broken sources.
  - Find the nearest ancestor with `engine.ron` at launch. A cached dev shell shared by multiple projects must use the invoking game directory. Serialize concurrent starts and keep the authenticated loopback control endpoint and log under the checkout's ignored `.mycelium/`. A stale record after a dead host must permit fresh startup.
  - Generated agent guides map “Start the game” to a supervised session with a connection check. “Finish the session” includes saving decisions, checking outstanding requests, reviewing, testing and committing session work including annotations, and stopping the session. Shutdown alone never commits or pushes.
  - `myce check` (verifies `game-logic` native + `wasm32`, validates all `.ron` schemas, `.wgsl` loop budgets, and dependency boundaries)
  - `myce test [filter]` (runs Rust unit/probe tests + replays all `tapes/*.tape.ron` digest checks headlessly)
  - `myce audit [--region <slug> | --chunks <min..max>]` (boots headless offscreen renderer, runs `audit_region` QA lints, exits non-zero on failure)
  - `myce export <native | macos-app | web | server>`

## Automated Asset Ingestion Daemon (`D-28`)

Agents and procedural tools drop standard source files into `assets/`. `mycelium-dev` (and `myce check` / `myce export`) runs a content-addressed asset compiler storing prepared artifacts in `.mycelium/cache/assets/` (Git-ignored) and hot-swapping them into running processes:

- **PROJ-3 — 3D Models (`.glb` / `.gltf`).**
  - Validates `sgl-3d` `LoadBudget` limits, finite transforms/UVs, 4-bone skinning weights, and **green-up OpenGL normal-map convention** (emitting an actionable warning or auto-flipping when `*.directx.*` / metadata flags indicate green-down).
  - Generates MikkTSpace tangents where absent, builds up to `MAX_MESH_LODS` (`8`) simplified spatial LOD levels + `meshopt` vertex/index compression, and pre-extracts `TriangleSet` / convex hull collision geometry where referenced by `Collider3d`.
- **PROJ-4 — Textures & Environments (`.png`, `.ktx2`, `.hdr`, `.exr`).**
  - Encodes material textures to mipmapped KTX2 (`BC7` for desktop / `ASTC 4×4` + decoded L0 ray/decal companion where configured, respecting sRGB vs. linear Non-Color channels by material slot).
  - Precomputes PMREM `EnvironmentMap` cubemaps from `.hdr`/`.exr` equirectangular skies so runtime loads never stall.
- **PROJ-5 — Audio & Fonts (`.wav`, `.mp3`, `.ogg`, `.ttf`).** Validates sample rates, channel counts, and glyph table integrity at ingest time; malformed assets report diagnostics immediately and keep the last valid cached asset active.

## Release Bundle & Export Targets

- **PROJ-6 — Packed `game.bundle`.** Export packs compiled runtime assets (`.mycelium/cache/assets/`), validated `world/**/*.ron`, and `shaders/**/*.wgsl` into a single indexed, 64-byte-aligned binary archive `game.bundle` (omitting `tapes/`, raw intermediate source files, and dev metadata) supporting zero-copy memory-mapped slice reads on native and streaming HTTP range / single-fetch loading on `wasm32`.
- **PROJ-7 — Four First-Class Export Targets.** `myce export <target>` builds only the requested target into `export/<target>/` with `game-logic` statically linked (`D-3`) and `dev`/`dev-hot` features disabled (`ARCH-7`):
  - `native`: `export/native/<game>` (stripped `[profile.release]`) + `game.bundle` + `THIRD_PARTY_NOTICES.txt`.
  - `macos-app` (macOS): `export/macos-app/<Title>.app/` with binary in `Contents/MacOS/`, `game.bundle` and `THIRD_PARTY_NOTICES.txt` in `Contents/Resources/`, `Info.plist`, optional `icon.icns`, and no stray symlinks so `codesign --verify --deep --strict` passes cleanly.
  - `web`: `export/web/` (`index.html`, `_headers`, `wasm-bindgen --target web` JS glue + `snippets/`, `[profile.web]` LTO size-optimized `.wasm`, `game.bundle`, `THIRD_PARTY_NOTICES.txt`), statically hostable under any URL path (including Cloudflare Pages / Netlify); supports `?connect=<host:port|ws-url>` to join a server over WebSocket (normalizing bare hosts to `/game/ws`), plus optional `?name=<player>` and `?compile_jobs=<4..16>` query parameters.
  - `server`: `export/server/<game>-server` (headless `[profile.release]`, zero `wgpu`/`winit`) + server-subset `game.bundle` (collision, NavMesh, world RON; omits GPU textures/audio waveforms) + `THIRD_PARTY_NOTICES.txt`.
- **PROJ-8 — Automated Licence Notice Compliance.** Every export automatically generates `THIRD_PARTY_NOTICES.txt` combining SGL's bundled notices, resolved Cargo dependency licences for the target feature graph, and any asset attributions declared in `assets/LICENSES.ron`, following SGL's distribution-notice rules.

## Acceptance

- `myce new demo && cd demo && myce check && myce test` passes out of the box with zero warnings.
- Dropping a new `.glb` into `assets/props/` while `myce dev` runs compiles LODs/KTX2/collision in the background, validates normal-map handedness, and hot-swaps every live instance referencing that asset without restarting the window (`PROJ-3`, `PROJ-4`).
- `myce export native`, `myce export macos-app`, `myce export web`, and `myce export server` each produce self-contained artifacts that run with no Rust toolchain, no source repository, and zero open control-channel ports (`PROJ-6`..`PROJ-8`).
