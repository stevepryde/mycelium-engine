# Overview

You are building a game with Mycelium Engine. The game is Nybl scripts
and RON data. It runs while you work on it: you edit files, the running game
reloads them, and you check the result through MCP tools.

These guides are the whole reference for this engine revision. You do not
need the engine's source. Read them with the `read_guide` tool:

| Topic | Read it for |
| --- | --- |
| `overview` | This page: the repository, the loop of work, the rules that bite. |
| `world` | Every file kind and its format, behaviours and the script host API, asks, modules, wiring, the step order. |
| `builtins` | The components and events the engine provides: drawing, camera, movement, collision, timers, input actions and binding names. |
| `3d` | Enable 3D rendering, author a scene and use models and a 2D HUD. |
| `audio` | Listener, 3D spatial and 2D ambient emitters, one-shot sound cues, hot reload and multiplayer audio. |
| `workflow` | The MCP tools and when to use each, hot reload, game tests, snapshots, eval, the trace, debugging. |
| `multiplayer` | The standalone, server and client roles, behaviour sides, replicated state, players, running and testing a networked game. |

Read `world` and `builtins` before writing game content, `workflow`
before your first check, `3d` before making a 3D game, `audio` before
adding sound, and `multiplayer` before making a game networked.

## The repository

One repository is one game.

```text
my-game/
  Cargo.toml        Cargo workspace; Cargo.lock pins the engine revision
  Cargo.lock        commit it
  myce.ron          dev host settings: MCP port, the roles it can start and their arguments
  .mcp.json         Claude Code's MCP configuration for this project
  AGENTS.md         short notes for agents
  CLAUDE.md         `@AGENTS.md`, so Claude Code reads the same notes
  shells/
    client/         the game executable: calls the engine with `game`; alone, or a server's client
    server/         the headless game server for networked play
    dev/            the dev host: this project's MCP server
  game/             the game; everything here hot reloads
    game.ron        settings: title, start scene, tick rate, canvas, input actions
    ...             your files, grouped by feature
```

Everything that makes the game what it is lives in `game/`. `shells/` holds
small Rust programs that link the engine. A 3D game enables `render-3d`
in the client shell's manifest once (topic `3d`). Changing a shell,
`Cargo.toml` or `myce.ron` needs a rebuild and restart.

## The loop of work

1. The user runs `myce dev` in the repository. It builds and runs the dev
   host, which serves MCP at the URL in `myce.ron`'s `mcp_port`
   (`http://127.0.0.1:<port>/mcp`) and stays up while games start, stop and
   crash.
2. Call `start_process` with role `standalone`. The dev host builds the game
   and starts it in a window; the call returns once it is connected. For a
   networked game, start a `server` and a `client` per player instead
   (topic `multiplayer`), and pass `process` to every game tool. Roles
   `web` and `web-client` run the same game in a browser page instead of a
   window (topic `workflow`).
3. Edit files under `game/` with your own file tools. Each saved change is
   applied to the running game between two steps, keeping the world's state.
   There are no file tools in MCP.
4. Check: `reload_status` for what the save loaded and which files fail,
   `read_logs` with `errors_only` for script errors, `screenshot` to see
   it, `inspect_entity` and `query_entities` for state, `run_tests` for the
   game's tests. Drive it with `inject_input`, `pause` and `step`.
5. Repeat. A file that fails to load changes nothing: the last version that
   loaded keeps running, and the error names the file and line.

The game in a window is a development build. It reads `game/` from disk and
connects to the dev host. Only the dev host starts it.

**A person may be watching, and playing, that same window while you work.**
Their key presses reach the game as yours do. So keep pauses short and
`resume` when you are done; check rules with game tests (`run_tests`, which
run in worlds of their own and leave the window alone) rather than by
pausing and stepping the live game; and take the controls with
`block_real_input` only while you drive the game with `inject_input`. A
line at the bottom of the window tells them when you have paused it, are
fast-forwarding it or hold the controls (topic `workflow`).

## Rules that bite

Each is explained where it belongs; these are the ones that cost the most
when missed.

- **Components hold per-entity state.** Use `export_var` for a variable
  shared by all entities running one behaviour. Both survive hot reload.
  Use `const` for constants.
