# mycelium-engine

The crate a game depends on. A game's shell names its content directory and
calls `run`; the engine loads the content, opens the window, runs the fixed
step and draws the world.

## Shell

```rust
// shells/client/src/main.rs
fn main() {
    if let Err(error) = mycelium_engine::run("game") {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
```

```toml
# shells/client/Cargo.toml
[features]
editor = ["mycelium-engine/editor"]

[dependencies]
mycelium-engine.workspace = true   # the game's Cargo.toml names the engine; Cargo.lock pins it
```

`run(content_dir)` runs a standalone process until its window closes. Where
it reads the game from:

- Built without `editor` (an exported release, or `cargo run -p client`):
  `game.bundle` beside the executable when there is one, so a release needs
  no project directory. A bundle that cannot be read is an error, not a
  reason to fall back to disk. Without a bundle it reads the content
  directory, and fails if there is none.
- Built with `editor` (under the dev host): always the content directory,
  so edits reload.

The content directory is relative to the working directory; the dev host
starts processes in the project root, so it is usually `"game"`. Every
content read, textures included, goes through one `ContentSource`. Settings come from
`game.ron`: `title` names the window, `tick_rate` sets the fixed step,
`canvas` sizes the canvas, `background` fills it and `actions` binds the
input actions. The same shell builds for the browser, where `run` reads the
game bundle instead (see [Running in a browser](#running-in-a-browser)).

Each step, the state of every action `game.ron` declares goes to
`World::set_action`, then the world steps once. Diagnostics from the world,
and the engine's own (a bad colour, a missing texture, an unknown binding),
go to stderr (in a browser, to the console) and, in editor builds, to the
dev host's `read_logs` and `reload_status`. Each drawing problem is reported
once. Editor builds keep the world's trace on.

## Running in a browser

The client shell needs no change: built for `wasm32-unknown-unknown` (a
binary crate; `wasm-bindgen` runs its `main` when the page loads the
module), `run` starts the game on the page and returns at once.

- Content is `game.bundle` (`mycelium_core::BUNDLE_FILE`), fetched from
  beside the page and unpacked into the world; sprite textures come from it
  too. `content_dir` only names the content in diagnostics (`game/ball/..`).
- The canvas fills the viewport and letterboxes the game's canvas; the
  fixed step, the input bindings and the action names are the native ones
  (`mycelium-client`'s README has the browser details).
- Diagnostics go to the browser console: a script's `print` with
  `console.log`, everything else with `console.error`. A panic is logged
  there too.
- When the browser has no WebGPU, or the bundle cannot be fetched or read,
  the page says so in place of the game.
- The `editor` feature is native only: a browser build has no control
  channel.

`mycelium_dev::web_export::export_web(project, package, bundle, out_dir)`
builds the shell in release mode without `editor` and writes the directory
to host: `index.html`, `game.js`, `game_bg.wasm` and `game.bundle`. Every
URL in it is relative, so it works from any static host and under any path.
It needs the Rust target (`rustup target add wasm32-unknown-unknown`) and
no `wasm-bindgen` command: the JS glue comes from
`wasm-bindgen-cli-support`, which the game's `Cargo.lock` holds at the
version of the `wasm-bindgen` the game links. `browser/` at the repository
root tests the exported examples in a browser.

## Features

| Feature | Adds |
| --- | --- |
| `editor` | The control channel (`mycelium-editor`): connects out to the dev host when started by one, polls it every frame (also while paused), answers its tools and receives file-change notices. Without it the crate does not depend on `mycelium-editor` and has no control channel. |

The dev host builds shells with `--features editor`; export builds without.

## Drawing

Each frame draws the `rect`, `circle`, `sprite` and `text` components
(described in `mycelium-core`'s `builtins/drawing.rs`):

- Placed by the entity's world transform, interpolated between the previous
  and the current step. A rect and a sprite rotate with it. A rect's size,
  a sprite's size and a text's height scale with it; a circle's radius
  scales by the larger axis.
- `z` orders items; every world item draws below every `screen: true` item,
  which is placed in canvas pixels, unaffected by the camera.
- Text is centred vertically on the entity; `align` places it left, centre
  or right of it.
- `color` is `#rrggbb` or `#rrggbbaa`. Anything else is reported and that
  item is not drawn.
- A sprite's `texture` is a path in the content directory, loaded on first
  use. One that cannot be loaded is reported and not drawn.
- The `camera` with the lowest entity id centres the view on its entity, at
  its `zoom`; with none, world (0, 0) is the canvas's top-left corner.
- The background is drawn under everything in view.

## Input bindings

`actions` in `game.ron` maps each action to binding names
(`mycelium_client::Binding::from_name`); an unknown name is reported against
`game.ron`.

| Kind | Names |
| --- | --- |
| Keys (W3C `KeyboardEvent.code`) | `KeyA`..`KeyZ`, `Digit0`..`Digit9`, `F1`..`F12`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `ShiftLeft`, `ShiftRight`, `ControlLeft`, `ControlRight`, `AltLeft`, `AltRight`, `Minus`, `Equal`, `Comma`, `Period`, `Slash` |
| Mouse | `MouseLeft`, `MouseRight`, `MouseMiddle`, `MouseBack`, `MouseForward` |
| Controller buttons | `PadSouth`, `PadEast`, `PadWest`, `PadNorth`, `PadDPadUp`, `PadDPadDown`, `PadDPadLeft`, `PadDPadRight`, `PadLeftTrigger`, `PadRightTrigger` (bumpers), `PadLeftTrigger2`, `PadRightTrigger2`, `PadLeftThumb`, `PadRightThumb`, `PadSelect`, `PadStart`, `PadMode` |
| Stick directions | `LeftStickUp`, `LeftStickDown`, `LeftStickLeft`, `LeftStickRight`, `RightStickUp`, `RightStickDown`, `RightStickLeft`, `RightStickRight` |

Controller bindings match every connected controller.

## Hot reload (editor builds)

A `files_changed` notice from the dev host is applied when the next frame
starts, between steps and also while paused: the paths under the content
directory go to `World::reload`, and a changed image is loaded again. A
changed `game.ron` applies `title`, `actions`, `background` and the loop
bounds at once; `canvas`, `tick_rate`, `start_scene` and `root` take a
restart, which `reload_status` says. The dev host sends the notice for an
edit ahead of any tool call made after it, so that call sees the edit; a
`screenshot` is answered with the frame drawn after it arrived.

## MCP tools the game answers (editor builds)

| Tool | Does |
| --- | --- |
| `screenshot` | PNG of the first frame drawn after the request, at canvas size |
| `pause`, `resume` | Stop and restart the fixed step; drawing and tools go on |
| `step` | Pause, then run `ticks` steps (1 to 10000, default 1) |
| `inject_input` | `press`, `release` or `tap` a declared action; a tap is held for the next step, even when that comes later from `step` |
| `performance` | Tick, paused, entity count, fps, and mean and max frame and step times over the last 120 |
| `query_entities` | Id, prefab, parent and component names; filter by `component` or `prefab` (substring); `limit` (default 100) |
| `inspect_entity` | One entity's components and values, parent, children, behaviours and world transform |
| `scene_info` | Current scene and its entity, start scene, root entity, tick, paused, every prefab |
| `load_scene` | Replace the scene with a prefab now |
| `spawn_prefab` | Spawn a prefab under the scene, optionally at `x`, `y` relative to it |
| `eval` | `World::eval` of `code`: its value as JSON and what it printed, or the failing line |
| `read_trace` | The trace (on in editor builds), filtered by `entity`, `event`, `exclude` (event names to leave out) and `changed` (`component` or `component.field`); the last `limit` events (default 20) |
| `snapshot_world`, `restore_world` | Up to 16 named snapshots held in the process (`name`, default `s1`, `s2`, ...); restore takes `snapshot` (default the latest) and refuses, unchanged, one that no longer fits |
| `run_tests` | `mycelium_core::run_tests` on the content, optional `filter`, on a thread with a 64 MiB stack; answered when done, while the game runs on |
| `describe_game` | Settings, actions, components, events, asks, prefabs, behaviours with their wiring, modules, event cycles, `HOST_API` and `TEST_API`, as compact JSON |
| `reload_status` | The last reload (files changed, definitions reloaded, settings applied or needing a restart), every content file failing to load with file and line, and the last 20 reports other than prints |

## Example

`examples/demo` is a small game repository of its own: content in `game/`,
a game shell and a dev shell. A lamp turns on and off with the `flip` action,
and a block slides on a tick behaviour. `lamp.test.nybl` holds a passing
test and one that fails on purpose, to show how a failure is reported.

```sh
cd crates/mycelium-engine/examples/demo
cargo run -p demo-game                      # play it
cargo run -p demo-dev                       # dev host: MCP at http://127.0.0.1:7811/mcp
```

Set `CARGO_TARGET_DIR` to the engine's `target/` to share its build.
