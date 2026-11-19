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
mycelium-engine = { git = "...", rev = "..." }
```

`run(content_dir)` runs a standalone process until its window closes. The
content directory is relative to the working directory; the dev host starts
processes in the project root, so it is usually `"game"`. Settings come from
`game.ron`: `title` names the window and `tick_rate` sets the fixed step.
`run` is native only for now.

Each step, the current input actions are fed to the world, then the world
steps once. Diagnostics from the world, and the engine's own (a bad colour, a
missing texture, an unknown binding), go to stderr and, in editor builds, to
the dev host's `read_logs`. Each drawing problem is reported once.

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

## Input bindings

Actions map to binding names (`mycelium_client::Binding::from_name`); an
unknown name is reported.

| Kind | Names |
| --- | --- |
| Keys (W3C `KeyboardEvent.code`) | `KeyA`..`KeyZ`, `Digit0`..`Digit9`, `F1`..`F12`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `ShiftLeft`, `ShiftRight`, `ControlLeft`, `ControlRight`, `AltLeft`, `AltRight`, `Minus`, `Equal`, `Comma`, `Period`, `Slash` |
| Mouse | `MouseLeft`, `MouseRight`, `MouseMiddle`, `MouseBack`, `MouseForward` |
| Controller buttons | `PadSouth`, `PadEast`, `PadWest`, `PadNorth`, `PadDPadUp`, `PadDPadDown`, `PadDPadLeft`, `PadDPadRight`, `PadLeftTrigger`, `PadRightTrigger` (bumpers), `PadLeftTrigger2`, `PadRightTrigger2`, `PadLeftThumb`, `PadRightThumb`, `PadSelect`, `PadStart`, `PadMode` |
| Stick directions | `LeftStickUp`, `LeftStickDown`, `LeftStickLeft`, `LeftStickRight`, `RightStickUp`, `RightStickDown`, `RightStickLeft`, `RightStickRight` |

Controller bindings match every connected controller.

## Pending core support

Three functions in `src/seams.rs` stand in for core API that is not there
yet:

- `presentation`: canvas size, background and the action table. Until
  `game.ron` has them: a 960×540 canvas, background `#101418`, and one
  action, `flip` (`Space`, `MouseLeft`, `PadSouth`).
- `feed_actions`: until the world takes action state, an action pressed in
  a step is sent as a broadcast event of the same name, if the game declares
  one.
- `reload`: until the world can reload, file changes are not applied (sprite
  textures under a changed path do load again).

## MCP tools the game answers (editor builds)

| Tool | Does |
| --- | --- |
| `screenshot` | PNG of the last rendered frame, at canvas size |
| `pause`, `resume` | Stop and restart the fixed step; drawing and tools go on |
| `step` | Pause, then run `ticks` steps (1 to 10000, default 1) |
| `inject_input` | `press`, `release` or `tap` a declared action; a tap is held for the next step, even when that comes later from `step` |
| `performance` | Tick, paused, entity count, fps, and mean and max frame and step times over the last 120 |
| `query_entities` | Id, prefab, parent and component names; filter by `component` or `prefab` (substring); `limit` (default 100) |
| `inspect_entity` | One entity's components and values, parent, children, behaviours and world transform |
| `scene_info` | Current scene and its entity, start scene, root entity, tick, paused, every prefab |
| `load_scene` | Replace the scene with a prefab now |
| `spawn_prefab` | Spawn a prefab under the scene, optionally at `x`, `y` relative to it |

`eval`, `read_trace`, `snapshot_world`, `restore_world`, `run_tests` and
`describe_game` are not implemented yet and answer so.

## Example

`examples/demo` is a small game repository of its own: content in `game/`,
a game shell and a dev shell. A lamp turns on and off with the `flip` action,
and a block slides on a tick behaviour.

```sh
cd crates/mycelium-engine/examples/demo
cargo run -p demo-game                      # play it
cargo run -p demo-dev                       # dev host: MCP at http://127.0.0.1:7811/mcp
```

Set `CARGO_TARGET_DIR` to the engine's `target/` to share its build.
