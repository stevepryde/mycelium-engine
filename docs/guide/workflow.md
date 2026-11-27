# Workflow

How to run the game, change it while it runs and check your work through
MCP.

## The dev host

`myce dev` (or plain `myce`) in the repository builds and runs the dev host,
which is this project's MCP server at `http://127.0.0.1:<mcp_port>/mcp`,
with `mcp_port` from `myce.ron`. It runs until Ctrl-C and stops the game
processes it started when it exits. It stays up while games are built,
started, stopped and crash, and several agent sessions may use it at once,
all seeing the same processes.

**A person may be watching and playing.** The game window is shared: the
person who started the dev host may be watching it or playing it while you
work, and their keyboard, mouse and controller reach the game as your
`inject_input` does. Keep `pause` short and `resume` when done; prefer
`run_tests` (separate headless worlds) for checking rules; use
`block_real_input` only while you drive the game yourself.

Connecting: Claude Code reads the project's `.mcp.json` (server `game`).
Codex takes, in its `config.toml`:

```toml
[mcp_servers.game]
url = "http://127.0.0.1:7801/mcp"
```

The dev host builds each game process with `cargo build -p <package>
--features editor` and runs it from the repository root with the role's
`args`. `myce.ron` names the roles it can start; `myce new` writes five:
`standalone`, `server` and `client` (topic `multiplayer`), and `web` and
`web-client`, the client shell in a browser page, alone or joining the
`server` (see [In a browser](#in-a-browser)). A change to `myce.ron` or to
the dev shell needs the dev host restarted.

## Edit an exported variable

Call `list_exports` to read the current values grouped by behaviour.
`describe_game` gives each export's type and default. For instance, call
`set_export` with `{"behaviour":"mover","name":"steps","value":20}`.
The next handler reads 20, even if you made the edit while paused.
With several processes running, pass the desired `process` id.

## Tools

Every tool that acts on a game takes an optional `process` id (from
`list_processes`). It defaults to the only process, or the only running
one; with several running, a call without it is an error result naming
them. A process that has exited or not connected gives an error result
saying so.

Lifecycle, run by the dev host:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `list_processes` | | See the roles and every process: id (`<role>-<n>` or custom `name`, such as `client-2` or `slot-a`), role, running or exited, pid, connected, a native process's durable `data_dir`, and a page's `url`. |
| `start_process` | `role`, `name` (optional) | Build and start a game under a new id (`<role>-<n>` by default, or `name` if given), beside any already running; for a browser role, serve a new page and open it. Reusing the `name` of an exited process starts a fresh run with its durable data directory. Returns once it has connected (or after 10 s), or with the compiler errors. |
| `stop_process` | `process` | Kill a game, or stop a page. Its logs stay readable. |
| `restart_process` | `process` | Stop, rebuild and start again under the same id, with a fresh world; a page loads itself again in its tab. Needed after changing `shells/`, `Cargo.toml`, or `canvas`, `tick_rate`, `start_scene` or `root` in `game.ron`. |
| `rebuild` | `role` (default all) | Build without starting, to see compiler errors. |
| `read_logs` | `process`, `tail` (default 200), `errors_only` | Read the game's output, script `print`s and every diagnostic, oldest first. |
| `export` | `target`: `native`, `macos-app`, `web` or `server` | Build a release into `export/<target>/`. See [Export](#export). |

Observe:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `screenshot` | | See the last rendered frame, as a PNG at canvas size. |
| `query_entities` | `component`, `prefab` (substring), `limit` (default 100) | Find entities: id, prefab, parent, component names, behaviours. |
| `inspect_entity` | `entity` | Read one entity: every component and value, parent, children, behaviours, world transform. |
| `scene_info` | | The process's `role` (`standalone`, `server` or `client`) and `players`; on a client its `connection` (connecting, joined as which player, or why not). Current scene and its entity, start scene, root entity, tick, paused, every prefab. |
| `performance` | | Tick, paused, entity count, mean and max step times; with a window also fps and frame times. |
| `read_trace` | `entity`, `event`, `exclude`, `changed`, `limit` (default 20) | Read the most recent events, the handlers that ran and what they changed, and whether an input action came from you or the person. |

Control:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `pause`, `resume` | | Stop and restart the fixed step. Drawing, tools and reload go on while paused. `resume` also gives real input back. |
| `step` | `ticks` (1 to 10000, default 1) | Pause, then advance exactly that many steps, and stay paused. It answers once every step has run. |
| `play_script` | `code`, `ticks` (1 to 10000) | Pause, then run up to `ticks` steps while running a Nybl controller script before each step to read the live world and drive input with `set_action`, stopping early on `stop(value?)`. |
| `inject_input` | `action`, `state`: `press`, `release` or `tap` (default) | Play, as the process's player: `press` holds an action until `release`; `tap` holds it for exactly one step, the next one, even if that step comes later from `step`. On a client it is that client's player's input on the server. An undeclared action is an error result. |
| `block_real_input` | `blocked` (default `true`) | Take the controls: the real keyboard, mouse and controllers are ignored, so only `inject_input` drives the game. `blocked: false` or `resume` gives them back; on a client, which refuses `resume`, only `blocked: false`. |
| `eval` | `code` | Run Nybl against the live world: read anything, try a change. |
| `load_scene` | `scene` | Replace the scene with a prefab now. Returns the new scene entity's id. |
| `spawn_prefab` | `prefab`, `x`, `y`, `z` | Spawn one prefab under the scene. Coordinates use `transform3d` if the prefab has it or you pass `z`. Omitted axes keep their authored values. Returns its id. |

Isolate:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `snapshot_world` | `name` (default `s1`, `s2`, ...) | Keep the world's state in the game process's memory under that name. |
| `restore_world` | `snapshot` (default the latest) | Put the world back to a snapshot. |
| `run_tests` | `filter` | Run the game tests headless, each in a world of its own. The running world is untouched. |

Reference:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `reload_status` | | What the last reload loaded, the settings that need a restart, and every file that fails to load now. **Call it after every save.** |
| `describe_game` | | Read what the loaded content declares, with each behaviour's wiring, and the host and test APIs. |
| `read_guide` | `topic` (default `overview`) | Read these guides: `overview`, `world`, `builtins`, `3d`, `audio`, `workflow`, `multiplayer`. |

### Stepping

`step` with many ticks fast-forwards: the steps are spread over frames, as
many per frame as fit in about 12 ms, so the window keeps drawing and the
game visibly runs faster than real time. The answer comes when the last
step has run and says how long it took:

```text
stepped from tick 462 to tick 3462 in 6.58 s; paused
```

A `screenshot` after it shows the world as the steps left it. Every call
and file change that arrives while it runs waits and is handled after it,
in order, so a `pause`, `resume` or `inspect_entity` made meanwhile sees
the steps done. How fast it goes depends on the game: `performance` gives
the time of one step; ask for fewer ticks when a step is slow, as a call
not answered within 2 minutes is an error result (the steps still run).

### Scripted play

`play_script` drives the live game across many ticks in a single MCP call:
it pauses the simulation, compiles `code` once, and runs it before each fixed
step (up to `ticks`, spread over frames at ~12 ms per frame so the window keeps
drawing). Real keyboard, mouse, and controller input does not overwrite what
the script sets while it runs, and any actions left held by the script are
released automatically when it finishes, stops early, or fails.

- **Scope & API**: `step` is the 0-based tick index within the call. The script
  has the read-only host API (`get`, `find`, `ask`, `world_position`,
  `raycast3d`, `action_held`, `tick`, `dt`, `print`, and the rest, plus
  leading `use` imports), `set_action(action, held, value?, player?)`, and
  `stop(value?)`. Direct world-mutating functions (`set`, `spawn`, `remove`,
  `send`, `load_scene`, `random`, ...) are refused.
- **Stopping early**: calling `stop(value?)` ends the run immediately without
  advancing that step and returns `value` (or `null`) as `result`.
- **Return value**: JSON with `from_tick`, `to_tick`, `ticks_run`, `stopped`,
  `result`, `output` (collected `print` lines), and `seconds`, leaving the game
  paused. On a compile or runtime error, the run stops immediately, releases
  held actions, stays paused, and returns an error with the tick, line,
  message, and any prints.

### Taking the controls

Real input works unless you block it. To test a control without the
person's key presses mixing in: `block_real_input`, then `inject_input`
with `pause` and `step` as needed. Blocking lasts until
`block_real_input` with `blocked: false`, `resume`, or a restart of the
process; `pause` and `step` leave it as it is. While blocked, the person's
keys do nothing. In `read_trace`, each `action_pressed` and
`action_released` event has `input`: `injected` when only `inject_input`
held the action, `real` otherwise.

### The status line

The window shows a line at its bottom edge when the game is not simply
running: paused by you, fast-forwarding (`step 975 of 3000`), real input
blocked, or how many game files fail to load. It is only for the person
watching: `screenshot` never contains it.

### Several processes

A networked game runs as a `server` and a `client` per player, all at once
(topic `multiplayer`). Pass `process` to every game tool. Each role refuses
the tools it cannot answer, with an error naming the process to call
instead:

| Role | Refuses |
| --- | --- |
| `server` | `screenshot`, `inject_input`, `block_real_input`: it has no window or input. |
| `client` | `pause`, `resume`, `step`, `play_script`, `load_scene`, `spawn_prefab`, `restore_world`: they change the server's world. |

A client holds only replicated components, so read game state with
`inspect_entity` and `eval` on the server, and see what a player sees with
`screenshot` on a client. A client's `eval` may change only what is not
replicated. On a client, `block_real_input` with `blocked: false` gives the
controls back.

**Tools change only the running world.** What `eval`, `spawn_prefab`,
`load_scene`, `inject_input` and `restore_world` do is never saved and is
gone when the process restarts. Files are the only source of truth: to keep
a change, edit the file.

### Per-process development save data

Every native process started by the dev host gets its own durable directory at
`.mycelium/data/<id>/` (ignored by Git), passed in `MYCELIUM_DATA_DIR` and
reported in `data_dir` by `start_process` and `list_processes`. A game shell can
read it with `mycelium_engine::dev_data_dir()` and route its save adapter there
when present (in release builds without `editor` and on `wasm32`,
`dev_data_dir()` always returns `None`).

Pass `name` to `start_process` (1–64 ASCII letters, digits, `-` or `_`) when you
want isolated save slots across restarts or across multiple windows — for
example `slot-a` and `slot-b`. The directory survives `restart_process` and
`stop_process` followed by another `start_process` with the same `name`.

## In a browser

A role with `browser: true` in `myce.ron` runs the client shell as a page in
the person's browser instead of a window. It is a development build with
the editor, so hot reload and every game tool work on it as on a window.
(The `web` export is a release without the editor: see [Export](#export).)

```ron
"web": (package: "client", browser: true),
"web-client": (package: "client", browser: true, args: ["--connect", "127.0.0.1:8801"]),
```

- A browser role's `args` must be `--name value` pairs. Each becomes a
  query pair in the page address: `--connect 127.0.0.1:8801` gives
  `connect=127.0.0.1:8801`, which makes the page a client of that server
  (topic `multiplayer`), refusing what a client refuses. `start_process`
  refuses any other `args`.
- `start_process` builds the shell for the browser, serves it from the dev
  host and opens it in the person's browser, which needs WebGPU. The build
  needs `rustup target add wasm32-unknown-unknown` once, and the first one
  is slow. A dev host started with `BROWSER=none` opens nothing: open the
  `url` yourself or ask the person to.
- The page is a process like any other, `web-1` say, with `"pid": null` and
  its address in `"url"`. It is `running` from `start_process` until
  `stop_process`, with or without a tab; `connected` says whether a tab has
  it open now.
- **No tab attached** (closed, or never opened): a game tool's error result
  gives the `url` to open. Opening or reloading that address attaches a tab
  again under the same id, with a fresh world. A second tab at it replaces
  the first, which stops.
- `restart_process` rebuilds, and the tab loads itself again (a new tab is
  opened if none is attached). `stop_process` closes the page's channel: the
  game stops and the page says so.

What differs from a window:

- `run_tests` runs on the page's one thread: the page stops drawing until
  the tests are done.
- `read_logs` has no `[stderr]` lines. A page's log is what it sends (prints,
  diagnostics, a panic or a failure to start) and the dev host's `[host]`
  lines.
- A background tab gets about one frame a second from the browser, and the
  page answers tools once a frame: keep its tab visible while you work on it.

## Hot reload

The dev host watches `game/`. Each saved change reaches every running game
and is applied between two steps, also while paused. The world keeps its
state. Only what derives from the change loads again:

| Changed | Loaded again |
| --- | --- |
| A behaviour | That behaviour. |
| A module | The module and every behaviour that imports it, directly or not. |
| A component | The component and the prefabs that give it values. |
| An event or ask | The declaration. |
| A prefab | The prefab, and every entity built from it is brought to the edit. |
| `game.ron` | The settings that apply live (topic `world`), and every behaviour if `max_script_steps` changed. |

A save that changes no definition reloads nothing. A behaviour that loads
again forgets which failures it has reported.

**A file that fails changes nothing.** A parse error, invalid data or a
script that does not load leaves the last version that loaded running. It
is reported once with its file and line, and nothing of it is applied.
Other files saved with it are not held back.

- A failed file is tried again on every later reload, so it loads as soon
  as what it was waiting for exists (a component it names, a module it
  imports) without being saved again. Save new declarations before, or
  with, the files that use them.
- A deleted file takes its definition with it only once nothing uses it.
  Until then the definition stays and each use is reported.
- A reload never changes scene, and never applies `canvas`, `tick_rate`,
  `start_scene` or `root`: `restart_process` for those, or `load_scene` to
  switch scene now.
- A reload does not touch `shells/`, `Cargo.toml` or `myce.ron`: those need
  `restart_process` (or a dev host restart for `myce.ron`).

**Did it load?** After each save, call `reload_status`. A tool call made
after a save always sees that save applied.

```json
{
  "failing": [
    "game/paddle/paddle.behaviour.nybl:8: Expected `)` but found `}`"
  ],
  "last_reload": {
    "changed": ["game/game.ron", "game/paddle/paddle.behaviour.nybl"],
    "reload": 6,
    "reloaded": ["settings `game`"],
    "settings_applied": ["title", "actions"],
    "settings_need_restart": ["canvas"],
    "tick": 4327
  },
  "recent_reports": [
    "tick 4327, reload 6: Content game/paddle/paddle.behaviour.nybl:8: Expected `)` but found `}`"
  ],
  "reloads": 6
}
```

