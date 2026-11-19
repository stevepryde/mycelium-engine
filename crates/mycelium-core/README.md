# mycelium-core

The world, its definitions, project loading, Nybl behaviour hosting and the
fixed step. No window, renderer, clock or socket; builds for
`wasm32-unknown-unknown`.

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
| `<name>.ask.ron` | Ask declaration | reserved, not loaded yet |
| `<name>.module.nybl` | Shared Nybl module | reserved, not loaded yet |

- A name is lower snake case (`a-z`, `0-9`, `_`, starting with a letter) and
  not a Nybl keyword.
- A name is unique per kind across the whole game: two `ball.prefab.ron` in
  different folders is an error.
- Any other `.ron` or `.nybl` file is reported. Files with other extensions
  are assets and are ignored here.
- The engine declares the component `transform` and the events `tick`,
  `spawned`, `removed` and `scene_loaded`. A game cannot redeclare them, and
  cannot name a component `id`.

Load order is settings, components, events, behaviours, prefabs. A file that
cannot be loaded is reported with its file, and its line where there is one,
and left out; the rest of the game still loads.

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
)
```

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
  event. Any other `pub fn` is an error; helper functions are plain `fn`.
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
  are available. Nybl's own `rand` is disabled; use the functions below.
- Limits per call: `max_script_steps` interpreter steps, 16 MiB of memory,
  and Nybl's nesting budget of 64, which stops deep recursion. A call that
  exceeds one fails like any other failing handler.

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
| `print(value)` | Reported as a `Log` diagnostic. |

`payload` is `{"field": value}`; fields left out take their declared
defaults. `overrides` is `{"component": {"field": value}}`.

`spawn`, `remove`, `send`, `send_to`, `set` and `load_scene` are requests.
Inside the handler the world is still as it was when the handler started:
`get` shows old values, and a spawned entity does not exist yet although its
id is known. When the handler returns normally, its returned components are
written first and then its requests are applied in the order it made them.
`set` on an entity that is gone, and `remove` of one that is gone, do
nothing.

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
   (events from outside, then the scene change's events).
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
  `behaviours`, `entity_info` (serialises to plain JSON), `definitions`,
  `HOST_API`.
- Write: `send`, `spawn`, `remove`, `load_scene`, `create_entity`,
  `insert_component`, `set_field`.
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
