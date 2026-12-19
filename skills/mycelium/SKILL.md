---
name: mycelium
description: Create or initialize Mycelium Engine games, run a development session, inspect the player's Director view, playtest a level, handle Director requests, or finish a session. Use for Mycelium projects and explicit Mycelium requests, including in an empty folder.
---

# Mycelium games

Locate the nearest game root containing `engine.ron`. Read its `AGENTS.md` and relevant `world.annotations.json` entries before changing the game. Apply world, area, and object rules; treat notes as reference material.

For full API, RON schema, CLI, and MCP tool details, read `docs/README.md` in the Mycelium Engine checkout (`skills/mycelium` lives inside that checkout).

## Bootstrap

- Use the installed `myce`. If missing, locate the engine checkout (the source of this skill is `skills/mycelium` in that checkout) and run `cargo run --manifest-path <engine>/bins/myce/Cargo.toml -- <args>`, or install with `cargo install --path <engine>/bins/myce --locked` when authorized.
- Use `myce new <folder>` (or `myce new .` in an empty folder) for a new game, and `myce init` in a populated repo or to refresh an existing game's agent/MCP files. Keep unrelated Cargo workspaces intact by using a separate subfolder.
- Pass `--2d` for 2D, `--engine <path>` for a local engine checkout, and `--port <n>` if another game owns port `7801`.
- Read the generated `AGENTS.md`. When asked to build a game, implement playable behavior in `crates/game-logic` and `world/`, then launch and verify it — scaffolding alone is only setup.

## Start the game

Run `myce dev` (or `myce dev --web` for WebGPU, `myce dev --host-only` for MCP alone). Reuse an existing session and confirm process/agent status with `myce status`. Leave the game running for the player. In T3 Code, run `myce dev` from the game's thread to connect Director delivery; if a browser tab is still waiting, open the printed URL.

## Inspect what the player sees

Use `list_processes` to pick the game and `get_director_focus` for its camera, inspected tick, pins, zones, and clips. Resolve targets with `inspect_entity` and their source lineage. For a screen coordinate, call `pick_pixel` with `view: "director"` and actual viewport dimensions. Use `observe_view` for extra angles without moving the human's camera.

## Playtest a level

Pick a concrete outcome and starting state. Call `fork_world` (`from: "director"`, `"tick:<n>"`, or `"live"`), pass the returned `fork_id` as `target` on every simulation call (`run_sequence`, `step_sim`, `run_probe`, `observe_view`), and always call `dispose_fork` on completion or error. Never mutate or rewind the player's live world for experiments. Use `myce test [filter]` or `myce audit --region <slug>` for offline checks.

## Process the Director queue

- Check `myce status` and `list_annotations`. For an active human instruction, set `status: "working"` via `update_annotation`, verify the change, and reply with `status: "ready"` or `"needs_input"`. Leave acceptance/resolution to the human.
- When the host is waiting for the current thread to go idle before delivering the next queued instruction, end the turn instead of draining `world.annotations.json` manually.
- Save lasting decisions as `note` or `rule` entries via `add_annotation`. Preserve human text and pass `revision` before editing.

## Finish the session

Check `myce status` and finish outstanding Director requests before stopping unless asked otherwise. Save decisions, run appropriate checks (`myce check` / `myce test`), commit session edits together with related `world.annotations.json` changes (excluding `.mycelium/` captures and unrelated edits), run `myce stop`, and confirm with `myce status`. Push only when requested.