- `failing` is every file that does not load now, each still running its
  last good version. Empty means everything on disk is loaded.
- `last_reload` is the latest reload, numbered: the files it saw change,
  the definitions it loaded again, and which changed `game.ron` settings
  it applied or left for a restart.
- `recent_reports` are the last 20 diagnostics other than prints, each with
  the tick it was made at, the number of reloads before it (`reload 0` is
  before any) and its kind: a `Script` entry is a handler failing at run
  time. Once a file loads again, the reports about it are dropped, so what
  is listed is about the code that runs now. `failing` is what fails now.

Then confirm the effect: `inspect_entity` for values, `screenshot` for
looks, `describe_game` for declarations.

### Live state under a changed definition

For each field of each entity, where "authored" is the value its prefab
gives the field:

1. A field still holding its authored value follows the prefab to the new
   authored value. An edited colour or size shows at once.
2. A field the game has changed keeps its value, if a field of that name
   remains and the value fits its new type. A moved position or a score
   stays.
3. Any other field takes the new authored value, or the declared default.

So when a component changes shape, an added field takes its default, a
removed field is dropped, and a renamed field is a removal and an addition.
When a prefab is edited, a component it gained is added and one it lost is
removed; the entity's behaviours become the prefab's; children are matched
by position in `children`: a new child is built and receives `spawned`, a
dropped one is removed. **Add new children at the end** to keep the others
matched. A child the game removed is not built again. Values given to
`spawn` as overrides count as changes by the game. Entities spawned with no
prefab follow rule 2 and the defaults.