- **A handler returns `me`.** `pub fn on_hit(me, event) { ...; return me }`.
  Returning nothing, or forgetting the `return`, fails the handler, and a
  failed handler changes nothing at all.
- **Effects are requests.** `spawn`, `remove`, `send`, `send_to`, `set` and
  `load_scene` happen after the handler returns. Inside it, `get` shows the
  world as it was when the handler started.
- **Event and ask names are literal strings.** `send("hit")`, never
  `send(name)`. A behaviour or module with a computed name fails to load.
- **Behaviours never import behaviours.** They share code through modules
  (`<name>.module.nybl`) and reach each other only through component data,
  events and asks.
- **Asks are read-only.** An answer may read but must not change anything:
  no `set`, `send`, `spawn`, `random`. Ask, then send an event to change
  something.
- **A file's kind comes from its name.** `ball.prefab.ron` is a prefab,
  wherever it is. Names are lower snake case and unique per kind.
- **No file may be named after a Nybl keyword.** `match.component.ron`,
  `for.prefab.ron` or `match.test.nybl` fail to load (`` `match` is a
  reserved word in Nybl ``). Use `pair_match`, `matched`. The list is in
  topic `world`.
- **Maths is methods on numbers.** `x.min(y)`, `x.abs()`, `angle.sin()`;
  `min(x, y)` fails with "Function `min` not found". `clamp` and `PI` need
  `use std.math`. Loops use `range(0, n)`, not `0..n`. Topic `world`, "What
  scripts can call", lists everything there is.
- **In 2D, y points down.** Positions are canvas units with +x right and +y down;
  "up" on screen is negative y. Rotations are radians, clockwise on screen.
  Velocities are units per second. Times are seconds. Colours are
  `#rrggbb` or `#rrggbbaa`.
- **In 2D, where (0, 0) is depends on the camera.** With a `camera` entity the
  view is centred on it; the template's start scene has one at (0, 0), so
  the visible area of a 960 x 540 canvas is x -480..480, y -270..270.
  Without a camera, world (0, 0) is the top-left corner of the canvas and
  the view is x 0..960, y 0..540.
- **Some settings need a restart.** `canvas`, `tick_rate`, `start_scene`
  and `root` in `game.ron` apply only when the game starts: call
  `restart_process` after changing them.
- **Game logic runs where the world has authority.** A behaviour without
  `side(..)` runs standalone and on a server, never on a client; a client
  draws what the server sends. A behaviour with another side may change
  only components that are not replicated, in every role (topic
  `multiplayer`).
- **Prefer engine systems to `tick` handlers.** Movement, collision, timers
  and drawing run in Rust. Set a velocity once rather than moving an entity
  every tick.
- **`{` in a string interpolates.** `"hits {hits}"` inserts the local
  variable `hits`. Only a plain variable name works inside the braces;
  write `\{` for a literal brace.

## The worked example

The guides build one small game across their examples: a paddle at the
bottom of a walled court, steered with the left and right actions; a ball
that bounces off the walls and the paddle; a pit below the paddle that loses
the ball; and a score line counting hits and misses.

```text
game/
  game.ron                      world: game.ron
  court/
    court.prefab.ron            world: prefabs and scenes (the scene)
    wall.prefab.ron             builtins: collision
    pit.component.ron           world: components
    pit.prefab.ron              builtins: collision
  paddle/
    paddle.component.ron        world: components
    paddle.prefab.ron           builtins: collision
    paddle.behaviour.nybl       world: behaviours
    aim.ask.ron                 world: asks
    paddle.test.nybl            workflow: game tests
  ball/
    ball.component.ron          world: components
    ball.prefab.ron             builtins: timers
    ball.behaviour.nybl         world: behaviours
    hit.event.ron               world: events
    missed.event.ron            world: events
    ball.test.nybl              workflow: game tests
  score/
    score.component.ron         world: components
    score.prefab.ron            world: prefabs and scenes
    score.behaviour.nybl        world: behaviours
  shared/
    launch.module.nybl          world: modules
```

Each file appears once, complete, in the guide and section named beside it.
