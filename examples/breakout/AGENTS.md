# Agent notes

A game made with Mycelium Engine. The game is Nybl scripts and RON data in
`game/`; `shells/` holds two small Rust binaries that link the engine, whose
revision `Cargo.lock` pins.

## Start

1. Run `myce dev` in this repository and leave it running. It builds and
   starts the dev host, this project's MCP server.
2. Connect to MCP at `http://127.0.0.1:7812/mcp` (Claude Code reads
   `.mcp.json`; the server is named `game`).
3. Call the `read_guide` tool with topic `overview` first, then the other
   topics it names, before writing any game content.
4. Call `start_process` with role `standalone` to run the game, or `web` to
   run it in a browser page. Edit files in `game/`; a running game reloads
   them without a restart.

## Rules

- Everything that makes the game lives in `game/`. Do not edit `shells/`
  unless the game needs a Rust host function.
- Use components for entity state and `export_var` for state shared by a
  behaviour. A handler returns `me`.
- Check your work through MCP (`reload_status`, `read_logs`, `screenshot`,
  `inspect_entity`, `run_tests`) after every change. A file that fails to
  load leaves the old version running.
- Keep `Cargo.lock` committed: it pins the engine.