To see an edit on a fresh world rather than the live one, `load_scene` the
scene again, or `restart_process`.

## Diagnostics

Every report has a kind, a file, a line and a message:

| Kind | Means | In `read_logs` |
| --- | --- | --- |
| `Content` | A file could not be loaded; or, on a client, a reload left content the server's state no longer fits (it waits for a fresh snapshot). | `error` |
| `Script` | A handler or answer failed, or a request could not be carried out. | `error` |
| `EventDropped` | An event was dropped at a loop bound; the chain of event names is given. | `warning` |
| `Wiring` | A change made a cycle in the event wiring possible. | `warning` |
| `Log` | A script called `print`. | `[info]` |

`read_logs` shows a diagnostic as one line, `warning` likewise:

```text
error game/ball/ball.behaviour.nybl:17: Can't read field `x` on none
```

`errors_only` keeps those lines, process exits and the reload lines
(``[info] reload 7 at tick 912: behaviour `ball` ``), so an error followed by
a reload of its file that lists nothing failing has been fixed. Prints show as
`[info] <value>`, the dev host's own lines as `[host] ...`, and the game's
raw output as `[stderr] ...`, which repeats each diagnostic and print with
its kind. The engine also reports
drawing problems (a bad colour, a missing texture) once each.

## Game tests

