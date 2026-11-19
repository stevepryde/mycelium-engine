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

Connecting: Claude Code reads the project's `.mcp.json` (server `game`).
Codex takes, in its `config.toml`:

```toml
[mcp_servers.game]
url = "http://127.0.0.1:7801/mcp"
```

The dev host builds each game process with `cargo build -p <package>
--features editor` and runs it from the repository root. `myce.ron` names
the roles it can start; the template has one, `standalone`. A change to
`myce.ron` or to the dev shell needs the dev host restarted.

## Tools

Every tool that acts on a game takes an optional `process` id (from
`list_processes`). It defaults to the only process, or the only running
one. A process that has exited or not connected gives an error result
saying so.

Lifecycle, run by the dev host:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `list_processes` | | See the roles and every process: id, role, running or exited, pid, connected. |
| `start_process` | `role` | Build and start a game. Returns once it has connected, or with the compiler errors. |
| `stop_process` | `process` | Kill a game. |
| `restart_process` | `process` | Stop, rebuild and start again under the same id. Needed after changing `shells/`, `Cargo.toml`, or `start_scene`/`root` in `game.ron`. |
| `rebuild` | `role` (default all) | Build without starting, to see compiler errors. |
| `read_logs` | `process`, `tail` (default 200), `errors_only` | Read the game's output, script `print`s and every diagnostic. **Check this after every save.** |

Observe:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `screenshot` | | See the last rendered frame, as a PNG at canvas size. |
| `query_entities` | `component`, `prefab` (substring), `limit` (default 100) | Find entities: id, prefab, parent, component names. |
| `inspect_entity` | `entity` | Read one entity: every component and value, parent, children, behaviours, world transform. |
| `scene_info` | | Current scene and its entity, start scene, root entity, tick, paused, every prefab. |
| `performance` | | Tick, paused, entity count, fps, mean and max frame and step times. |
| `read_trace` | `limit` (default 100) | Read the most recent events, the handlers that ran and what they changed. |

Control:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `pause`, `resume` | | Stop and restart the fixed step. Drawing, tools and reload go on while paused. |
| `step` | `ticks` (1 to 10000, default 1) | Pause, then advance exactly that many steps. It returns at once; the next tool call sees the steps done. |
| `inject_input` | `action`, `state`: `press`, `release` or `tap` (default) | Play: `press` holds an action until `release`; `tap` holds it for the next step only, even if that step comes later from `step`. |
| `eval` | `code` | Run Nybl against the live world: read anything, try a change. |
| `load_scene` | `scene` | Replace the scene with a prefab now. |
| `spawn_prefab` | `prefab`, `x`, `y` | Spawn one prefab under the scene, at `x`, `y` relative to it if given. Returns its id. |

Isolate:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `snapshot_world` | | Keep the world's state in the game process's memory; returns a snapshot id. |
| `restore_world` | `snapshot` | Put the world back to a snapshot. |
| `run_tests` | `filter` | Run the game tests headless, each in a world of its own. The running world is untouched. |

Reference:

| Tool | Arguments | Use it to |
| --- | --- | --- |
| `describe_game` | | Read what the running game declares: components, events, input actions, the host API. |
| `read_guide` | `topic` | Read these guides: `overview`, `world`, `builtins`, `workflow`. |

**Tools change only the running world.** What `eval`, `spawn_prefab`,
`load_scene`, `inject_input` and `restore_world` do is never saved and is
gone when the process restarts. Files are the only source of truth: to keep
a change, edit the file.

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
| `game.ron` | The settings, and every behaviour if `max_script_steps` changed. |

A behaviour that loads again forgets which failures it has reported.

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
- `start_scene` and `root` take effect at the next start; a reload never
  changes scene. Use `load_scene` to switch now.
- A reload does not touch `shells/`, `Cargo.toml` or `myce.ron`: those need
  `restart_process` (or a dev host restart for `myce.ron`).

**Did it load?** After each save, call `read_logs` with `errors_only`. A
file that failed shows as a `Content` entry naming the file and line; a
script that loaded but fails when it runs shows as `Script`. Nothing new
means it loaded. Then confirm the effect: `inspect_entity` for values,
`screenshot` for looks, `describe_game` for declarations.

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

