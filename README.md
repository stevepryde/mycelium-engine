# Mycelium Engine

An AI-first game engine. An AI agent builds a game while it runs, almost entirely in [Nybl](https://github.com/stevepryde/nybl-lang) and data, by pointing MCP at the running game, and ships it as a standalone executable for native or web. Rendering, input and transports come from [SGL](https://github.com/stevepryde/sgl). The model borrows ideas from [Mycelium Substrate](https://github.com/stevepryde/mycelium-substrate) without depending on it.

`sgl-physics` provides 2D and 3D kinematic physics.
Mycelium uses it for 2D box sweeps and replicates the resulting transforms
from the server. SGL's mover can also work with `sgl-net` and `sgl-core`
prediction helpers for server snapshots and client input replay.
See the [SGL physics guide](https://github.com/stevepryde/sgl/blob/v0.12.0/crates/sgl-physics/README.md#determinism-and-the-network).

## Getting started

```sh
cargo install --path bins/myce     # the `myce` command
myce new my-game                   # a game repository: client, server and dev shells, an empty game/, AGENTS.md
cd my-game
myce dev                           # build and run its dev host: MCP at http://127.0.0.1:7801/mcp
myce export native                 # a standalone release in export/native/
myce export macos-app              # a macOS .app bundle in export/macos-app/ (macOS only)
myce export web                    # a static site in export/web/ (needs the wasm32-unknown-unknown target)
myce export server                 # the headless server in export/server/
```

`myce new` depends on the engine's Git repository by default; `--engine <path>` uses a local
checkout instead, and `--port <n>` picks the MCP port. Its `myce.ron` has the roles
`standalone`, `server` and `client`, and `web` and `web-client` for the client in a browser
page; the game server listens 1000 above the MCP port (8801) and the clients connect there.
Inside a game repository, `myce dev` (or plain `myce`) runs that repository's own dev shell,
so the dev host matches the engine its `Cargo.lock` pins. Point a coding agent at the MCP URL (Claude Code reads the generated
`.mcp.json`) and have it call `read_guide` with topic `overview`. The guides are in
[`docs/guide/`](docs/guide/overview.md).

## 3D games

Enable `render-3d` in the client shell to author 3D scenes in RON and Nybl
for native and web. The [3D guide](docs/guide/3d.md) shows how to place
meshes, load a GLB, add a HUD, check changes through MCP and export the
game. The [Switch Room example](examples/switch-room) uses all of these.

## Repository

- `specs/`: [architecture](specs/architecture.md), [world model](specs/world.md), [game projects](specs/projects.md), [authoring](specs/authoring.md), [multiplayer](specs/multiplayer.md) and [decisions](specs/decisions.md). Planned work is in GitHub [milestones](https://github.com/stevepryde/mycelium-engine/milestones) and issues.
- `crates/`: the engine's libraries; see [architecture](specs/architecture.md#crates).
- `bins/`: the `myce` command and the game template it writes.
- `docs/guide/`: the guides an agent reads to make a game on this engine revision.

```sh
cargo test --workspace
```