A test file is `<name>.test.nybl`, anywhere under `game/`. Each
`pub fn test_<something>()` in it is one test. Test files are never part of
the running game. Run them with `run_tests`; `filter` keeps the tests whose
name contains it: `"paddle::"` for one file, `"paddle::test_aim"` for one
test.

```nybl
// game/paddle/paddle.test.nybl
pub fn test_right_moves_the_paddle_right() {
    let paddle = spawn("paddle")
    set_action("right", true)
    step(30)
    // 30 steps of 1/60 s at 420 units a second.
    assert_near(get(paddle, "transform").position.x, 210.0, 0.001)
    set_action("right", false)
    step(10)
    assert_near(get(paddle, "transform").position.x, 210.0, 0.001)
}

pub fn test_aim_runs_across_the_paddle() {
    let paddle = spawn("paddle")
    assert_eq(ask(paddle, "aim", {"x": 0.0}), 0.0)
    assert_eq(ask(paddle, "aim", {"x": 30.0}), 0.5)
    assert_eq(ask(paddle, "aim", {"x": -500.0}), -1.0)
}
```

```nybl
// game/ball/ball.test.nybl
pub fn test_a_lost_ball_counts_a_miss_and_is_served_again() {
    load_scene("court")
    let ball = find("ball")[0]
    let score = find("score")[0]
    // Below the paddle, falling.
    set(ball, "timer", "running", false)
    set(ball, "transform", "position", vec2(0.0, 260.0))
    set(ball, "motion", "velocity", vec2(0.0, 300.0))
    step(10)
    assert_eq(get(score, "score").misses, 1)
    assert_eq(get(score, "text").text, "hits 0  misses 1")
    assert_eq(get(ball, "transform").position, vec2(0.0, 0.0))
    step(60)
    assert(get(ball, "motion").velocity.y > 0.0, "served downwards")
}

pub fn test_the_paddle_sends_the_ball_up() {
    load_scene("court")
    let ball = find("ball")[0]
    let score = find("score")[0]
    set(ball, "timer", "running", false)
    // Above the paddle's right half, falling.
    set(ball, "transform", "position", vec2(30.0, 180.0))
    set(ball, "motion", "velocity", vec2(0.0, 300.0))
    step(20)
    let velocity = get(ball, "motion").velocity
    assert(velocity.y < 0.0, "going up")
    assert(velocity.x > 0.0, "going right")
    assert_eq(get(score, "score").hits, 1)
}
```