Everything the game reports reaches `read_logs`, with a kind, file, line
and message:

| Kind | Means |
| --- | --- |
| `Content` | A file could not be loaded. |
| `Script` | A handler or answer failed, or a request could not be carried out. |
| `EventDropped` | An event was dropped at a loop bound; the chain of event names is given. |
| `Log` | A script called `print`. |
| `Wiring` | A change made a cycle in the event wiring possible. |
| `Input` | An input action was set that `game.ron` does not declare. |

The engine also reports drawing problems (a bad colour, a missing texture)
and unknown binding names, once each.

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
  `load_scene`. Nothing carries over between tests.
- Every test world starts from seed 1, so a test gives the same result every
  run. `seed(n)` restarts the random stream from `n`.
- A test takes no parameters. Helpers are plain `fn`; any other `pub fn` is
  an error. The top level takes `fn`, `const`, `struct`, `enum`, methods
  and `use`, as a module does.
- A test fails at the first assertion that does not hold or the first
  error, and cannot catch either. One failing test, or one test file that
  does not load, never stops the others.
- A test has the host API of a behaviour, without `components` and `me`.
  **Its requests happen at once:** `spawn` returns an entity that exists,
  `set` has changed the field and `load_scene` has loaded the scene when
  the call returns. Events, including `spawned`, are delivered by the next
  `step`. `set`, `remove` and `send_to` on an entity that does not exist,
  and `set` on an entity without that component, fail at that line.
- `max_script_steps` applies to the test function itself, not to the
  handlers that run inside `step`.

Test-only functions:

| Function | Does |
| --- | --- |
| `step(n?)` | Advances the world by `n` steps (1 to 100,000; default 1). |
| `set_action(action, held, value?)` | Sets a declared input action as a player would. `value` defaults to 1 when held, 0 when not. |
| `seed(n)` | Restarts the random stream from seed `n`. |
| `assert(condition, message?)` | Fails unless `condition` is `true`. |
| `assert_eq(actual, expected)` | Fails unless equal as `==` has it: `1 == 1.0`, records and lists field by field. |
| `assert_near(actual, expected, tolerance)` | Fails unless two numbers are within `tolerance`. Use it for anything computed from floats. |

The report lists each test as `name` (`<file>::<function>`), `file`, `line`,
`passed`, `failure` (`file`, `line`, `message`, and for an assertion
`expected` and `actual`) and `diagnostics` (what its world reported, such as
a handler that failed, and its `print`s; a test with diagnostics still
passes if its assertions hold). `problems` lists test files that could not
run. `content` is what loading the game reported.

Write a test for each rule a behaviour implements, before or with the
behaviour. A failing test with a `Script` diagnostic usually means the
handler under test failed, not the assertion.

## Eval

`eval` runs a Nybl snippet against the live world, between steps, and
returns the value of its last expression as JSON, with what it printed.

