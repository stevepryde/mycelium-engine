# mycelium-core

The world, its definitions, project loading and hot reload, Nybl behaviour
hosting and the fixed step; the roles a world runs in, its players,
replication and the wire messages; and the tools for checking a game:
snapshot and restore, game tests, eval and the trace. No window, renderer,
clock, socket or file watching; builds for `wasm32-unknown-unknown`.

This file is the reference for what goes in a game's content directory, how
the engine runs it and how it is checked.

## Files

What a file is comes from its name, never its folder. Group files by feature
however you like.

| Name | Is | Defines |
| --- | --- | --- |
| `game.ron` (content root only) | Settings | the game |
| `<name>.component.ron` | Component declaration | component `<name>` |
| `<name>.event.ron` | Event declaration | event `<name>` |
| `<name>.prefab.ron` | Prefab (a scene is a prefab) | prefab `<name>` |
| `<name>.behaviour.nybl` | Behaviour script | behaviour `<name>` |
| `<name>.ask.ron` | Ask declaration | ask `<name>` |
| `<name>.module.nybl` | Shared Nybl module | module `<name>` |
| `<name>.test.nybl` | Game tests | the tests of `<name>` |

- A name is lower snake case (`a-z`, `0-9`, `_`, starting with a letter) and
  not a Nybl keyword.
- A name is unique per kind across the whole game: two `ball.prefab.ron` in
  different folders is an error.
- Any other `.ron` or `.nybl` file is reported. Files with other extensions
  are assets and are ignored here.
- A test file is never part of the game: a world that is played does not
  load it, report it or reload it. Only the test runner reads it. See Game
  tests.
- The engine declares `transform`, `transform3d`, the drawing components and
  the events `tick`, `spawned`, `removed`, `scene_loaded`, `action_pressed`,
  `action_released`, `player_joined` and `player_left`. A game cannot
  redeclare anything the engine declares, and cannot name a component `id`.

Load order is settings, components, events, asks, modules, behaviours,
prefabs. A file that cannot be loaded is reported with its file, and its
line where there is one, and left out; the rest of the game still loads.

## `game.ron`

Every field is optional. Unknown fields are an error.

```ron
(
    title: "Pong",
    start_scene: "court",        // prefab loaded as the first scene
    root: "session",             // prefab the root entity is built from
    tick_rate: 60,               // steps per second, 1 to 1000
    max_event_chain: 64,         // longest chain one event may cause in a step
    max_events_per_step: 10000,  // most events one step delivers
    max_script_steps: 100000,    // interpreter steps one script call may take
    canvas: (960, 540),          // logical canvas (width, height), 1 to 16384
    background: "#000000",       // canvas background, #rrggbb
    actions: (                   // input actions: name to what is bound to it
        move_up: ["KeyW", "ArrowUp"],
        fire: ["Space", "PadSouth"],
    ),
)
```

The values shown are the defaults; `title`, `start_scene`, `root` and
`actions` default to empty. `canvas` and `background` are for the client:
core only stores them. An action name is lower snake case. Binding names are
kept exactly as written; the client decides what each means, and lists the
names it knows in `mycelium-engine`'s README.

## Field types

Components and event payloads are records of typed fields.

| Type | Default | Written in RON | In a script |
| --- | --- | --- | --- |
| `Bool` | `false` | `true` | bool |
| `Int` | `0` | `3` | int |
| `Float` | `0.0` | `1.5` or `3` | float |
| `Str` | `""` | `"text"` | string |
| `Vec2` | `(0.0, 0.0)` | `(1.0, 2.0)` | struct with `x` and `y`; make one with `vec2(x, y)` |
| `Vec3` | `(0.0, 0.0, 0.0)` | `(1.0, 2.0, 3.0)` | struct with `x`, `y`, `z`, constructed with `vec3(x, y, z)` |
| `Entity` | `None` | `None` only | an entity id (int), or `none` |
| `List(T)` | `[]` | `[a, b]` | array |

Every value is checked against its declaration wherever it enters the world:
in a prefab, returned from a handler, passed to a host function, or set from
Rust. A `Float` accepts an integer and stores a float. Nothing else
converts. `NaN` and infinities are rejected. An `Entity` is none or an id of
1 or more, and may name an entity that has since been removed.

## Components

```ron
// health.component.ron
(
    description: "Hit points.",
    replicated: true,                  // default false
    fields: (
        hp: (type: Int, default: 10),
        regen: (type: Float),          // default 0.0
        tags: (type: List(Str)),
    ),
)
```

`replicated: true` makes a server send the component's values to its
clients, where only the server changes them. Mark what a client's
presentation reads. See Multiplayer.

`transform` is declared by the engine: `position: Vec2` (default `(0, 0)`),
`rotation: Float` in radians (default `0`), `scale: Vec2` (default
`(1, 1)`). It is relative to the parent entity. An entity without a
`transform` contributes nothing to its children's placement. It is
replicated.

`transform3d` has three `Vec3` fields. Local `position` is in metres,
`rotation` holds intrinsic XYZ Euler angles in radians, and `scale` is a
multiplier along each local axis. Position and rotation default to zero
and scale defaults to one on each axis. The space is right-handed with
+Y up. Cameras face local −Z. With column vectors, each local matrix is
`T × Rx × Ry × Rz × S` and the world matrix is the parent's world matrix
times the local matrix. Each hierarchy uses only its own transform type.

## Events

```ron
// hit.event.ron
(
    description: "Something hit this entity.",
    payload: (
        amount: (type: Int, default: 1),
        by: (type: Entity),
    ),
)
```

An event with no payload is `()`.

Engine events:

| Event | Payload | Sent |
| --- | --- | --- |
| `tick` | `dt: Float` | to every entity, once per step |
| `spawned` | none | to each entity built from a prefab, parent before child |
| `removed` | none | to an entity being removed and each descendant, children first |
| `scene_loaded` | `scene: Str` | to every entity, after a scene's entities exist |
| `action_pressed` | `action: Str`, `player: Int` | to every entity, when a player's input action becomes held |
| `action_released` | `action: Str`, `player: Int` | to every entity, when a player's input action stops being held |
| `player_joined` | `player: Int` | to every entity, when a player joins |
| `player_left` | `player: Int` | to every entity, when a player leaves |

Scripts cannot send an event the engine declares: `send` and `send_to` fail
at their line. That is every event above, the events of the built-in systems
(`collision` and `timer`; see `src/builtins/README.md`) and any event the
app declares from Rust with `World::declare_event`. Only a `.event.ron` file
declares an event a script may send.

While an entity handles `removed` it still has its components and may make
requests; it hears no other event, other scripts no longer see it (its
parent no longer lists it among its children), and it is deleted when the
step ends.

## Prefabs

A prefab describes one entity and its children. A scene is a prefab.

