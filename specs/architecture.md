# Architecture

Mycelium Engine is an AI-first game engine. An AI agent builds a game while it
runs, almost entirely in [Nybl](https://github.com/stevepryde/nybl-lang) and
data, and ships it as a standalone executable. Rendering, input, transports
and deterministic helpers come from [SGL](https://github.com/stevepryde/sgl).

AI coding agents author the engine and the games; the owner steers. Nothing
may depend on a person performing a step in a GUI ([D-8](decisions.md)).

Related contracts: [world model](world.md), [projects](projects.md),
[authoring](authoring.md), [multiplayer](multiplayer.md). Planned work is
tracked in GitHub
[milestones](https://github.com/stevepryde/mycelium-engine/milestones) and
issues, not in these files.

## Requirements

- **ARCH-1** The engine is a Rust library that a game's binaries link. The
  engine owns the loop, window, world, rendering, input, networking and script
  hosting. The game supplies content.
- **ARCH-2** A game is content: Nybl scripts, data (scenes, definitions,
  settings) and assets. Only scripts contain code. Authored data is RON
  ([D-15](decisions.md)).
- **ARCH-3** Persistent game state must live in the engine-owned world, never
  only inside a script instance. A script instance must be discardable and
  reloadable at any tick boundary without losing world state
  ([D-11](decisions.md)).
- **ARCH-4** Scripts must run sandboxed. They reach only the engine's host API,
  with no ambient filesystem, network or clock. Every script call must be
  bounded, so a runaway script produces a diagnostic and not a hang.
- **ARCH-5** Simulation must run at a fixed step and must not depend on
  rendering, a window or wall-clock time. Rendering interpolates between
  steps.
- **ARCH-6** A process runs in one role: standalone, server or client
  ([NET-2](multiplayer.md)).
- **ARCH-7** Client and standalone must build for native desktop and for the
  browser (`wasm32-unknown-unknown` with WebGPU), on the platforms SGL
  supports. The server must build headless, without wgpu or winit.
- **ARCH-8** Editor capability (control channel, hot reload, introspection)
  must sit behind a Cargo feature. A build without it must contain no control
  channel, no file watching and no socket other than gameplay networking.
- **ARCH-9** Everything an agent needs to know or do to build, run, inspect,
  test and release a game must be reachable through project files or the
  control channel.
- **ARCH-10** The client must support 2D on `sgl-2d` and offer 3D on
  `sgl-3d` through `render-3d` ([D-5](decisions.md)). Both use the same
  world and authoring tools. A client using a 3D camera must still draw
  screen-space 2D items.
- **ARCH-11** Mycelium must work toward exposing the full SGL feature set
  through authored content, Nybl and engine tools. Once the engine supports
  a feature, using it in a game must require no game-specific Rust.
  Features that SGL can change at runtime must support adding, changing and
  removing their authored configuration while the development client runs.
  For settings that require backend initialization, document when they apply
  and what needs to restart.

## Stack

- Rust 2024. SGL 0.11 for rendering, input, transport and deterministic helpers.
  `sgl-physics` provides kinematic physics for 2D and 3D. Mycelium uses its
  box cast for built-in 2D collision.
- `nybl-lang` for scripting, on its tree-walker first. Which Nybl engine runs
  scripts stays an internal choice, changed only on a measurement of engine
  workloads ([D-18](decisions.md)).
- Depend on published SGL and Nybl releases. When the engine needs a change in
  either, make it in that project; do not fork or vendor a patched copy.
  Audio is such a change: it is added to SGL ([D-14](decisions.md)).

## Crates

| Crate | Owns |
| --- | --- |
| `mycelium-core` | World, definitions, project and bundle loading, Nybl hosting, fixed-step simulation, replication and its wire messages. No wgpu, winit or socket. |
| `mycelium-client` | Window or canvas, rendering, input. |
| `mycelium-net` | Networking on `sgl-net` for both ends: transport identity and limits, listening and connecting, and the server's and client's halves of a session. No wgpu or winit. |
| `mycelium-server` | Headless host: the server's fixed-step loop. No wgpu or winit. |
| `mycelium-protocol` | Control channel messages and MCP tool definitions, shared by the dev host and game processes. |
| `mycelium-editor` | In-process half of the control channel: reload, introspection, capture, input injection. |
| `mycelium-dev` | Dev host: MCP endpoint, process supervision, build and export. Never linked by a game process. |
| `mycelium-engine` | Facade that games depend on. Select `client` or `server`, and enable `editor` and `render-3d` as needed ([D-42](decisions.md)). |
| `myce` (binary) | The command: creates a game repository, and inside one runs that game's pinned dev host ([PROJ-10](projects.md)). |

## Open questions

- Exposing more of `sgl-physics` through the engine's components and scripts.
- AOT-compiling scripts with `nybl-compile` for release builds.
