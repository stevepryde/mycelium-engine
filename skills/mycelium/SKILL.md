---
name: mycelium
description: Create or initialize Mycelium Engine games, run a development session, inspect the player's Director view, playtest a level, handle Director requests, or finish a session. Use for Mycelium projects and explicit Mycelium requests, including in an empty folder.
---

# Mycelium games

Locate the nearest game root containing `engine.ron`. Read its agent guide and relevant `world.annotations.json` entries before changing the game. Apply world, area and object rules. Notes are reference material.

## Bootstrap

- Use the installed `myce`. If missing, locate the engine checkout (the source of this skill is `skills/mycelium` in that checkout). Run `cargo run --manifest-path <engine>/bins/myce/Cargo.toml -- <args>` from the intended game folder, or install with `cargo install --locked --path <engine>/bins/myce` when authorized.
- Use `myce new <folder>` for a new game or `myce new .` in an empty folder. Use `myce init` in a populated repository or to refresh an existing game's agent setup. Keep an unrelated Cargo workspace intact by creating the game in a separate subfolder. Respect the requested project location.
- For a new workspace, use `--2d` for a 2D game, `--engine <path>` to select a local checkout, and `--port <n>` if another game owns the default port. Existing games keep their own dependencies and port.
- Read the resulting guide. When asked to build a game, implement the requested playable behavior in `crates/game-logic` and the world content, then run it. A scaffold alone is only setup.

## Start the game

Run `myce dev` in the game's T3 thread. Use `--web` for WebGPU or `--host-only` for MCP alone. Reuse the session. Confirm the process and agent with `myce status`. Busy can mean this very turn. A waiting browser still needs a tab. If offline, check the thread's checkout and agent availability before claiming delivery works. Leave the game running for the player.

## Inspect what I'm looking at

Use Mycelium MCP `list_processes` to select the intended game and `get_director_focus` for its camera, inspected tick, pins, zones and clips. Resolve a selection with `inspect_entity` and its source lineage. For a screen location use `pick_pixel` with `view` set to `director` and the actual viewport dimensions. Use `observe_view` for additional angles without moving the human's camera. If live tools are unavailable, distinguish saved context from the current view.

## Playtest this level

Choose a concrete outcome and starting state. Use `fork_world` from `director` for the inspected moment, `tick:<n>` for recorded history, or `live` for the current game. Pass the returned fork ID as `target` to every simulation action, including `run_sequence` and `step_sim`. Compare the observed result against the intended behavior. Always call `dispose_fork` on completion or error. Never rewind, advance or write a fork back to the player's game. Use `myce test [filter]` or `myce audit --region <slug>` for applicable offline checks.

## Process my Director queue

- Check `myce status` and `list_annotations`. The host schedules explicit submissions one at a time. For a delivered instruction, work on its ID and latest human reply. Set `working` via `update_annotation`, integrate and verify any delegated work, then post a reply with `ready` or `needs_input`. Leave acceptance to the human.
- When the host is waiting for this thread to become idle, end the turn so it can deliver the next request. Never drain the saved file as a task list. After a host restart or uncertain send, check the thread for prior delivery before an explicit retry in Director. Keep answers on the matching annotation.
- Save lasting decisions as notes or rules using `add_annotation` on the relevant object, area or world. Preserve human text and check revisions before editing.

## Finish the session

Check pending work before stopping. Leave an active queue running until the submissions are handled or the user explicitly asks to stop. Save decisions, review and test the session changes, and commit them with the related annotations according to the game's guide. Exclude unrelated changes and local captures. Run `myce stop` and confirm with `myce status`. Push only when requested.