- **Each test runs in a new world** built from the content on disk,
  holding only a bare root entity: the `root` prefab is not built and
  `start_scene` is not loaded. Put in what the test needs with `spawn` or
  `load_scene`, or call `boot_game()` on a fresh test world to boot the
  configured `root` prefab on `root()`, load `start_scene`, and queue their
  startup events just as a standalone launch does. Nothing carries over
  between tests.
- Every test world starts from seed 1, so a test gives the same result every
  run. `seed(n)` restarts the random stream from `n`.
- A test takes no parameters. Helpers are plain `fn`; any other `pub fn` is
  an error. The top level takes `fn`, `const`, `struct`, `enum`, methods
  and `use`, as a module does.
- A test fails at the first assertion that does not hold or the first
  error, and cannot catch either. One failing test, or one test file that
  does not load, never stops the others.
- The world is standalone: every behaviour runs, whatever its side, and
  player 1 is there, whose `player_joined` the first `step` delivers.
  `join_player` adds more.
- A test has the host API of a behaviour, without `components`, `side` and
  `me`.
  `tick()` is 0 until the first `step`. **Its requests happen at once:**
  `spawn` returns an entity that exists, `set` has changed the field and
  `load_scene` has loaded the scene when the call returns. Events, including `spawned`, are delivered by the next
  `step`. `set`, `remove` and `send_to` on an entity that does not exist,
  and `set` on an entity without that component, fail at that line.
- `max_script_steps` applies to the test function itself, not to the
  handlers that run inside `step`.

Test-only functions:

| Function | Does |
| --- | --- |
| `boot_game()` | Boots the configured game like a standalone launch: builds the `root` prefab on `root()`, loads `start_scene`, and queues their startup events ahead of `player_joined`. Call on a fresh test world (optionally after `seed(n)`) before spawning or loading a scene. |
| `step(n?)` | Advances the world by `n` steps (1 to 100,000; default 1). |
| `set_action(action, held, value?, player?)` | Sets a declared input action as a player would. `value` defaults to 1 when held, 0 when not; `player` to 1. |
| `join_player() -> Int` | Adds a player, as a connection to a server does, and returns its number. |
| `leave_player(player)` | Removes a player, as a closed connection does. |
| `seed(n)` | Restarts the random stream from seed `n`. |
| `assert(condition, message?)` | Fails unless `condition` is `true`. |
| `assert_eq(actual, expected)` | Fails unless equal: `1 == 1.0`, lists item by item, and components or vectors against records or maps of the same fields. |
| `assert_near(actual, expected, tolerance)` | As `assert_eq`, with numbers equal when within `tolerance`. Use it for anything computed from floats. |

