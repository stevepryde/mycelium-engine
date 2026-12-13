## Mycelium game sessions

- **Start the game** — read `world.annotations.json`, run `myce dev` in the current T3 game thread and confirm game and agent connections with `myce status`. Busy includes the current turn. Reuse the session and leave it running. Use `myce dev --web` for a browser or `myce dev --host-only` for MCP alone.
- **Inspect what I'm looking at** — use `get_director_focus` and the selected object's lineage. Use `pick_pixel` in the Director view for a screen location.
- **Playtest this level** — history is read-only. Run simulation experiments on a temporary `fork_world` target. Always call `dispose_fork`, including on failure.
- **Process my Director queue** — the host delivers one explicit human submission per turn. Handle the current request and post progress and replies with `update_annotation`. Let the host deliver the next request. Never start work solely because an entry exists on disk.
- **Finish the session** — check `myce status` and let outstanding requests finish before stopping. Save lasting decisions, review and test the session changes, and commit them with related changes to `world.annotations.json`. Leave unrelated edits alone. Run `myce stop` and confirm with `myce status`. Push only when explicitly requested.

Read applicable world, area and object rules before changing the game. Consult notes as reference material. Use `list_annotations` and save lasting decisions on their targets with `add_annotation`. Keep development captures in `.mycelium/` untracked.

Use `myce check`, `myce test [filter]` and `myce audit [--region <slug>]` as appropriate. Use `myce export <native|macos-app|web|server>` for release builds. Gameplay logic belongs in `crates/game-logic` and hot reloads via `game-logic-dylib`. See `engine.ron` for multiplayer roles and the MCP port.

For local multiplayer, start the server with `--listen 127.0.0.1:8801` and the client with `--connect 127.0.0.1:8801`. For a browser client, add `connect=127.0.0.1:8801` to the launch URL's query parameters. Use the game's configured address when it differs.