```ron
// ball.prefab.ron
(
    description: "The ball, with its halo.",
    prefab: "projectile",                 // optional: start as this prefab
    components: (
        transform: (position: (0.0, 40.0)),
        ball: (speed: 180.0),
    ),
    behaviours: ["ball"],
    children: [
        (prefab: "glow", components: (transform: (position: (0.0, -4.0)))),
        (components: (transform: ()), behaviours: ["trail"], children: []),
    ],
)
```

Every field is optional. A child takes `key`, `prefab`, `name`, `visible`,
`enabled`, `persistent`, `components`, `behaviours` and `children`. `key` is
an optional non-empty string, unique among siblings (including children
inherited through `prefab`), used for stable hot-reload matching when
siblings are added, removed or reordered. One entity is built in this order:

1. If `prefab` is given, everything that prefab describes.
2. `components`: each named component is added if absent, then each field
   given here is set. Fields not given keep the value from step 1, else the
   declared default.
3. `behaviours` are attached after those from step 1. Attaching a behaviour
   gives the entity, with default values, any component the behaviour
   declares and the entity lacks. A behaviour whose script has not loaded
   is not attached: the entities built from the prefab gain it, and those
   components, by the reload that loads it.
4. `children` are added after those from step 1.

A node overrides the component values of the prefab it names, on that
prefab's own entity. It cannot reach into that prefab's children. A prefab
that contains itself is an error.

The root entity is built from `root` and always exists, with id 1. A scene
is built as a child of the root entity. Changing scene removes the old scene
entity and everything under it; the root entity and anything else not under
the scene stay.

## Behaviours

One behaviour is one Nybl file. One instance of it serves every entity it is
attached to.

```nybl
// paddle.behaviour.nybl
components("transform", "paddle")

pub fn on_move(me, event) {
    let y = me.transform.position.y + event.direction * me.paddle.speed * dt()
    me.transform.position.y = y
    return me
}
```

- `components(..)`, once at the top, names the components the handlers
  receive. Each must be declared.
- `side("authority")`, `side("presentation")` or `side("any")`, once at
  the top, says which roles run the behaviour. One that says nothing is
  `authority`. See Multiplayer.
- A handler is `pub fn on_<event>(me, event)`. `<event>` must be a declared
  event. An answer is `pub fn answer_<ask>(me, params)`; see Asks. Any other
  `pub fn` is an error; helper functions are plain `fn`.
