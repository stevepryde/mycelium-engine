# Mycelium Engine

An AI-first Rust game engine built on [SGL](https://github.com/stevepryde/sgl) for making 3D and 2D games with coding agents while the game runs.

Mycelium replaces GUI scene editors and slow rebuild cycles with typed Rust, RON, and WGSL that hot-reload live. Your coding agent builds, inspects, and playtests through built-in MCP tools, while you steer visually from inside the game window.

## Features

- **Live Rust hot-reload:** Agents edit gameplay Rust, data files, and shaders while the game stays running—changes reload in under half a second without restarting, and panics roll back cleanly.
- **Agents can see and inspect the game (MCP):** Agents can take screenshots from any camera angle without moving your view, check what object and source file sits under any pixel, record video and audio clips, and scan areas for floating props, collisions, lighting problems, or unreachable paths.
- **Agents can fork and playtest on their own (MCP):** Agents can clone the live game state into an isolated copy, actually play the game at high speed to test mechanics or verify a fix across many random seeds, replay recorded runs to catch regressions, and discard the copy without touching your session.
- **Director Mode:** Press `Tab` inside the running game to pause, fly around, click objects or areas to leave Git-tracked notes, rules, or change requests for your agent, scrub through the last 60 seconds of play, and tweak live gameplay sliders (`F1` for controls).
- **3D & 2D rendering via SGL:** PBR materials, glTF/GLB models and skeletal animation, decals, dynamic lighting and global illumination, water and ocean, particles, fog, custom WGSL shaders, and 2D sprites/HUDs.
- **Large procedural worlds:** Stream huge worlds in chunks without floating-point jitter, combine procedural generation with hand-placed prefabs and area edits, and get built-in physics, spatial audio, and pathfinding.
- **Multiplayer & four export targets:** Export standalone desktop binaries, macOS `.app` bundles, browser builds (`wasm32` + WebGPU), and headless dedicated servers with built-in multiplayer syncing.

## Get started

Requires Rust 1.85+ (edition 2024). Add the `wasm32-unknown-unknown` target for browser builds.

```sh
git clone https://github.com/stevepryde/mycelium-engine.git
cd mycelium-engine
cargo install --path bins/myce --locked
```

Optionally link the bundled agent skill so Codex or Claude Code picks up the Mycelium workflow automatically:

```sh
# Codex
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills"
ln -s "$PWD/skills/mycelium" "${CODEX_HOME:-$HOME/.codex}/skills/"

# Claude Code
mkdir -p "$HOME/.claude/skills"
ln -s "$PWD/skills/mycelium" "$HOME/.claude/skills/"
```

Open an empty folder in your coding agent and tell it what to build — for example:

> *"Create a new 3D Mycelium game here, start it with `myce dev`, and build a playable courtyard with moving platforms."*

(Without the skill linked, point your agent at `<path-to-mycelium-engine>/docs/README.md`.)

Or scaffold and launch a starter yourself:

```sh
myce new my-game
cd my-game
myce dev        # or `myce dev --web` for browser WebGPU
```

Every new game includes `AGENTS.md`, `CLAUDE.md`, and `.mcp.json`, so Claude Code, Codex, T3 Code, and other MCP-capable agents can connect right away.

## Documentation

- **Building a game with an AI agent:** [Building games with Mycelium](docs/README.md) (API, RON schemas, CLI, and MCP tool reference) and [skills/mycelium](skills/mycelium/SKILL.md).
- **Working on the engine itself:** [AGENTS.md](AGENTS.md) and the [specification index](specs/README.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your choice. See [LICENSE](LICENSE) for third-party asset notices.
