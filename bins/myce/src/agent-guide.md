## Mycelium game sessions

- **Start the game** — read `world.annotations.json`, run `myce dev` (from the game's T3 thread if using T3 Code for Director delivery), and confirm status with `myce status`. Reuse the session and leave it running. Use `myce dev --web` for browser WebGPU or `myce dev --host-only` for MCP alone.
- **Inspect what the player sees** — call `get_director_focus` and inspect selected entities and their source lineage. Use `pick_pixel` with `view: "director"` for a screen coordinate, and `observe_view` for extra angles without moving the player's camera.
- **Playtest safely** — Director history is read-only. Run experiments on a `fork_world` target (`run_sequence`, `step_sim`, `run_probe`) and always call `dispose_fork`, including on failure.
- **Handle Director requests** — update active instructions via `update_annotation` (`working` → `ready` or `needs_input`) and let the host deliver the next queued request rather than draining `world.annotations.json` manually.
- **Finish the session** — check `myce status`, save lasting rules/notes via `add_annotation`, run checks/tests, commit game changes with related `world.annotations.json` updates (keep `.mycelium/` untracked), and stop with `myce stop`. Push only when asked.

Apply active world, area, and object `rule` entries from `list_annotations` before modifying world content; treat `note` entries as reference material.

Gameplay logic belongs in `crates/game-logic` (`#![forbid(unsafe_code)]`, hot-reloaded via `game-logic-dylib`). Use `myce check`, `myce test [filter]`, `myce audit [--region <slug>]`, and `myce export <native|macos-app|web|server>`. See `engine.ron` for multiplayer roles and the MCP port.

For local multiplayer, start the server with `--listen 127.0.0.1:8801` (WebSocket defaults to UDP port `+ 1`, override with `--ws-listen`), connect native clients with `--connect 127.0.0.1:8801`, and append `?connect=127.0.0.1:8802` for browser clients.