A component from `get` equals a map that names every field, in any order
and at any depth. Compare a `Vec2` with `vec2(x, y)` or `{"x": x, "y": y}`,
and a `Vec3` with `vec3(x, y, z)` or `{"x": x, "y": y, "z": z}`.

```nybl
assert_eq(get(game, "game"), {"score": 0, "lives": 3, "state": "serve"})
assert_near(get(ball, "transform").position, vec2(0.0, 208.0), 0.01)
```

The failure names the first field that differs, or that one side lacks:
``assert_eq failed at `lives`: expected 3, found 2``. To check only some
fields, compare them one by one: `assert_eq(get(game, "game").lives, 3)`.
Only the assertions compare this way: in a script, `==` between a
component and a map is `false`.

The report, with empty fields left out (here after the paddle was
widened to 240, one of the four tests shown):

```json
{
  "passed": 3, "failed": 1,
  "tests": [
    {
      "name": "paddle::test_aim_runs_across_the_paddle",
      "at": "game/paddle/paddle.test.nybl:13",
      "passed": false,
      "failure": {
        "at": "game/paddle/paddle.test.nybl:16",
        "message": "assert_eq failed: expected 0.5, found 0.25",
        "expected": 0.5, "actual": 0.25
      }
    }
  ],
  "problems": ["game/ball/ball.test.nybl:3: Expected a name but found `{`"]
}
```

- `at` is where the test function starts; `failure.at` where it failed.
  An error that is not an assertion has only `at` and `message`.
- `diagnostics` is what the test's world reported: a handler that failed,
  and its `print`s as `<file>: <value>`. A test with diagnostics still
  passes if its assertions hold.
- `problems` lists test files that could not load; their tests do not run.
- `content` is what loading the game reported, such as a wiring cycle.

Write a test for each rule a behaviour implements, before or with the
behaviour. A failing test whose diagnostics name a behaviour's line
usually means the handler under test failed, not the assertion.

## Eval

`eval` runs a Nybl snippet against the live world, between steps, and
returns the value of its last expression as JSON, with what it printed.

```nybl
get(find("score")[0], "score")
```

```json
{ "value": { "hits": 3, "misses": 1 }, "output": [] }
```

```nybl
let ball = find("ball")[0]
set(ball, "motion", "velocity", vec2(0.0, -300.0))
```

- It has the host API of a behaviour without `components` and `me`, and may
  `use` the game's modules.
- Its requests are carried out at once when it ends normally, in order;
  while it runs, `get` shows the world as it was. `load_scene` loads the
  scene then. Events it sends are delivered by the next step.
- A snippet that fails changes nothing and gives an error result:
  `eval failed at line 2, nothing changed: <message>`, then what it printed
  so far. A request naming what is not there fails at its line.
- Nothing it declares outlives it, and nothing it changes is saved.

## Snapshots

`snapshot_world` keeps the whole world state in the game process under a
name (`{"name": "before_jump"}`, or `s1`, `s2`, ... by default; a name in
use is replaced). It holds the latest 16 and loses them when the process
exits. `restore_world` puts one back (`{"snapshot": "before_jump"}`, or the
latest). Restoring and stepping gives exactly the world that stepping the
original gave: the same entities, values, random draws and events, step
after step.

A snapshot holds world state only: entities, components, exported variables, the queued events,
input action state, the tick and the random stream's position. Definitions
and scripts come from files, so a snapshot can be restored after you edit a
behaviour, and the restored world runs the new code. When a declared component,
event or behaviour export has changed shape since the snapshot was taken,
restore applies the same compatibility policy as hot reload: matching saved
fields and exports whose values still fit their declared type are kept,
removed ones are dropped, and added or type-changed ones take the entity's
current prefab-authored value (for components) or the declared default. A
restore is refused, and the world left as it was, when the snapshot names
something that is not loaded: a component or queued event no longer declared;
a behaviour not loaded; an input action no longer declared; a pending scene
that is not a loaded prefab. The error result names what does not fit:

```text
snapshot `before` was not restored, and the world is unchanged: entity 12: component `score` is not declared
```

On a server the players are its connections: a restore keeps them joined
and holding what they hold now, and a snapshot taken with other players
than are joined now is refused (topic `multiplayer`).

A prefab edited since does not stop a restore; its entities come back as
they were.

## The trace

`read_trace` returns the most recent events, oldest first: the last
`limit` (default 20) of those that match its filters, and `matching`, how
many matched. Each entry is one delivered event, the handlers that ran for
it and what each changed. Empty fields are left out. Here,
with `{"event": "hit", "limit": 1}`, the ball's `collision` handler (event
47, `ball.behaviour.nybl` line 18) sent `hit`, and the score's handler
changed two fields:

