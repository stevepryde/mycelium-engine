# mycelium-engine

The crate a game depends on. A game's shell names its content directory and
calls the entry point of its role: `run` loads the content, opens the
window, runs the fixed step and draws the world; `serve` loads the same
content and steps the world with no window and no GPU.

A process runs in one role, and which is decided outside `game/`:

| Role | Started by | World |
| --- | --- | --- |
| standalone | `run`, with no `--connect` | its own |
| server | `serve`, listening on `--port <n>` (7777) | its own, sent to its clients |
| client | `run` with `--connect <host[:port]>`, or `?connect=` in a browser | a copy of its server's |

## Features

There is no default feature: a shell names its role's.

| Feature | Adds |
| --- | --- |
| `client` | `run`: the window or canvas, rendering and input (`mycelium-client`, so wgpu and winit), standalone or as a server's client (`mycelium-net`). |
| `render-3d` | Enables perspective rendering and GLB models for a shell with `client`. A 3D camera selects the 3D view and screen-space HUD. |
| `server` | `serve`: the headless fixed-step loop (`mycelium-server`) and the listener (`mycelium-net`). Without `client` the build compiles neither wgpu nor winit. Native only. |
| `editor` | For either role, the control channel (`mycelium-editor`): connects out to the dev host when started by one, polls it between steps (also while paused), answers its tools and receives file-change notices. A client built for the browser joins the dev host that serves its page (see [In a page the dev host serves](#in-a-page-the-dev-host-serves)). Without it the crate does not depend on `mycelium-editor` and has no control channel. |

The dev host builds shells with `--features editor`; export builds without.

Run `cargo test -p mycelium-engine` for both roles and their editor tools.
Add `--features render-3d` to exercise 3D placement, model loading and live
replacement through the offscreen GPU renderer.

## Shells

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
# The game's Cargo.toml names the engine; Cargo.lock pins it.
mycelium-engine = { workspace = true, features = ["client"] }
```

A server shell is the same with `serve` and `features = ["server"]`.

`run(content_dir)` runs a standalone process or a client until its window
closes, and `serve(content_dir)` a server until it is killed. Where they
read the game from:

- Built without `editor` (an exported release, or `cargo run -p client`):
  `game.bundle` beside the executable when there is one, or on macOS
  `Contents/Resources/game.bundle` when the executable sits in an `.app`
  bundle's `Contents/MacOS/`, so a release needs no project directory and a
  signed macOS `.app` needs no symlink beside the binary. A bundle that
  cannot be read is an error, not a reason to fall back to disk. Without a
  bundle it reads the content directory, and fails if there is none.
- Built with `editor` (under the dev host): always the content directory,
  so edits reload. In a browser, the files the dev host sends.

A game that cannot be read is `Error::Content`, whose message names the
bundle or directory and what is wrong with it; arguments the process cannot
use are `Error::Arguments`; a server that cannot listen is `Error::Listen`,
which names the port; window, GPU and renderer failures are `Error::Client`
(with `client`).

`run` takes `--connect <host[:port]>` and ignores every other argument: a
launcher may add its own, as macOS does. `--connect` with no address after
it is refused. `serve` takes `--port <n>` and nothing else: any other
argument is refused. Either refusal comes before the game is loaded.

The content directory is relative to the working directory; the dev host
starts processes in the project root, so it is usually `"game"`. Every
content read, textures included, goes through one `ContentSource`. Settings come from
`game.ron`: `title` names the window, `tick_rate` sets the fixed step,
`canvas` sizes the canvas, `background` fills it and `actions` binds the
input actions. The same shell builds for the browser, where `run` reads the
game bundle instead, or in an editor build on a page the dev host serves the
files it sends (see [Running in a browser](#running-in-a-browser)).

Each step, the state of every action `game.ron` declares goes to
`World::set_action`, then the world steps once. Diagnostics from the world,
and the engine's own (a bad colour, a missing texture, an unknown binding),
go to stderr (in a browser, to the console) and, in editor builds, to the
dev host's `read_logs` and `reload_status`. Each drawing problem is reported
once. Editor builds keep the world's trace on.

A standalone shell can call `run_with_observer("game", move |world| { ... })`
to read game-authored cues or persist selected component fields. The engine
calls the closure once after each completed fixed step, including editor
steps, on desktop and in the browser. The first call sees the result of the
first step. Use `World::field` to read a typed `Value` and `World::set_field`
to restore a field for the next step. Keep the callback short because it
runs on the game thread before drawing. Connected clients skip the callback.

When a shell stores save data on disk, `mycelium_engine::dev_data_dir()` returns
the durable per-process directory supplied by the dev host (`MYCELIUM_DATA_DIR`,
under `.mycelium/data/<id>/`) in native `editor` builds so separate named dev
windows keep isolated saves across restarts. Without the `editor` feature and on
`wasm32`, `dev_data_dir()` always returns `None`.

## Server

`serve` builds the world with `Role::Server`, so every behaviour runs but
those with `side("presentation")`, and steps it at `tick_rate` from the
monotonic clock (`mycelium-server` has the loop). Nothing is drawn and no
input is read. Diagnostics go where a standalone game's go.

- It listens for UDP and WebSocket clients on one port number
  (`mycelium_net::listen`): `--port <n>`, 7777 without it, and any free port
  with `--port 0`. A port it cannot listen on is an error that names it.
- Once listening it prints one line to stdout: the title, the port it got
  and the tick rate. Each thing the session does after that is one more
  line: a player joined or left, a client was refused and why.
- Every wake of the loop, also while paused, it takes what the clients sent
  (`ServerSession::receive`): hellos, input and closed connections. After
  every step it sends (`ServerSession::send`), so a client gets one delta
  for each step. While an agent has it paused it sends at the tick rate all
  the same: that is what welcomes a client that joins meanwhile, carries
  what a tool changed and keeps the connections alive.
- A client is compared by `content_hash` of what the server has loaded, and
  after a hot reload by the hash of what it then holds. Players that have
  joined stay.

## Client of a server

`run` with `--connect <host[:port]>` builds the world with `Role::Client`
and keeps a `ClientSession` with that server: UDP for `host[:port]` (port
7777 when it names none), WebSocket for a `ws://` URL. Only the
`presentation` and `any` behaviours run; the entities are the server's.

- Each frame begins by taking what the server sent. Each step gives the
  declared actions to the world, as standalone, and to the session, which
  sends the server what changed.
- **While it has not joined, the reason is on the canvas**: `Connecting to
  <address>` at first, and after a failure why it is not connected, in the
  middle of the canvas over whatever was last drawn. That is the server's
  own words when it refused the client (the game's files differ, another
  engine version, no room). The client tries again every two seconds and
  joins without a restart when the server is there. A `screenshot` shows the
  message. Each change (connecting, joined as which player, not connected
  and why) is also logged once, where a script's `print` goes.
- **What is drawn follows the server's state as it arrives**, not this
  process's own steps: from where a thing is drawn when new state arrives,
  it moves to its new place over the length of one step. State from another
  session (the server was restarted) or from an earlier tick (the server
  restored a snapshot) is drawn where it is at once.
- A hot reload gives the session the hash of what is now loaded, for its
  next hello, and asks for a snapshot if the world waits for one.
- When the window closes or the game quits (macOS's Quit included), the
  client closes its connection and the server lets its player go at once.
  The server notices a client that is killed when it stops answering, after
  10 s.

## Running in a browser

The client shell needs no change: built for `wasm32-unknown-unknown` (a
binary crate; `wasm-bindgen` runs its `main` when the page loads the
module), `run` starts the game on the page and returns at once.

- Content is `game.bundle` (`mycelium_core::BUNDLE_FILE`), fetched from
  beside the page and unpacked into the world; sprite textures come from it
  too. `content_dir` only names the content in diagnostics (`game/ball/..`).
  On a page the dev host serves, an editor build's content is the files the
  host sends instead (below).
- The canvas fills the viewport and letterboxes the game's canvas; the
  fixed step, the input bindings and the action names are the native ones
  (`mycelium-client`'s README has the browser details).
- Diagnostics go to the browser console: a script's `print` with
  `console.log`, everything else with `console.error`. A panic is logged
  there too.
- When the browser has no WebGPU, or the bundle cannot be fetched or read,
  the page says so in place of the game.
- `?connect=<host[:port]>` in the page address makes the page a client of
  that server, over WebSocket (`wss://` on an `https:` page); the value may
  also be a `ws://` or `wss://` URL, percent-encoded. Without it the page
  runs standalone.
- A build without `editor` has no control channel.

### In a page the dev host serves

An editor build on a page whose address names a dev host's process and
control channel, `?process=<id>&control=<ws url>`, is that host's process,
as a native process it spawned is. Without both parameters it runs as the
release page does.

- It connects to the control URL and says hello as `client` when the
  address has `connect=` and `standalone` otherwise, named by the page's
  title. It fetches no bundle: its content is the files under `game/` the
  host sends once it has welcomed the page, held in memory. The host sends
  changed files ahead of each `files_changed` notice, and the reload reads
  them, as natively it reads the disk.
- Every tool answers as it does natively (below). The status line shows on
  the page.
- Reports go to the console and to the host. A panic, and a failure to start
  (no WebGPU), also reach the host as an error log line, after which the
  page closes the channel: it cannot go on.
- When the host refuses the page, or cannot be reached, the page says so with
  the host's reason. When the channel closes after that (the host stopped the
  process, another page took its place, or the host exited), the game stops
  and the page shows `Stopped: <reason>`. `restart` from the host loads the
  page again.

`myce export web` builds the shell for the browser and writes the directory
to host (`mycelium-dev`'s README has the details). Every URL in it is
relative, so it works from any static host and under any path. `browser/`
at the repository root tests the exported examples in a browser.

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
starts (on a server, at the next wake of its loop), between steps and also
while paused: the paths under the content directory go to `World::reload`,
and a process with a window loads a changed image again. A changed
`game.ron` applies `title`, `actions`, `background` and the loop bounds at
once; `canvas` (with a window), `tick_rate`, `start_scene` and `root` take a
restart, which `reload_status` says. The dev host sends the notice for an
edit ahead of any tool call made after it, so that call sees the edit; a
`screenshot` is answered with the frame drawn after it arrived. A page
the dev host serves gets the changed files with the notice (see
[In a page the dev host serves](#in-a-page-the-dev-host-serves)).

## MCP tools the game answers (editor builds)

A standalone game answers them all.

- A server answers all but `screenshot`, `inject_input` and
  `block_real_input`, which need a window or input devices: it refuses
  those with an error that says to call them on a client.
- A client answers all but those that change the server's world: `pause`,
  `resume`, `step`, `play_script`, `load_scene`, `spawn_prefab` and `restore_world` are
  refused with an error that says to call them on the server process. Its
  `inject_input` is its own player's input on the server, `eval` reads its
  copy of the world and may change only what is not replicated, and
  `block_real_input` is lifted with `blocked: false` only, which is what
  its answer there says.

| Tool | Does |
| --- | --- |
| `screenshot` | PNG of the first frame drawn after the request, at canvas size |
| `pause`, `resume` | Stop and restart the fixed step; drawing and tools go on. `resume` also gives real input back |
| `step` | Pause, then run `ticks` steps (1 to 10000, default 1) |
| `play_script` | Pause, then run up to `ticks` steps (1 to 10000) executing Nybl `code` before each step (`set_action`, `stop`, read-only host API, `step` index); leaves the game paused |
| `inject_input` | `press`, `release` or `tap` a declared action; a tap is held for the next step, even when that comes later from `step` |
| `block_real_input` | Ignore the real keyboard, mouse and controllers until called with `blocked: false` or `resume` (on a client, `blocked: false`) |
| `performance` | Tick, paused, entity count, and mean and max step times over the last 120; with a window also fps and frame times |
| `query_entities` | Id, prefab, parent and component names; filter by `component` or `prefab` (substring); `limit` (default 100) |
| `inspect_entity` | One entity's components and values, parent, children, behaviours and world transform |
| `scene_info` | The process's role (`standalone`, `server` or `client`), its `players` (on a server those that have joined), on a client its `connection` (connecting, joined as which player, or why not), current scene and its entity, start scene, root entity, tick, paused, every prefab |
| `load_scene` | Replace the scene with a prefab now |
| `spawn_prefab` | Spawn a prefab under the scene, optionally at `x`, `y` relative to it |
| `eval` | `World::eval` of `code`: its value as JSON and what it printed, or the failing line |
| `read_trace` | The trace (on in editor builds), filtered by `entity`, `event`, `exclude` (event names to leave out) and `changed` (`component` or `component.field`); the last `limit` events (default 20) |
| `snapshot_world`, `restore_world` | Up to 16 named snapshots held in the process (`name`, default `s1`, `s2`, ...); restore takes `snapshot` (default the latest) and refuses, unchanged, one that no longer fits. A server keeps its players and their input through a restore, and refuses a snapshot taken with other players than are joined |
| `run_tests` | `mycelium_core::run_tests` on the content, optional `filter`, on a thread with a 64 MiB stack; answered when done, while the game runs on. A page has no threads: it runs them in the frame, and the game waits |
| `describe_game` | Settings, actions, components (`replicated: true` on those a server sends to its clients), events, asks, prefabs, behaviours with their `side` and wiring, modules, event cycles, `HOST_API`, `TEST_API` and `PLAY_SCRIPT_API`, as compact JSON |
| `reload_status` | The last reload (files changed, definitions reloaded, settings applied or needing a restart), every content file failing to load with file and line, and the last 20 reports other than prints |

## Example

`examples/demo` is a small game repository of its own: content in `game/`,
a game shell, a server shell and a dev shell. A lamp turns on and off with
the `flip` action, and a block slides on a tick behaviour. `lamp.test.nybl`
holds a passing test and one that fails on purpose, to show how a failure is
reported.

```sh
cd crates/mycelium-engine/examples/demo
cargo run -p demo-game                      # play it
cargo run -p demo-server                    # the same game, headless
cargo run -p demo-dev                       # dev host: MCP at http://127.0.0.1:7811/mcp
```

`myce.ron` names the roles `standalone`, `server` and `client`; the server
listens on port 7812 and the clients connect to it there. Flipping the lamp
on any client flips it for all: the lamp's behaviour runs on the server and
the colours it sets are replicated.

Set `CARGO_TARGET_DIR` to the engine's `target/` to share its build.
