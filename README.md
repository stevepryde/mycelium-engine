# Mycelium Engine

An AI-first game engine. An AI agent builds a game while it runs, almost entirely in [Nybl](https://github.com/stevepryde/nybl-lang) and data, by pointing MCP at the running game, and ships it as a standalone executable for native or web. Rendering, input and transports come from [SGL](https://github.com/stevepryde/sgl). The model borrows ideas from [Mycelium Substrate](https://github.com/stevepryde/mycelium-substrate) without depending on it.

This repository is a scaffold plus specs. SGL and Nybl are not dependencies yet.

- `specs/`: [architecture](specs/architecture.md), [world model](specs/world.md), [game projects](specs/projects.md), [authoring](specs/authoring.md), [multiplayer](specs/multiplayer.md) and [decisions](specs/decisions.md). Planned work is in GitHub [milestones](https://github.com/stevepryde/mycelium-engine/milestones) and issues.
- `crates/`: reusable libraries, starting with `mycelium-core`.
- `bins/`: executables, starting with the `mycelium-engine` smoke binary.

```sh
cargo test --workspace
cargo run -p mycelium-engine
```