```json
{
  "matching": 4,
  "events": [
    {
      "id": 48, "tick": 4314, "event": "hit",
      "cause": { "id": 47, "event": "collision", "entity": 20, "behaviour": "ball", "line": 18 },
      "handlers": [
        {
          "entity": 21, "behaviour": "score",
          "changes": [
            { "entity": 21, "component": "score", "field": "hits", "old": 0, "new": 1 },
            { "entity": 21, "component": "text", "field": "text", "old": "hits 0  misses 2", "new": "hits 1  misses 2" }
          ]
        }
      ]
    }
  ]
}
```

- Filters: `event` keeps events of that name; `exclude` (a list of names)
  leaves events out; `entity` keeps events sent to that entity or with a
  handler that touched it, and only those handlers; `changed` (`"score"`
  or `"score.hits"`) keeps handlers that changed that component or field,
  and the events that have one.
- **What happened to this entity?** `{"entity": 20, "limit": 50}`. If a
  handler changes it on every `tick` (a paddle that is moving), the
  answer is all `tick`: add `"exclude": ["tick"]` for everything else.
- **`tick` is kept only where it did something.** A `tick` handler that
  changed nothing, requested nothing and had no failure is not recorded,
  and a `tick` in which no handler did anything is not in the trace. So a
  `tick` handler missing from the trace either did nothing or is not
  attached (`inspect_entity` shows `behaviours`). Every other event is
  recorded whole, with the handlers that ran and changed nothing.
- `target` is the addressed entity; absent for a broadcast. `payload` is
  absent when empty.
- `cause` is the handler that sent the event: the event it was handling,
  its entity, behaviour and script line. It is absent for events from the
  engine or from tools: `tick`, input, a scene change, eval.
- `input` on an `action_pressed` or `action_released` event: `injected`
  when only `inject_input` held the action, `real` when the keyboard,
  mouse or a controller did.
- `changes` are the fields a handler changed, `old` to `new`, both always
  present (an empty string is shown as `""`): its own through
  the returned `me`, others through `set`. `spawned`, `removed`, `sent` and
  `scene` are what it requested.
- `failures` holds every failure inside the handler: its own error, a
  failed or refused ask, a request that could not be carried out, an event
  dropped at a bound. A failed handler has no changes or requests.
- An event nothing handled appears without `handlers`. `tick`,
  `action_pressed` and `action_released` are only sent, and so only
  traced, while some behaviour handles them.
- Not traced: what engine systems (movement, collision, timers), eval and
  the tools change.
- The trace holds 4,096 records for each event name, an event and a
  handler run counting one each; past that the oldest events of that name
  drop off whole. A busy event cannot push out a rare one: with a handler
  that changes something on every `tick`, `tick` goes back about half a
  minute, and a `hit` or `action_pressed` from minutes ago is still
  there. Event `id`s count every delivery, so they have gaps.

## Debugging

- **Nothing changed after a save.** `reload_status`: a file in `failing`
  did not load and its old version still runs. A file missing from
  `last_reload.changed` was not seen: check it is under `game/` and its
  name has the right kind suffix. A setting in `settings_need_restart`
  needs `restart_process`.
- **A handler does not run.** The event must be declared, the function must
  be `pub fn on_<event>(me, event)`, the behaviour must be attached to the
  entity (`inspect_entity` shows `behaviours`), and an addressed event must
  go to that exact entity. `read_trace` shows whether the event was
  delivered and which handlers ran (for `tick`, only the handlers that
  did something).
- **A handler runs but nothing changes.** It failed (an `error` line for
  its script in `read_logs`, `failures` in `read_trace`: a failed handler
  changes nothing), or it changed a copy (`let p = me.transform.position` then `p.x =
  ..` changes only `p`; assign `me.transform.position = p`).