- `me` holds `me.id` (the entity's id) and one field per component named in
  `components(..)`: `me.paddle.speed`. No other component is visible in
  `me`.
- `event` holds the event's payload fields: `event.direction`.
- **A handler always returns `me`.** The components in the returned `me`
  are checked and written to the entity. Returning nothing, or a value of
  the wrong type in a field, fails the handler.
- A handler that fails changes nothing: not its components, not other
  entities, no event sent, no entity spawned, no random number consumed. The
  failure is reported once per source line for as long as the script stays
  loaded, and the game continues.
- Use `export_var("speed", "Float", 2.5)` at load to share a typed variable across this
  behaviour’s entities. Read it with `get_var("speed")` and write with `set_var("speed", 3.0)`.
  The engine keeps it across hot reloads and includes it in world snapshots.
- Top-level `let` is an error: components hold per-entity state. Use `const`
  for constants.
- `use std.math`, `std.iter`, `std.collections`, `std.string` and `std.json`
  are available, and `use <name>` imports the game module `<name>`; see
  Modules. What `use` imports is then written by its own name, with no
  prefix: `clamp(..)`, not `math.clamp(..)`. `use` belongs at the top level
  of the file. Nybl's own `rand` is disabled; use the functions below.
- Event and ask names are string literals: `send("hit")`, never
  `send(name)`. A computed name in `send`, `send_to` or `ask` fails to load,
  with its line. See Wiring.
- Every call has limits; see Limits. A call that exceeds one fails like any
  other failing handler.

### Limits

One call is one handler, eval snippet or test function, together with the
answers to the asks it puts and the answers nested in those.

| Limit | Is |
| --- | --- |
| Steps | `max_script_steps` (100,000) interpreter steps for the whole call, answers included. |
| Memory | 16 MiB of values for all of the world's scripts together. |
| Queued | 16 MiB of printed text and requests for the whole call. |
| Nesting | 192 for the whole call, answers included, which lets a simple function recurse 30 deep. |

- **Steps.** A statement or a turn of a loop is one step. A handler that
  loops on `ask` spends the same steps as the answers do, so one call is
  bounded however it is split between scripts. The script that takes the
  step too many fails at its loop, or where that is not known at the last
  host function it called. If that script is an answer, it is reported,
  and every script that asked fails at its `ask`.
- **Memory** is one account, counted by Nybl, for every script of the
  world: what the scripts keep between calls, such as their constants, and
  what the running call and the answers nested in it hold. An answer's
  values are freed when it returns.
- **Queued** is what the engine holds for the call outside that memory:
  what it prints, its requests with their values, and its reports.
- **Nesting** bounds how deep calls go, recursive or not. Each function
  that is running counts the nesting depth of its body: how many
  statements and expressions sit one inside another at its deepest point,
  the body included. The functions running in a call, in the handler and
  in every answer nested in it, may count 192 together.

  ```nybl
  fn count(n) {
      if n == 0 {
          return 0
      }
      // Depth 6: the body, `return`, `+`, the call, `-`, `n`.
      return 1 + count(n - 1)
  }
  ```

  Called from a handler as `me.tally.n = count(30)` it works, and
  `count(31)` fails: the handler's body counts too. A call past the budget
  fails with `Too much nested code across active function calls`, an
  ordinary error at the line of the call. A body that nests more goes less
  deep, and so does code in an answer, which has only what its askers
  left. Walk long lists, grids and paths with loops.
- An answer shares every limit of the call that asked: its steps, memory,
  queue and nesting.

### Host API

Everything a script can reach beyond the language. `id` arguments are entity
ids. A call with a wrong name, field or value type fails the handler at that
line.

| Function | Does |
| --- | --- |
| `components(name, ...)` | Declares the handlers' components. Top of the script only. |
| `side(name)` | Declares where the behaviour runs: `"authority"`, `"presentation"` or `"any"`. Top of the script only. |
| `time() -> Float` | Simulated seconds since the world began: `tick() / tick_rate`. |
| `dt() -> Float` | Length of one step in seconds. |
| `tick() -> Int` | Number of the current step, starting at 1. |
| `random() -> Float` | Next value of the seeded random stream, in `[0, 1)`. |
| `random_range(low, high) -> Float` | Random float in `[low, high)`. |
| `random_int(low, high) -> Int` | Random integer in `[low, high)`; `high` is excluded. |
| `vec2(x, y) -> Vec2` | A Vec2 value. |
| `vec3(x, y, z) -> Vec3` | A Vec3 value. Also available in exported variable defaults. |
| `root() -> Int` | Id of the root entity. |
| `scene() -> Int or none` | Id of the current scene entity. |
| `parent(id) -> Int or none` | An entity's parent. |
| `children(id) -> [Int]` | An entity's children, in the order they were added, without any that have been removed. |
| `get(id, component) -> component or none` | Another entity's component as it is now; `none` if the entity is gone or lacks it. A copy. |
| `find(component, ...) -> [Int]` | Ids of entities that have all the named components, ascending. |
| `contacts(id) -> [{other, normal, trigger}]` | Current 2D contacts for `id` after the latest movement step, sorted by ascending `other` id, with unit `normal` from `other` towards `id` and whether `other` is a `trigger`. Read-only. |
| `spawn(prefab, overrides?) -> Int` | Requests a new entity as a child of the scene. Returns its id at once. |
| `spawn_child(parent_id, prefab, overrides?) -> Int` | As `spawn`, under the given entity, which may be one this call has just spawned. |
| `remove(id)` | Requests removal of an entity and its children. |
| `send(event, payload?)` | Queues an event for every entity. |
| `send_to(id, event, payload?)` | Queues an event for one entity. |
| `set(id, component, field, value)` | Requests a change to one field of another entity. |
| `load_scene(prefab)` | Requests a scene change at the start of the next step. |
| `ask(id, ask, params?) -> answer` | Puts an ask to one entity and returns its answer at once. See Asks. |
| `action_held(action, player?) -> Bool` | Whether a player holds an input action. Without `player`, or with `0`: whether any player does. |
| `action_value(action, player?) -> Float` | A player's analog value of an input action, from 0 to 1. Without `player`, or with `0`: the largest value any player gives it. |
| `players() -> [Int]` | The players' numbers, ascending. |
| `print(value)` | Reported as a `Log` diagnostic. |

`payload` and `params` are `{"field": value}`; fields left out take their
declared defaults. `overrides` is `{"component": {"field": value}}`.

`spawn`, `remove`, `send`, `send_to`, `set` and `load_scene` are requests.
Inside the handler the world is still as it was when the handler started:
`get` shows old values, and a spawned entity does not exist yet although its
id is known and may be given to `set`, `send_to`, `remove` and
`spawn_child`. When the handler returns normally, its returned components
are written first and then its requests are applied in the order it made
them.
`set` on an entity that is gone, and `remove` of one that is gone, do
nothing.

In a behaviour whose side is not `authority`, `spawn`, `spawn_child`,
`remove`, `load_scene` and a `set` of a replicated component fail at their
line, in every role. See Multiplayer.

## Asks

An ask is a typed question put to one entity, answered inside the same
handler call. Answering changes nothing.

```ron
// damage.ask.ron
(
    description: "What a hit of `amount` would cost this entity.",
    params: (
        amount: (type: Int, default: 1),
    ),
    answer: (type: Int, default: 0),
)
```

`params` is optional and `answer` is required. The answer's `default`, the
zero of its type if not given, is what comes back when the ask cannot be
answered. An ask with several values answers a `List(..)`.

```nybl
// armour.behaviour.nybl: answers
components("armour")

pub fn answer_damage(me, params) {
    return params.amount - me.armour.rating
}
```

```nybl
// sword.behaviour.nybl: puts
pub fn on_swing(me, event) {
    let cost = ask(event.target, "damage", {"amount": 10})
    send_to(event.target, "hit", {"amount": cost})
    return me
}
```

- An answer is `pub fn answer_<ask>(me, params)` and returns the answer.
  `me` is as in a handler; `params` holds the ask's parameters. Do not name
  the second parameter `ask`: it would hide the `ask` function.
- `ask(id, name, params?)` returns the answer of the one behaviour on that
  entity that answers `name`. It returns the default when no behaviour on
  the entity answers, or the entity is gone.
- Two behaviours on one entity answering the same ask is an error: the
  asking handler fails at the `ask`.
- **Answering must not change the world.** While a script answers, `spawn`,
  `spawn_child`, `remove`, `send`, `send_to`, `set`, `load_scene`, `random`,
  `random_range` and `random_int` are refused: the answer fails at that
  line and cannot catch the failure. `me` is a copy that is never written
  back. To change something, answer, and let the asker send an event.
- An answer that fails, or returns a value that is not the answer's type,
  is reported against the answering script, once per line, and the asker
  receives the default. The exception is the steps of the call running out
  while a script answers: then the asker fails at its `ask`. See Limits.
- An answer may put asks of its own to other scripts. An ask that would
  re-enter a script that is already running is refused: it is reported at
  the `ask` and returns the default. One script serves every entity its
  behaviour is attached to, so a behaviour cannot ask another entity for
  something that same behaviour answers. How deep asks may nest is
  bounded by the nesting budget the call shares: an answer that would go
  past it fails, and its asker receives the default.
- The world an answer reads is the world as the asking handler found it.
  The asker's own changes are not visible until it returns.

## Modules

A module is a Nybl file of functions, constants and types that behaviours
share.

```nybl
// steering.module.nybl
use std.math

const MAX_TURN = 0.1

fn turn_towards(angle, goal) {
    return angle + clamp(goal - angle, -MAX_TURN, MAX_TURN)
}
```

```nybl
// ship.behaviour.nybl
use steering
```

- `use <name>` imports `<name>.module.nybl`, wherever the file is. Nybl's
  forms apply: `use steering`, `use steering.{turn_towards}`,
  `use steering as s`. A module may import modules.
- A behaviour can never be imported. Behaviours reach each other only
  through components, events and asks.
- A module holds no state. Its top level takes `fn`, `const`, `struct`,
  `enum`, methods and `use`. A top-level `let`, or any other statement that
  would run on import, is an error.
- A module's functions may call the host API. They run as part of the
  behaviour that called them.
- Each behaviour has its own copy of every module it imports. A failure
  inside a module is reported at the module's file and line.

## Wiring

The engine reads each behaviour's wiring from its script and the modules it
imports, directly or through another module:

- the events it handles: its `on_<event>` functions;
- the events each handler may send: the `send` and `send_to` calls in the
  handler and in every function it may reach;
- the asks it answers: its `answer_<ask>` functions;
- the asks it puts: the `ask` calls its handlers and answers may reach.

Reach is by name: a function that mentions a name may reach every function,
method and constant of that name in the script and its modules. The wiring
can therefore hold more than a run would do, never less.

`World::definitions().behaviours` holds each behaviour's part of it
(`events`, `sends` by handled event, `answers`, `puts`, `modules`). `World::wiring()`
turns it round: for each event who handles and sends it, for each ask who
answers and puts it, and the cycles.

A cycle is a run of events that can cause each other without end: `ping`
is handled by a behaviour whose handler sends `pong`, whose handler sends
`ping`. A handler that sends its own event is a cycle of one step. A cycle
is allowed; the loop bounds below stop it at run time. When a load or a
reload makes a cycle possible it is reported once, as a `Wiring`
diagnostic naming each event and the behaviour that carries it to the
next, at the handler of a script that was just loaded. For every send that
lies on a cycle, the shortest cycle through it is listed.

## Players and input actions

Scripts read input as named actions, never keys or buttons. `game.ron`
declares the actions and what is bound to each. Input belongs to a player.

- **Players are numbered from 1.** A standalone world has one, the local
  player, player 1. A server has one for each connection: a player that
  joins takes the lowest number that is free. A client knows only its own.
  `players()` lists them.
- `player_joined` and `player_left` are sent to every entity, with the
  number in `event.player`. In a standalone game the local player's
  `player_joined` is queued when the game loads, behind the start scene's
  `spawned` and `scene_loaded`, so the start scene hears it in the first
  step. A player that leaves first releases every action it holds, each
  with its `action_released`.
- A player is there from the moment it joins, before its `player_joined`
  is delivered: `players()` already lists it. A handler that gives each
  player something should check that the player has none yet.
- **Each player has its own state for every action**: whether it is held,
  and its analog value, from 0 to 1 (1 or 0 for a key or button, the
  deflection for half a stick axis). It stays as set until it is set again.
  `World::set_player_action(player, action, held, value)` sets it, before a
  step; `World::set_action(action, held, value)` sets the local player's,
  which is what a client's own keys and buttons drive.
- When `held` changes, `action_pressed` or `action_released` is sent to
  every entity, with the action's name in `event.action` and the player's
  number in `event.player`. They are delivered at the start of the next
  step, before `tick`, in the order the changes were made.
- **A tap is held for one step.** An action that becomes held and is
  released again before the next step still counts as held for that step,
  with the value it was pressed with. It is released when the step ends,
  and `action_released` is delivered in the step after. Pressed again
  before the step, it simply stays held.
- `action_held(name, player)` and `action_value(name, player)` read one
  player's state from any handler or answer; a player that is not there
  holds nothing. Without a player, or with `0`, they read all the players:
  held by any, and the largest value.
- An action that `game.ron` does not declare is an error in a script, at
  the line that names it. `set_player_action` refuses it, a value that is
  not from 0 to 1, which no input device gives, and a player that is not
  there, and returns why; `set_action` reports the same as an `Input`
  diagnostic, and a test's `set_action` fails at its line. Either way
  nothing changes.

## Events and delivery

- An event is addressed to one entity (`send_to`) or broadcast (`send`). An
  addressed event reaches that entity only, not its ancestors or children.
- Events are queued and delivered first in, first out. A handler never runs
  inside another handler.
- One event reaches its recipients in ascending entity id, and on one entity
  its behaviours in the order they were attached.
- An event reaches the entities that exist and have a handler for it when it
  is delivered.

Loop bounds, in every build:

- An event caused by a handler is one longer in its chain than the event
  that handler was handling. An event that would be longer than
  `max_event_chain` (64) is dropped.
- A step delivers at most `max_events_per_step` (10,000) events. The rest of
  the queue is dropped.
- A drop is reported as `EventDropped` with the chain of event names, and
  the cycle when there is one. The game continues.
- A handler may send the event it is handling.

## The step

One call to `World::step` is one fixed step of `1 / tick_rate` seconds:

1. The tick counter advances.
2. A scene change requested by a script during the previous step is applied.
3. `tick` is queued, behind any event queued since the previous step
   (events from outside and input action events, then the scene change's
   events).
4. The queue is delivered until it is empty.
5. Engine systems (Rust) run, in the order they were added.
6. The queue is delivered until it is empty again.
7. Entities removed during the step are deleted.
8. Input actions released before the step saw them held are released.

Time is the tick counter and randomness is one stream seeded when the world
is created, so the same seed and the same events from outside give the same
world, standalone and on a server.

A client's step is 3, 4, 7 and 8. Its tick, scene and entities are the
server's, and systems do not run there. See Multiplayer.

## Diagnostics

`World::drain_diagnostics` returns everything reported since the last call.
Each has a `kind`, `file` (path in the content directory), `line` and
`message`.

| Kind | Means |
| --- | --- |
| `Content` | A file could not be loaded; or, on a client, a reload left it with content the server's state no longer fits. |
| `Script` | A handler failed, or a request could not be carried out. |
| `EventDropped` | An event was dropped at a loop bound. |
| `Log` | A script called `print`. |
| `Wiring` | A load or reload made a cycle in the event wiring possible. |
| `Input` | The app set an input action that `game.ron` does not declare, gave it a value that is not from 0 to 1, or set one on a server, which has no local player. |

## Hot reload

`World::reload(source, changed)` brings a running world to what the content
files now say. `changed` lists the paths, relative to the content root, of
files created, modified or deleted. Core does not watch files: the app
calls `reload` between two steps.

What is loaded again is what derives from the change, and nothing else:

| Changed | Loaded again |
| --- | --- |
| A behaviour script | That behaviour, its `side` included. |
| A module | The module and every behaviour that imports it, directly or through another module. |
| A component | The component and the prefabs that give it values. Behaviours are not. |
| An event or ask | The declaration. Behaviours are not. |
| A prefab | The prefab. |
| `game.ron` | The settings but `tick_rate`. A new `max_script_steps` holds from the next call. |

Entities keep their state. A behaviour that is loaded again starts with no
memory of what it has reported.

**A file that fails changes nothing.** A parse error, invalid data or a
script that does not load leaves the last version that loaded running, and
is reported with its file and line. Nothing of it is applied. Other files
of the same reload are not held back by it.

- A failed file is tried again on every later reload, so it loads as soon
  as what it was waiting for arrives, without being saved again.
- A deleted file takes its definition with it only once nothing uses it.
  Until then the definition stays, is listed in `failed` and goes on
  working, and each use is reported: a behaviour that declares, handles,
  answers or imports it, a prefab that uses, attaches or starts from it,
  and for a prefab the entities spawned or loaded from it that are still in
  the world and a scene change that is waiting for it. So deleting a prefab
  and its behaviour under a live entity changes nothing until the entity is
  gone; the reload after that takes both. Deleting `game.ron` keeps the
  settings.
- A behaviour goes only once no prefab attaches it. An entity that still
  has it then, which a restored snapshot can leave, loses it.
- `tick_rate`, `start_scene` and `root` in a reloaded `game.ron` wait for
  the world to be built again, and the report's `restart` names them. The
  app steps a world at the rate it started with, so the world keeps that
  rate: `dt()`, `time()` and `definitions().settings.tick_rate` do not
  change. The new `start_scene` and `root` are stored, and a reload does
  not change scene.

`reload` returns a `ReloadReport`:

- `reloaded`: each definition now running from new content, as `kind`,
  `name`, `file` and `removed`, in load order.
- `failed`: every file whose present content is not what is running, with
  why, as diagnostics. This is the whole list after the reload, not only
  what this reload added. A failure is also queued for
  `drain_diagnostics` when it is news: its file was just changed, or it
  differs from that file's failure before.
- `restart`: the settings this reload read from `game.ron` that wait for a
  restart: `tick_rate` whenever the file's is not the rate the world runs
  at, `start_scene` and `root` when this reload changed them.

### Live state under a changed definition

One rule, field by field. `authored` is the value an entity's prefab gives
a field, with defaults filled in.

1. A field that still holds its authored value follows the prefab to the
   new authored value.
2. A field the game has changed keeps its value, if a field of that name
   remains and the value fits its type as now declared. An `Int` fits a
   `Float`.
3. Any other field takes the new authored value, or the declared default
   for an entity that no prefab accounts for.

So when a **component changes shape**: an added field takes its default, a
removed field is dropped, a retyped field keeps a value that still fits and
otherwise takes the default, and a renamed field is a removed field and an
added one. A changed default reaches the prefab-built entities that never
changed that field. An event waiting in the queue keeps the payload values
that still fit, and takes defaults for the rest.

When a **prefab is edited**, every entity built from it, alone or as part
of another prefab or the loaded scene, is brought to the edit:

- Fields follow rules 1 to 3: an edited size or colour shows at once, and a
  position the game has moved, or a score, stays.
- A component the prefab gained is added; one it lost is removed, with its
  values. This includes the components a behaviour declares.
- The entity's behaviours become the prefab's.
- Children with a `key` are matched by that key across insertions, removals
  and reorders, keeping their existing entity ids and live state attached to
  the right actors. Children without a `key` are matched by their position
  among unkeyed siblings, so existing prefabs match by index and adding,
  removing or reordering keyed siblings does not shift unkeyed ones. A child
  the prefab gained is built and receives `spawned`. A child the prefab lost
  is removed and receives `removed`; if a later edit gives the prefab that
  child again, a new one is built. A child the game removed is not built
  again.
- Values given to `spawn` as overrides count as changes by the game.

An entity made in code is not accounted for by any prefab: rule 2 and the
defaults apply to it.

## Snapshot and restore

`World::snapshot()` returns the whole world as one line of JSON.
`World::restore(&snapshot)` replaces a world's state with it. Both are
called between steps.

**Restoring and stepping gives exactly the world that stepping the original
gives**: the same entities, values, random draws and events, step after
step.

A snapshot holds everything that persists from one step to the next:

| Field | Holds |
| --- | --- |
| `format` | `2`. |
| `tick` | Steps taken. |
| `rng` | The random stream's position. |
| `next_id` | The id the next entity takes. Ids are never reused. |
| `root`, `scene`, `scene_name` | The root entity, the scene entity and the scene's prefab. |
| `pending_scene` | A scene change a handler asked for, due when the next step starts. |
| `players` | Each player: `id` and `actions`, each input action that has been set for it with `held` and `value`, and for a tap that is waiting for its step `fresh` and `release`. |
| `queue` | The events waiting for the next step, in order: `name`, `target` (an entity id, or `null` for a broadcast) and `payload`. |
| `entities` | Each entity: `id`, `parent`, `children`, `prefab`, `origin`, `behaviours`, `components` and, if it was removed since the last step, `removing`. A removed entity keeps its `parent`, which no longer lists it. |
| `contacts` | Optional map of entity id to current post-movement 2D contacts (`other`, `normal`, `trigger`), omitted when empty. |

Component and payload values are written by field name, as
`{"component": {"field": value}}`: a vector as an object with `x`, `y`,
and (for `Vec3`) `z`, an `Entity` as
its id or `null`. `prefab` and `origin` are what the entity was built from
and its place in that build, which is how a later prefab edit finds it.

Definitions and scripts are not in a snapshot. They come from content, so
a snapshot is restored into a world that has the same content loaded,
whatever seed it was created with and whatever it has done since. The
trace and undrained diagnostics are not world state and are left alone.

**A world's own snapshot always restores into that world**, whatever has
been reloaded, deleted or failed to load since the world began.

**A snapshot that no longer fits what is loaded is refused.** `restore`
returns the reason and the world is exactly as it was. It does not fit
when:

- an entity has a component that is not declared, or the component's
  fields are not exactly the declared ones, or a value is not of its
  field's type;
- a queued event is not declared, or its payload does not fit likewise;
- an entity has a behaviour that is not loaded;
- an input action is not declared in `game.ron`;
- the pending scene is not a loaded prefab;
- its entities do not hold together: the root, the scene, a parent or a
  child is not in the snapshot, an entity is not among its parent's
  children (unless it is `removing`) or a listed child has another parent,
  the root has a parent or is `removing`, or following parents never ends.

A prefab that has been edited or deleted since does not stop a restore:
the entities come back as they were, and are not brought to the edit.

A client refuses every restore: its state is the server's. A world that
replicates sends its clients a snapshot after a restore, not a delta.

**On a server the players are its connections**, which a snapshot can
neither bring back nor send away.

- A snapshot taken with other players than are joined now is refused, with
  both named, and the world is as it was.
- One that is restored leaves every player joined, with its input actions
  as they are now and not as the snapshot had them: a client sends its
  input only when it changes, so nothing would correct an old state.
- Where the snapshot had an action held that is not held now, or the other
  way round, `action_released` or `action_pressed` is queued behind the
  snapshot's events, so the world restored hears what its players do now.

So on a server, unlike standalone, a restored world does not step as the
original did: its players are today's.

## Game tests

A test file is `<name>.test.nybl`, anywhere in the content directory. Each
`pub fn test_<something>()` in it is one test.

Take a paddle that climbs at `speed` units a second while the action `up`
is held and counts presses, in a game that steps 60 times a second:

```nybl
// paddle.test.nybl
pub fn test_holding_up_climbs() {
    let paddle = spawn("paddle")
    set_action("up", true)
    step(30)
    assert_eq(get(paddle, "paddle").presses, 1)
    assert_near(get(paddle, "transform").position.y, 60.0, 0.000001)

    set_action("up", false)
    send_to(paddle, "shove", {"by": 2.5})
    step()
    assert_eq(get(paddle, "transform").position.x, 2.5)
}
```

- **Each test runs in a world of its own**, made new for it from the game's
  content. It holds the bare root entity and nothing else: the `root`
  prefab is not built and `start_scene` is not loaded. The test puts in
  what it needs with `spawn` or `load_scene`, or calls `boot_game()` on the
  fresh world to boot the configured `root` prefab onto `root()` and load
  `start_scene` exactly as a standalone launch does. Nothing carries over
  from one test to the next.
- The world is standalone: every behaviour runs, whatever its side. One
  whose side is not `authority` is refused there what it is refused on a
  client (see Multiplayer), so a test catches it. The world has the local
  player, player 1, whose `player_joined` the first `step` delivers, ahead
  of everything the test has queued. `join_player` adds more.
- A test takes no parameters. A helper is a plain `fn`; any other `pub fn`
  is an error. The top level holds `fn`, `const`, `struct`, `enum`,
  methods and `use`: a top-level `let`, or any other statement, is an
  error. `use` imports the game's modules and `std` as in a behaviour.
- A test's name is `<file name>::<function>`: `paddle::test_holding_up_climbs`.
  File names are unique across the game, like every other kind.
- Every test world starts from seed 1, so a test gives the same result
  every run. `seed(n)` sets another.
- A test fails at the first assertion that does not hold, or the first
  error it does not catch. A failed assertion cannot be caught. An error
  can, so that a test can check that a call is refused:
  `assert(try_call(fn() { return remove(999) }).is_err())`. One failing
  test, or one test file that does not load, never stops the others.
- The limits per call apply to a test as to a handler: `max_script_steps`
  interpreter steps for the test function and the answers to the asks it
  puts, not counting the handlers that run inside `step`, each of which is
  a call of its own. The test function has a nesting budget of its own,
  and the answers to its asks share another. What a test prints counts
  towards its 16 MiB queued; its requests are carried out at once and do
  not.

### Test host API

A test has the whole host API of a behaviour except `components` and `side`,
and no `me`. Unlike in a handler, **every request is carried out at once**:
`spawn` returns the id of an entity that exists, `set` has changed the
field and `load_scene` has loaded the scene when the call returns. As in a
game, `spawned` and the events a test sends are delivered by the next
`step`, and a removed entity is hidden at once and deleted when the next
step ends.

A request that names what is not there fails at its line instead of doing
nothing: `set`, `remove` and `send_to` on an entity that does not exist,
`set` on an entity without that component.

On top of that (`TEST_API`):

| Function | Does |
| --- | --- |
| `boot_game()` | Boots the configured game as a standalone launch does: builds the `root` prefab on `root()`, loads `start_scene`, and queues their startup events ahead of `player_joined`. Must be called on a fresh test world (optionally after `seed(n)`) before spawning entities or loading a scene. |
| `step(n?)` | Advances the world by `n` fixed steps, from 1 to 100,000; one if left out. |
| `set_action(action, held, value?, player?)` | Sets an input action declared in `game.ron`, as the client does. `value`, from 0 to 1, defaults to 1 when held and 0 when not; `player` to the local player, 1. |
| `join_player() -> Int` | Adds a player, as a connection to a server does, and returns its number. |
| `leave_player(player)` | Removes a player, as a closed connection does. |
| `seed(n)` | Restarts the random stream from seed `n`. |
| `assert(condition, message?)` | Fails unless `condition` is `true`. |
| `assert_eq(actual, expected)` | Fails unless the two are equal. See Comparing. |
| `assert_near(actual, expected, tolerance)` | As `assert_eq`, with two numbers equal when they are within `tolerance`. Use it for anything computed from floats. |

### Comparing

`assert_eq` compares as `==` does (`1 == 1.0`, lists item by item), and
goes further for records. A record is what the engine hands a script: a
component from `get`, a vector, an event's payload.

- A record equals a map with the same fields and equal values, in any
  order, at any depth:
  `assert_eq(get(game, "game"), {"score": 0, "lives": 3, "state": "serve"})`.
  The map names every field. To check some, compare them one by one:
  `assert_eq(get(game, "game").lives, 3)`.
- A Vec2 equals `vec2(x, y)` and `{"x": x, "y": y}`; not `[x, y]`.
- A Vec3 equals `vec3(x, y, z)` and `{"x": x, "y": y, "z": z}`.
- Two components equal each other when they are the same component with
  equal values.
- The failure names the first field that differs:
  ``assert_eq failed at `position.y`: expected 208, found 210``, with
  `no such field` for a side that lacks it. A float without a fraction
  prints as `208`.

`assert_near` takes two numbers, vectors, components, maps or lists,
and compares them the same way with every number inside within
`tolerance`: `assert_near(get(ball, "transform").position, vec2(0.0, 208.0), 0.01)`.

Only the assertions do this. In a script `==` between a record and a map
is `false`: compare fields.

### Running tests

```rust
let report = mycelium_core::run_tests(&DiskSource::new("game"), None);
```

`run_tests(source, filter)` runs every test, or with `Some(text)` those
whose name contains `text`: `"paddle::"` for one file,
`"paddle::test_holding_up_climbs"` for one test. Call it on a thread with
the stack Embedding asks for. It returns a `TestReport`, which serialises
to plain JSON:

- `tests`: one `TestResult` per test that ran, by file path and then in the
  order the file declares them: `name`, `file`, `line`, `passed`, `failure`
  and `diagnostics`.
- `failure`: `file`, `line` and `message` of the assertion or error. For an
  assertion, `expected` and `actual` hold the two values as JSON; for
  `assert`, `true` and what it was given. An error has neither. `file` is
  the test file, or the module the line is in.
- `diagnostics`: what the test's world reported while the test ran, such
  as a handler that failed, and what the test printed, as `Log`. A test
  with diagnostics still passes if its assertions hold.
- `problems`: the test files that could not be run, each with why and its
  line. None of that file's tests ran.
- `content`: what loading the game's content reported, once for the whole
  run.

## Multiplayer

One simulation, three roles. `World::new(seed)` makes a standalone world;
`World::with_role(seed, role)` makes one for any role.

| `Role` | Runs | Entities | Players |
| --- | --- | --- | --- |
| `Standalone` | every behaviour, the systems | its own | the local player, 1 |
| `Server` | every behaviour but `presentation`, the systems | its own | one for each that joins |
| `Client` | `presentation` and `any` behaviours | a copy of the server's | its own |

### Sides

A behaviour says what it needs with `side(..)` at the top of its script:

| Side | Needs | Runs |
| --- | --- | --- |
| `side("authority")`, or nothing | to decide what happens | standalone, server |
| `side("presentation")` | to show what happened | standalone, client |
| `side("any")` | neither | every role |

- An entity has the same behaviours in every role. The role decides which
  of them run: their handlers, and their answers. An ask whose answerer
  does not run in this role returns its default.
- **Only a behaviour that needs authority changes replicated state.** A
  `presentation` or `any` behaviour may change only components that are
  not replicated. A handler of one that returns `me` with a replicated
  component changed fails, like any failing handler, and so do `spawn`,
  `spawn_child`, `remove`, `load_scene` and a `set` of a replicated
  component, at their line. That is what a client must refuse, and it is
  refused in every role, standalone and a game test included, so a
  behaviour does on a client what it was seen to do alone.
- `definitions().behaviours[name].side` holds each behaviour's side.
- Attaching a behaviour gives the entity the components it declares, on
  the server too. A client holds less; see below.

### Replicated state

A server sends its clients:

- every entity: that it exists, its parent and its behaviours;
- the values of the components declared `replicated: true`. The engine's
  `transform`, `rect`, `circle`, `sprite`, `text`, `camera`, `transform3d`,
  `mesh3d`, `camera3d` and `directional_light3d` are; its
  `motion`, `collider` and `timer` are not;
- the root, the scene and its prefab name, and the tick.

Nothing else crosses: not the other components, not events, not the random
stream, not input, not which prefab an entity was built from.

### A client's world

A client loads the same content and builds nothing from it. It has no
entity, not even the root, until a snapshot arrives; then its entities are
the server's, with the server's ids.

- **What runs.** `presentation` and `any` behaviours. They hear `spawned`
  when an entity appears, `removed` when it goes, `scene_loaded` when the
  scene is another one, the local player's `action_pressed` and
  `action_released`, `tick` once for each step the client takes, and the
  game events sent on the client itself, which stay there. Systems do not
  run. No player joins or leaves there.
- **What an entity has.** Its replicated components, and, with default
  values, the components that are not replicated and that its behaviours
  running here declare. Those are the client's own: they keep their
  values through everything the server sends, for as long as a behaviour
  running here declares them. Any other component is not there: `get`
  returns `none`.
- **Behaviours** are the server's list, by name. One the client has not
  loaded, because the two reloaded at different moments, is kept and runs
  from the reload that loads it.
- **What it may change.** Only components that are not replicated. Its
  behaviours are refused the rest in every role (see Sides); on a client
  eval and the Rust write API are refused the same.
- **Time.** `tick()` and `time()` are those of the server state held. A
  client's own step advances neither.
- **Input.** `set_action` sets the local player's actions, which is what
  `action_held` and `action_value` read there. Sending them to the server
  is the session's work.
- **Reload** works as everywhere, except that an edited prefab changes no
  entity there: the server's reload does that, and replicates it. If the
  content then no longer fits the state held (a replicated component is
  gone, is no longer replicated, or has other fields), the client reports
  it as a `Content` diagnostic, goes on running what it has under the new
  definitions, and waits for a snapshot.

### Replication

```rust
// The server, each step, after input, joins and leaves:
server.step();
match server.replicate() {
    Update::Delta(bytes) => { /* to every client that has had a snapshot */ }
    Update::Snapshot(bytes) => { /* to every client */ }
}
// To a client that has just joined, or has fallen behind:
let bytes = server.replication_snapshot();

// The client, between two of its steps, in the order they arrived:
client.begin_session(player)?;       // on the server's welcome
client.apply_snapshot(&bytes)?;
client.apply_delta(&bytes)?;
client.step();
```

- `replicate()` gives the update of one step: what changed in replicated
  state since the last call. The world keeps a copy of what it last sent
  and compares against it, so one delta serves every client.
- `replication_snapshot()` is the state as of the last `replicate()`,
  whenever it is called: a client given it can apply the next update. That
  holds after a reload or a `World::restore` too: it is still the state
  last sent, and the next update is the snapshot that replaces it. Before
  the first `replicate()` it is the state as it is.
- **`Update::Snapshot` means every client needs it.** No delta leads from
  what the clients hold to the state now. That is the first update, the
  update after a reload changed the layout (a replicated component was
  added, removed, marked or unmarked, or its fields changed), and the
  update after `World::restore`.
- **A snapshot describes itself.** It carries its layout: every replicated
  component's name, and its fields' names and types. A client lays that
  over what it has loaded, by name; field order does not matter. A delta
  names the layout it was taken under.
- Each state sent has a number, one more than the last. A client that
  applies a snapshot and then every delta after it, in order, holds exactly
  the server's replicated state after each, every float to the bit: a
  value that becomes `-0.0` is sent though it equals `0.0`.
- **What does not fit is refused**, with the reason, and the client's world
  is exactly as it was. A snapshot: a component in its layout is not
  declared here, is not replicated here, or has other fields or types; a
  value is not of its field's type; an entity has a behaviour twice; its
  entities do not hold together. A
  delta: it is not the next in sequence, was taken under another layout
  than the snapshot held, or changes what is not there. Bytes that are cut
  short or spoiled are refused the same way and never panic, and no count
  in them is believed past the bytes that are there.
- **After a refusal the client waits for a snapshot.** No later delta
  applies. `awaiting_snapshot()` says why it waits, and is `None` while it
  holds state deltas apply to. It also waits before its first snapshot and
  after a reload that no longer fits. The session then asks the server for
  a snapshot (`ClientMessage::RequestSnapshot`).
- `begin_session(player)` starts over: the client's player takes the
  number given, the entities held from a session before are removed, and
  the client waits for a snapshot.
- Applying changes the world between two steps, like anything else from
  outside. What was drawn before it is where interpolation starts from.

### Wire messages

`mycelium_core::wire` holds the messages and their bytes, and no transport.

| Message | From | Holds |
| --- | --- | --- |
| `ClientMessage::Hello` | client | `protocol`: its `PROTOCOL_VERSION`. `content`: its `content_hash`. |
| `ClientMessage::Input` | client | The input actions that changed, in order: `action`, `held`, `value`. |
| `ClientMessage::RequestSnapshot` | client | Nothing: the client could not apply what it was sent and asks for a snapshot. |
| `ServerMessage::Welcome` | server | `player`: the client's player number. |
| `ServerMessage::Refused` | server | `reason`: why the hello was refused. |
| `ServerMessage::Snapshot` | server | The bytes of `replication_snapshot()` or `Update::Snapshot`. |
| `ServerMessage::Delta` | server | The bytes of `Update::Delta`. |

- `encode()` gives a message's bytes and `decode(bytes)` reads them back.
  `decode` is safe on any bytes: what is not exactly one message is refused
  with a reason.
- A hello is a byte of 1, the version as four bytes, low byte first, and
  the 32 bytes of the hash, in every protocol version, so that a server can
  tell a client of another version why it is refused.
- `content_hash(source)` is the hash of what a bundle ships: every file of
  the content but its `.test.nybl` files, by path and bytes. A content
  directory and the bundle packed from it hash the same.
- `PROTOCOL_VERSION` covers these messages and the bytes of replicated
  state. Version 2 adds the `Vec3` type to the replicated component layout.

## Eval

`World::eval(source)` evaluates a Nybl snippet against the live world,
between steps.

```rust
let read = world.eval(r#"get(root(), "score")"#)?;
// read.value == json!({"left": 3, "right": 0})
world.eval(r#"set(root(), "score", "right", 5)"#)?;
```

- The snippet has the host API of a behaviour except `components` and
  `side`, and no `me`. It may `use` the game's modules. On a client it is
  refused what a handler there is refused.
- It returns the value of its last expression as plain JSON, `null` if it
  does not end in one, and what it printed, as `output`. A record is an
  object, a vector is an object with its named coordinates, an entity is its id.
- As in a handler, its requests change nothing while it runs: `get` shows
  the world as it was. When it ends normally they are carried out at once,
  in the order it made them. `load_scene` loads the scene then, not at the
  next step. Events it sends are delivered by the next step.
- **A snippet that fails changes nothing**: no request of it is carried
  out and no random number is consumed. It returns an `EvalError` with the
  `line`, the `message` and the `output` so far.
- A request that names what is not there fails at its line, as in a test.
- Nothing it declares outlives it. The limits per call apply.

## Trace

The trace is a record of recent events, the handlers that ran for each,
and what each handler changed and asked for. It answers "which handler
changed this field" and "what caused this event".

It is off in a new world, and then costs nothing but a check per handler.
`World::set_tracing(true)` switches it on; `set_tracing(false)` switches
it off and discards it. `World::trace(entity, event)` returns it, oldest
event first, as plain data that serialises to JSON.

```json
{
  "id": 2, "tick": 1, "event": "score_up", "target": 1,
  "payload": { "amount": 2 },
  "cause": { "id": 1, "event": "press", "entity": 4, "behaviour": "button", "line": 2 },
  "handlers": [
    {
      "entity": 1, "behaviour": "scorekeeper",
      "changes": [
        { "entity": 1, "component": "score", "field": "total", "old": 0, "new": 2 }
      ],
      "spawned": [], "removed": [], "sent": [], "scene": null, "failures": []
    }
  ]
}
```

- One entry is one delivered event: its `id` (counting every event
  delivered since tracing was switched on, from 1), `tick`, name, `target`
  (`null` for a broadcast) and `payload`. An event nothing handled is
  there with no handlers.
- **`tick` is kept only where it did something.** It reaches every `tick`
  handler every step, so a `tick` handler that changed nothing, asked for
  nothing and had no failure leaves no record, and a `tick` in which no
  handler did anything is not in the trace at all. Its `id` is skipped.
  Every other event is kept whole, with the handlers that ran and did
  nothing.
- `cause` is the handler that caused it: the `id` and name of the event
  that handler was handling, its entity and behaviour, and the script line
  that asked. It is set for an event a handler sent, and for the `spawned`
  and `removed` its requests led to. It is `null` for an event from the
  engine or the app: `tick`, input, a scene change, `World::send`, eval.
- `handlers` are the handlers that ran, in order. `changes` are the fields
  a handler changed, old to new: its own entity's through the `me` it
  returned, another entity's through `set`. `spawned`, `removed`, `sent`
  and `scene` are what it asked for.
- `failures` are diagnostics: the handler's own failure, an answer that
  failed or an ask that was refused inside it, a request that could not be
  carried out, an event dropped at a loop bound. Every failure is there,
  not only the first per line. A handler that failed has no changes or
  requests.
- `trace(Some(entity), ..)` keeps the events addressed to that entity or
  with a handler that touched it: ran on it, changed it, spawned it or a
  child of it, removed it or sent it an event. Of each event it keeps
  those handlers only. `trace(.., Some(name))` keeps the events of that
  name.
- The trace holds 4,096 records (`TRACE_CAPACITY`) for each event name,
  an event and a handler run counting one each. Past that the oldest
  events of that name are dropped whole; the newest is always kept. An
  event delivered every step therefore never pushes out one delivered
  once a minute: a handler that moves its entity on every `tick` fills
  the records of `tick` in about half a minute at 60 steps a second, and
  a `hit` from ten minutes before is still there.
- What engine systems, eval and the Rust write API change is not traced.
  The trace is not world state: a snapshot does not hold it.

## Embedding

```rust
use mycelium_core::{DiskSource, Target, Value, World};

let mut world = World::new(seed);
// Before loading: world.declare_component(..), world.declare_event(..),
// world.add_system(..) for what the engine provides in Rust.
let clean = world.load_project(&DiskSource::new("game"));
world.send("move", Target::Entity(paddle), &[("direction", Value::Float(1.0))])?;
world.step();
for report in world.drain_diagnostics() { /* show it */ }
```

- Read: `entities`, `entities_with(&["sprite", "transform"])`, `component`,
  `field`, `transform`, `world_transform`, `transform3d`, `world_transform3d`,
  `active_camera3d`, `parent`, `children`,
  `behaviours`, `entity_info` (serialises to plain JSON), `definitions`
  (settings, components, events, asks, modules, prefabs, behaviours),
  `wiring`, `role`, `players`, `local_player`, `HOST_API`, `TEST_API`.
- Write: `send`, `set_action`, `set_player_action`, `join_player`,
  `leave_player`, `spawn`, `remove`, `load_scene`, `create_entity`,
  `insert_component`, `set_field`.
- Replicate: `replicate` and `replication_snapshot` where the world has
  authority; `begin_session`, `apply_snapshot`, `apply_delta` and
  `awaiting_snapshot` on a client. See Multiplayer.
- A system added with `add_system` is authority: a client does not run it.
  A component declared from Rust is replicated when its definition is
  made `.with_replicated(true)`.
- Reload: `reload(&source, &changed_paths)`, between steps.
- Check: `snapshot` and `restore`, `eval`, `set_tracing` and `trace`, all
  between steps; `run_tests(&source, filter)`, which makes its own worlds.
- Content is read through `ContentSource`: `DiskSource` for a directory,
  `MemorySource` for files held in memory.
- A `World` is not `Send`: Nybl values are reference counted.
- Scripts run on the native stack of the thread that calls `step`, `eval`
  or `run_tests`. The scripts running at once share one nesting budget,
  which bounds that stack. With the costliest code measured, a long chain
  of asks, `step` took 0.5 MiB in an unoptimised build and 0.2 MiB in an
  optimised one, so a 1 MiB thread, the main thread on Windows, leaves
  half to the app. `run_tests` adds a test function's own budget on top:
  call it on a thread with at least 2 MiB. Parsing is not bounded so: in
  an unoptimised build, Nybl's parser takes about 31 KiB per level of
  nested expression, so loading or evaluating code nested more than about
  30 levels deep can overflow a 1 MiB thread (Nybl issue 205).

## RON

Files are read by the engine's own RON reader, which keeps the line of every
value so that errors can point at it. It reads booleans, integers, floats,
strings (with escapes and raw strings), lists, maps, tuples, structs, an
optional name before a tuple or struct, bare identifiers, comments and
trailing commas. It does not read char or byte literals or `#![..]`
attributes.