```nybl
get(find("score")[0], "score")             // {"hits": 3, "misses": 1}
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
- A snippet that fails changes nothing and returns the line, message and
  output so far. A request naming what is not there fails at its line.
- Nothing it declares outlives it, and nothing it changes is saved.

## Snapshots

`snapshot_world` keeps the whole world state and returns an id;
`restore_world` with that id puts it back. Restoring and stepping gives
exactly the world that stepping the original gave: the same entities,
values, random draws and events, step after step.

A snapshot holds world state only: entities, components, the queued events,
input action state, the tick and the random stream's position. Definitions
and scripts come from files, so a snapshot can be restored after you edit a
behaviour, and the restored world runs the new code. A restore is refused,
and the world left as it was, when the snapshot no longer fits what is
loaded: a component or field no longer declared, or a value no longer of its
field's type; a queued event not declared or not fitting; a behaviour not
loaded; an input action no longer declared; a pending scene that is not a
loaded prefab. A prefab edited since does not stop a restore; its entities
come back as they were.

## The trace

`read_trace` returns recent events, oldest first. Each entry is one
delivered event, the handlers that ran for it and what each changed. Here
the ball's `collision` handler (event 4, `ball.behaviour.nybl` line 17)
sent `hit`, and the score's handler changed two fields:

```json
{
  "id": 5, "tick": 101, "event": "hit", "target": null, "payload": {},
  "cause": { "id": 4, "event": "collision", "entity": 9, "behaviour": "ball", "line": 17 },
  "handlers": [
    {
      "entity": 10, "behaviour": "score",
      "changes": [
        { "entity": 10, "component": "score", "field": "hits", "old": 0, "new": 1 },
        { "entity": 10, "component": "text", "field": "text", "old": "hits 0  misses 0", "new": "hits 1  misses 0" }
      ],
      "spawned": [], "removed": [], "sent": [], "scene": null, "failures": []
    }
  ]
}
```

- `target` is the addressed entity, `null` for a broadcast.
- `cause` is the handler that sent the event: the event it was handling,
  its entity, behaviour and script line. It is `null` for events from the
  engine or from tools: `tick`, input, a scene change, eval.
- `changes` are the fields a handler changed, old to new: its own through
  the returned `me`, others through `set`. `spawned`, `removed`, `sent` and
  `scene` are what it requested.
- `failures` holds every failure inside the handler: its own error, a
  failed or refused ask, a request that could not be carried out, an event
  dropped at a bound. A failed handler has no changes or requests.
- An event nothing handled appears with no handlers.
- Not traced: what engine systems (movement, collision, timers), eval and
  the tools change. The trace holds about 4,096 records; older events drop
  off whole.

## Debugging

- **Nothing changed after a save.** `read_logs` with `errors_only`: a
  `Content` error means the file did not load and the old version still
  runs. No error: check the file is under `game/` and its name has the
  right kind suffix, then `describe_game` to see what is loaded.
- **A handler does not run.** The event must be declared, the function must
  be `pub fn on_<event>(me, event)`, the behaviour must be attached to the
  entity (`inspect_entity` shows `behaviours`), and an addressed event must
  go to that exact entity. `read_trace` shows whether the event was
  delivered and which handlers ran.
- **A handler runs but nothing changes.** It failed (look for `Script` in
  `read_logs`: a failed handler changes nothing), or it did not return
  `me`, or it changed a copy (`let p = me.transform.position` then `p.x =
  ..` changes only `p`; assign `me.transform.position = p`).
- **Which handler changed this field?** `read_trace`, and look for the
  field in `changes`. If no handler did, an engine system did: `motion`
  moves `transform.position`, `bounce` rewrites `motion.velocity`, timers
  write `timer`.
- **What caused this event?** Follow `cause` back through the trace by
  event `id`.
- **Nothing is visible.** `screenshot`; then `query_entities` to see the
  entity exists; `inspect_entity` for its world transform. Check it has a
  drawing component, that its position is in view (with the template's
  camera at (0, 0), x -480..480 and y -270..270 on a 960 x 540 canvas), its
  colour is valid and its `z` is not under something else.
- **Something passes through a wall.** Both need `collider`; the mover needs
  `motion`, and neither may be a `trigger`. A collider without `motion` on
  either side reports nothing.
- **Events dropped.** `EventDropped` names the chain: a handler sends an
  event that leads back to itself. Break the cycle or guard it with
  component state.
- **Reproduce a bug exactly.** `pause`, `snapshot_world`, then `step` with
  `inject_input` until it happens, reading `read_trace` as you go.
  `restore_world` and step again to replay it; edit the script in between to
  test a fix against the same world.
- **Fix a bug for good.** Write a game test that fails because of it, fix
  the script, and run the test.

## Building a feature

The paddle game was built in this order, checking after each step:

1. Declare data: `paddle.component.ron`, then the prefab, then add it to the
   scene. `read_logs`, `screenshot`: the paddle shows.
2. Declare the actions in `game.ron`, write `paddle.behaviour.nybl` and
   `paddle.test.nybl`. `run_tests` with filter `paddle::`; then
   `inject_input` `right` with `press`, `step` 30, `inspect_entity`, and
   `release`.
3. Walls, then the ball and its serve: `screenshot` a few times while it
   runs, or `pause` and `step`.
4. Events `hit` and `missed`, the score, the pit, the ask and the module,
   with `ball.test.nybl`. `run_tests`.

Commit when the tests pass and the game looks right.