- **Which handler changed this field?** `read_trace`, and look for the
  field in `changes`. If no handler did, an engine system did: `motion`
  moves `transform.position`, `bounce` rewrites `motion.velocity`, timers
  write `timer`.
- **What caused this event?** Follow `cause` back through the trace by
  event `id`.
- **Nothing is visible.** `screenshot`; then `query_entities` to see the
  entity exists; `inspect_entity` for its world transform. Check it has a
  drawing component, that its position is in view (topic `builtins`,
  camera: without a camera entity, (0, 0) is the top-left corner), its
  colour is valid and its `z` is not under something else.
- **Something passes through a wall.** Both need `collider`; the mover needs
  `motion`, and neither may be a `trigger`. A collider without `motion` on
  either side reports nothing.
- **Events dropped.** The `warning ... dropped` line names the chain: a
  handler sends an event that leads back to itself. Break the cycle or guard it with
  component state.
- **Reproduce a bug exactly.** `pause`, `block_real_input`,
  `snapshot_world`, then `step` with `inject_input` until it happens,
  reading `read_trace` as you go. `restore_world` and step again to replay
  it; edit the script in between to test a fix against the same world.
  `resume` when done: it gives the person back the game and their controls.
- **Fix a bug for good.** Write a game test that fails because of it, fix
  the script, and run the test.

## Export

`export` with `target` `native`, `macos-app`, `web` or `server` (or
`myce export native|macos-app|web|server` in the repository, with no dev host or agent
needed) builds a role's shell in release mode without the `editor` feature
and replaces `export/<target>/`: the `standalone` role's for `native`,
`macos-app` and `web`, the `server` role's for `server`. Export packs `game/`
into `game.bundle` without `*.test.nybl` files and hidden files. Export builds only the
target asked for and runs no tests: run `run_tests` first. A failed export
returns the compiler's errors and leaves the last export in place.
`export/` is ignored by Git.

- `native`: `export/native/` holds the executable, named after the
  repository directory, and `game.bundle`. Copy that directory anywhere
  and run the executable: it reads the bundle beside it, needs no project
  directory or Rust toolchain, and opens no control channel.
- `macos-app` (macOS only): `export/macos-app/<Title>.app/` packages the
  standalone executable in `Contents/MacOS/`, `game.bundle` in
  `Contents/Resources/game.bundle` (with no symlink beside the binary, so
  `codesign --verify --deep --strict` accepts it), an `Info.plist` using
  the `title` from `game.ron`, and `Contents/Resources/icon.icns` when
  `icon.icns` or `game/icon.icns` exists. The macOS standalone loader
  reads `game.bundle` beside the executable first and falls back to
  `Contents/Resources/game.bundle` inside an `.app` bundle.
- `web`: `export/web/` holds `index.html`, `game.js`, `game_bg.wasm` and
  `game.bundle`, to host as static files from any server and under any
  path. It needs `rustup target add wasm32-unknown-unknown` once; the
  first web export takes about half a minute more. To try it locally,
  serve the directory and open it in a browser with WebGPU:

  ```sh
  cd export/web && python3 -m http.server 8000   # then open http://localhost:8000
  ```

  Opening `index.html` as a file does not work: the page fetches the wasm
  and the bundle. Script `print`s and errors go to the browser console. A
  browser without WebGPU, or a missing bundle, gets a message on the page.
  `?connect=<host:port>` in the page address joins a server.
- `server`: `export/server/` holds the headless server, `<project>-server`,
  and `game.bundle`. It needs no GPU or window: `./pong-server --port 7813`.
  Native clients join with `--connect <host>:7813` (topic `multiplayer`).

## Building a feature

The paddle game was built in this order, checking after each step:

1. The scene and the paddle: the actions and `start_scene: "court"` in
   `game.ron`; `paddle.component.ron`, `aim.ask.ron`,
   `paddle.behaviour.nybl`, then the paddle prefab (a prefab naming a
   behaviour that is not loaded yet fails); a `court.prefab.ron` holding
   the camera and the paddle. `reload_status`, then `load_scene` `court`
   (a changed `start_scene` waits for a restart), `screenshot`: the paddle
   shows.
2. `paddle.test.nybl`. `run_tests` with filter `paddle::`; then
   `inject_input` `right` with `press`, `step` 30, `inspect_entity`, and
   `release`.
3. Walls, then the ball and its serve: `screenshot` a few times while it
   runs, or `pause` and `step`.
4. Events `hit` and `missed`, the score, the pit and the module, with
   `ball.test.nybl`. `run_tests`.

Commit when the tests pass and the game looks right.
