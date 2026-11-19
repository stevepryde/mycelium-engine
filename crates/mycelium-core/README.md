# mycelium-core

The world, its definitions, project loading and hot reload, Nybl behaviour
hosting and the fixed step. No window, renderer, clock, socket or file
watching; builds for `wasm32-unknown-unknown`.

This file is the reference for what goes in a game's content directory and
how the engine runs it.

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

- A name is lower snake case (`a-z`, `0-9`, `_`, starting with a letter) and
  not a Nybl keyword.
- A name is unique per kind across the whole game: two `ball.prefab.ron` in
  different folders is an error.
- Any other `.ron` or `.nybl` file is reported. Files with other extensions
  are assets and are ignored here.
- The engine declares the component `transform`, the drawing components and
  the events `tick`, `spawned`, `removed`, `scene_loaded`, `action_pressed`
  and `action_released`. A game cannot redeclare anything the engine
  declares, and cannot name a component `id`.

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
        fire: ["Space", "GamepadSouth"],
    ),
)
```

The values shown are the defaults; `title`, `start_scene`, `root` and
`actions` default to empty. `canvas` and `background` are for the client:
core only stores them. An action name is lower snake case. Binding names are
kept exactly as written; the client decides what each means.

## Field types

Components and event payloads are records of typed fields.

| Type | Default | Written in RON | In a script |
| --- | --- | --- | --- |
| `Bool` | `false` | `true` | bool |
| `Int` | `0` | `3` | int |
| `Float` | `0.0` | `1.5` or `3` | float |
| `Str` | `""` | `"text"` | string |
| `Vec2` | `(0.0, 0.0)` | `(1.0, 2.0)` | struct with `x` and `y`; make one with `vec2(x, y)` |
| `Entity` | `None` | `None` only | an entity id (int), or `none` |
| `List(T)` | `[]` | `[a, b]` | array |

Every value is checked against its declaration wherever it enters the world:
in a prefab, returned from a handler, passed to a host function, or set from
Rust. A `Float` accepts an integer and stores a float. Nothing else
converts. `NaN` and infinities are rejected. An `Entity` may name an entity
that has since been removed.

## Components

```ron
// health.component.ron
(
    description: "Hit points.",
    fields: (
        hp: (type: Int, default: 10),
        regen: (type: Float),          // default 0.0
        tags: (type: List(Str)),
    ),
)
```

`transform` is declared by the engine: `position: Vec2` (default `(0, 0)`),
`rotation: Float` in radians (default `0`), `scale: Vec2` (default
`(1, 1)`). It is relative to the parent entity. An entity without a
`transform` contributes nothing to its children's placement.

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
| `action_pressed` | `action: Str` | to every entity, when an input action becomes held |
| `action_released` | `action: Str` | to every entity, when an input action stops being held |

Scripts cannot send engine events. While an entity handles `removed` it
still has its components and may make requests; it hears no other event,
other scripts no longer see it, and it is deleted when the step ends.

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

Every field is optional. A child takes `prefab`, `components`, `behaviours`
and `children`, with the same meaning. One entity is built in this order:

1. If `prefab` is given, everything that prefab describes.
2. `components`: each named component is added if absent, then each field
   given here is set. Fields not given keep the value from step 1, else the
   declared default.
3. `behaviours` are attached after those from step 1. Attaching a behaviour
   gives the entity, with default values, any component the behaviour
   declares and the entity lacks.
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
- Top-level `let` is an error: all state lives in components. Use `const`
  for constants.
- `use std.math`, `std.iter`, `std.collections`, `std.string` and `std.json`
  are available, and `use <name>` imports the game module `<name>`; see
  Modules. `use` belongs at the top level of the file. Nybl's own `rand` is
  disabled; use the functions below.
- Event and ask names are string literals: `send("hit")`, never
  `send(name)`. A computed name in `send`, `send_to` or `ask` fails to load,
  with its line. See Wiring.
- Limits per call: `max_script_steps` interpreter steps, 16 MiB of memory,
  and Nybl's nesting budget of 64, which stops deep recursion. A call that
  exceeds one fails like any other failing handler. An answer is a call of
  its own, with its own limits.

### Host API

Everything a script can reach beyond the language. `id` arguments are entity
ids. A call with a wrong name, field or value type fails the handler at that
line.

| Function | Does |
| --- | --- |
| `components(name, ...)` | Declares the handlers' components. Top of the script only. |
| `time() -> Float` | Simulated seconds since the world began: `tick() / tick_rate`. |
| `dt() -> Float` | Length of one step in seconds. |
| `tick() -> Int` | Number of the current step, starting at 1. |
| `random() -> Float` | Next value of the seeded random stream, in `[0, 1)`. |
| `random_range(low, high) -> Float` | Random float in `[low, high)`. |
| `random_int(low, high) -> Int` | Random integer in `[low, high)`; `high` is excluded. |
| `vec2(x, y) -> Vec2` | A Vec2 value. |
| `root() -> Int` | Id of the root entity. |
| `scene() -> Int or none` | Id of the current scene entity. |
| `parent(id) -> Int or none` | An entity's parent. |
| `children(id) -> [Int]` | An entity's children, in the order they were added. |
| `get(id, component) -> component or none` | Another entity's component as it is now; `none` if the entity is gone or lacks it. A copy. |
| `find(component, ...) -> [Int]` | Ids of entities that have all the named components, ascending. |
| `spawn(prefab, overrides?) -> Int` | Requests a new entity as a child of the scene. Returns its id at once. |
| `spawn_child(parent_id, prefab, overrides?) -> Int` | As `spawn`, under the given entity. |
| `remove(id)` | Requests removal of an entity and its children. |
| `send(event, payload?)` | Queues an event for every entity. |
| `send_to(id, event, payload?)` | Queues an event for one entity. |
| `set(id, component, field, value)` | Requests a change to one field of another entity. |
| `load_scene(prefab)` | Requests a scene change at the start of the next step. |
| `ask(id, ask, params?) -> answer` | Puts an ask to one entity and returns its answer at once. See Asks. |
| `action_held(action) -> Bool` | Whether an input action is held. |
| `action_value(action) -> Float` | An input action's analog value. |
| `print(value)` | Reported as a `Log` diagnostic. |

`payload` and `params` are `{"field": value}`; fields left out take their
declared defaults. `overrides` is `{"component": {"field": value}}`.

`spawn`, `remove`, `send`, `send_to`, `set` and `load_scene` are requests.
Inside the handler the world is still as it was when the handler started:
`get` shows old values, and a spawned entity does not exist yet although its
id is known. When the handler returns normally, its returned components are
written first and then its requests are applied in the order it made them.
`set` on an entity that is gone, and `remove` of one that is gone, do
nothing.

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
  receives the default.
- An answer may put asks of its own to other scripts. An ask that would
  re-enter a script that is already running is refused: it is reported at
  the `ask` and returns the default. One script serves every entity its
  behaviour is attached to, so a behaviour cannot ask another entity for
  something that same behaviour answers. At most 4 scripts run at once: a
  handler and three answers nested inside it. A deeper ask is refused the
  same way.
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

`World::definitions().behaviours` holds each behaviour's side (`events`,
`sends` by handled event, `answers`, `puts`, `modules`). `World::wiring()`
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

## Input actions

Scripts read input as named actions, never keys or buttons. `game.ron`
declares the actions and what is bound to each. The client turns bindings
into calls to `World::set_action(action, held, value)` before each step.

- An action's state is world state: whether it is held, and its analog
  value (1 or 0 for a key or button, the deflection for an axis). It stays
  as set until it is set again.
- When `held` changes, `action_pressed` or `action_released` is sent to
  every entity, with the action's name in `event.action`. They are
  delivered at the start of the next step, before `tick`, in the order the
  changes were made.
- `action_held(name)` and `action_value(name)` read the state from any
  handler or answer.
- An action that `game.ron` does not declare is an error in a script, at
  the line that names it. Set from the app, it is reported as an `Input`
  diagnostic and ignored.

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

Time is the tick counter and randomness is one stream seeded when the world
is created, so the same seed and the same events from outside give the same
world.

## Diagnostics

`World::drain_diagnostics` returns everything reported since the last call.
Each has a `kind`, `file` (path in the content directory), `line` and
`message`.

| Kind | Means |
| --- | --- |
| `Content` | A file could not be loaded. |
| `Script` | A handler failed, or a request could not be carried out. |
| `EventDropped` | An event was dropped at a loop bound. |
| `Log` | A script called `print`. |
| `Wiring` | A load or reload made a cycle in the event wiring possible. |
| `Input` | The app set an input action that `game.ron` does not declare, or gave it a value that is not finite. |

## Hot reload

`World::reload(source, changed)` brings a running world to what the content
files now say. `changed` lists the paths, relative to the content root, of
files created, modified or deleted. Core does not watch files: the app
calls `reload` between two steps.

What is loaded again is what derives from the change, and nothing else:

| Changed | Loaded again |
| --- | --- |
| A behaviour script | That behaviour. |
| A module | The module and every behaviour that imports it, directly or through another module. |
| A component | The component and the prefabs that give it values. Behaviours are not. |
| An event or ask | The declaration. Behaviours are not. |
| A prefab | The prefab. |
| `game.ron` | The settings, and every behaviour if `max_script_steps` changed. |

Entities keep their state. A behaviour that is loaded again starts with no
memory of what it has reported.

**A file that fails changes nothing.** A parse error, invalid data or a
script that does not load leaves the last version that loaded running, and
is reported with its file and line. Nothing of it is applied. Other files
of the same reload are not held back by it.

- A failed file is tried again on every later reload, so it loads as soon
  as what it was waiting for arrives, without being saved again.
- A deleted file takes its definition with it only once nothing loaded
  uses it. Until then the definition stays, and each use is reported: a
  behaviour that declares, handles, answers or imports it, a prefab that
  uses, attaches or starts from it. Deleting `game.ron` keeps the settings.
- `start_scene` and `root` in a reloaded `game.ron` take effect at the next
  start. A reload does not change scene.

`reload` returns a `ReloadReport`:

- `reloaded`: each definition now running from new content, as `kind`,
  `name`, `file` and `removed`, in load order.
- `failed`: every file whose present content is not what is running, with
  why, as diagnostics. This is the whole list after the reload, not only
  what this reload added. A failure is also queued for
  `drain_diagnostics` when it is news: its file was just changed, or it
  differs from that file's failure before.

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
- Children are matched by position in `children`. A child the prefab
  gained is built and receives `spawned`. A child the prefab lost is
  removed and receives `removed`. A child the game removed is not built
  again. Add new children at the end to leave the others matched.
- Values given to `spawn` as overrides count as changes by the game.

An entity made in code is not accounted for by any prefab: rule 2 and the
defaults apply to it.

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
  `field`, `transform`, `world_transform`, `parent`, `children`,
  `behaviours`, `entity_info` (serialises to plain JSON), `definitions`
  (settings, components, events, asks, modules, prefabs, behaviours),
  `wiring`, `HOST_API`.
- Write: `send`, `set_action`, `spawn`, `remove`, `load_scene`,
  `create_entity`, `insert_component`, `set_field`.
- Reload: `reload(&source, &changed_paths)`, between steps.
- Content is read through `ContentSource`: `DiskSource` for a directory,
  `MemorySource` for files held in memory.
- A `World` is not `Send`: Nybl values are reference counted.

## RON

Files are read by the engine's own RON reader, which keeps the line of every
value so that errors can point at it. It reads booleans, integers, floats,
strings (with escapes and raw strings), lists, maps, tuples, structs, an
optional name before a tuple or struct, bare identifiers, comments and
trailing commas. It does not read char or byte literals or `#![..]`
attributes.
