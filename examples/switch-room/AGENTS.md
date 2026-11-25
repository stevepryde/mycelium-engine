# Agent notes

A game made with Mycelium Engine. The game is Nybl scripts and RON data in
`game/`; `shells/` holds small Rust binaries (the game client, the headless
server and the dev host) that link the engine, whose revision `Cargo.lock` pins.

## Start

1. Run `myce dev` in this repository and leave it running. It builds and
   starts the dev host, this project's MCP server.
2. Connect to MCP at `http://127.0.0.1:7831/mcp` (Claude Code reads
   `.mcp.json`; the server is named `game`).
3. Call the `read_guide` tool with topic `overview` first, then the other
   topics it names, before writing any game content.
4. Call `start_process` with role `standalone` to run the game, or `server`
   and then `client` (once per player) for a networked session; `web` or
   `web-client` runs it in a browser page instead of a window. Pass a tool
   the `process` id from `list_processes`. Edit files in `game/`; every running
   process reloads them without a restart.
5. Tap D and W, or the right and up arrows, to reach the floor switch. The
   door swings open and the HUD reads "Moves: 2". Either player can move
   the shared piece in a networked session.

## Rules

- Everything that makes the game lives in `game/`. Do not edit `shells/`
  unless the game needs a Rust host function.
- Use components for entity state and `export_var` for state shared by a
  behaviour. A handler returns `me`.
- Check your work through MCP (`reload_status`, `read_logs`, `screenshot`,
  `inspect_entity`, `run_tests`) after every change. A file that fails to
  load leaves the old version running.
- Keep `Cargo.lock` committed: it pins the engine.

The crate mesh and its embedded texture were created for this example in
Blender 5.2.1. They use no third-party assets.
