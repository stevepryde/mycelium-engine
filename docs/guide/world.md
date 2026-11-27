# The world

A world is entities. An entity is an id, a set of components and an
optional parent. Components hold per-entity state. Behaviours are Nybl scripts that
react to events. Prefabs describe entities; a scene is a prefab. Engine
systems written in Rust do the per-frame work (see topic `builtins`).

## Files and names

What a file is comes from its name, never its folder. Group files by
feature in any folders you like under `game/`.

| File name | Defines |
| --- | --- |
| `game.ron` (only directly in `game/`) | The game's settings |
| `<name>.component.ron` | Component `<name>` |
| `<name>.event.ron` | Event `<name>` |
| `<name>.ask.ron` | Ask `<name>` |
| `<name>.prefab.ron` | Prefab `<name>`; a scene is a prefab |
| `<name>.behaviour.nybl` | Behaviour `<name>` |
| `<name>.module.nybl` | Module `<name>`: shared functions |
| `<name>.test.nybl` | The game tests of `<name>` (topic `workflow`) |

- `<name>` is lower snake case (`a-z`, `0-9`, `_`, starting with a letter)
  and not a Nybl keyword: `let`, `const`, `fn`, `pub`, `return`, `if`,
  `else`, `while`, `for`, `in`, `repeat`, `break`, `continue`, `use`, `as`,
  `struct`, `enum`, `match`, `try`, `ref`, `true`, `false`, `none`.

> **Warning: no file may be named after a keyword.** This holds for every
> kind: component, event, ask, prefab, behaviour, module and test file. A
> game of matching pairs that adds `game/match/match.component.ron` gets
> ``game/match/match.component.ron: `match` is a reserved word in Nybl`` and no
> `match` component. Name it `pair_match`, `matched` or the like. Common
> traps: `match`, `for`, `in`, `repeat`, `break`, `continue`, `try`, `ref`,
> `enum`, `struct`.
- A name is unique per kind across the game: two `ball.prefab.ron` in
  different folders is an error. A component and a prefab may share a name.
- Any other `.ron` or `.nybl` file is reported as an error. Sprite images
  and 3D models are assets referenced by paths relative to `game/` (topics
  `builtins` and `3d`).
- The engine declares `transform`, `transform3d`, the other built-in
  components and the engine events. A game cannot redeclare them, and
  cannot name a component `id`.
- Content loads in this order: settings, components, events, asks, modules,
  behaviours, prefabs. A file that cannot load is reported with its file
  and line and left out; the rest still loads.

RON here is read by the engine's own reader: booleans, integers, floats,
strings (with escapes and raw strings), lists `[..]`, maps `{..}`, tuples and
structs `(..)`, an optional name before a tuple or struct, bare identifiers,
`//` and `/* */` comments, and trailing commas. No char or byte literals, no
`#![..]` attributes.

## Field types

Components, event payloads and ask parameters are records of typed fields.

| Type | Default | In RON | In a script |
| --- | --- | --- | --- |
| `Bool` | `false` | `true` | bool |
| `Int` | `0` | `3` | int |
| `Float` | `0.0` | `1.5` or `3` | float |
| `Str` | `""` | `"text"` | string |
| `Vec2` | `(0.0, 0.0)` | `(1.0, 2.0)` | record with `x` and `y`; make one with `vec2(x, y)` |
| `Vec3` | `(0.0, 0.0, 0.0)` | `(1.0, 2.0, 3.0)` | record with `x`, `y` and `z`; make one with `vec3(x, y, z)` |
| `Entity` | `None` | `None` only | an entity id (int), or `none` |
| `List(T)` | `[]` | `[a, b]` | array |

Every value is checked against its declaration wherever it enters the world:
in a prefab, returned from a handler, passed to a host function. A `Float`
accepts an integer and stores a float; nothing else converts. `NaN` and
infinities are rejected. An `Entity` may name an entity that has since been
removed; check with `get(id, "...") != none`.

## `game.ron`

Every field is optional; an unknown field is an error.

| Field | Default | Meaning |
| --- | --- | --- |
| `title` | `""` | Window title. |
| `start_scene` | `""` | Prefab loaded as the first scene. |
| `root` | `""` | Prefab the root entity is built from. |
| `tick_rate` | `60` | Fixed steps per second, 1 to 1000. |
| `canvas` | `(960, 540)` | Logical canvas `(width, height)` in units, 1 to 16384. |
| `background` | `"#000000"` | Canvas colour, `#rrggbb`. |
| `actions` | none | Input actions: name to the list of bindings (topic `builtins`). |
| `max_event_chain` | `64` | Longest chain of events one event may cause in a step. |
| `max_events_per_step` | `10000` | Most events one step delivers. |
| `max_script_steps` | `100000` | Interpreter steps one script call may take. |

The paddle game:

```ron
// game/game.ron
(
    title: "Paddle",
    start_scene: "court",
    tick_rate: 60,
    canvas: (960, 540),
    background: "#101418",
    actions: (
        left: ["ArrowLeft", "KeyA", "LeftStickLeft"],
        right: ["ArrowRight", "KeyD", "LeftStickRight"],
    ),
)
```

A saved `game.ron` applies `title`, `background`, `actions` and the three
limits at once. `canvas`, `tick_rate`, `start_scene` and `root` apply only
when the game starts: `reload_status` lists them under
`settings_need_restart`, and `restart_process` applies them. A changed
`start_scene` never switches the running scene; `load_scene` does.

## Components

A component is a named record of fields. Declare one per file:

```ron
// game/paddle/paddle.component.ron
(
    description: "A bat the player steers.",
    fields: (
        speed: (type: Float, default: 420.0),
    ),
)
```

A field is `(type: T)` or `(type: T, default: value)`; without `default` it
takes the type's default. `description` is optional and shows in
`describe_game`. `replicated: true` (default `false`) makes a server send
the component's values to its clients; mark it only when a behaviour
running on a client reads it (topic `multiplayer`). `fields` may be left
out for a marker component that only tags entities:

```ron
// game/court/pit.component.ron
(
    description: "Marks the strip below the paddle where the ball is lost.",
)
```

The rest of the paddle game's components:

```ron
// game/ball/ball.component.ron
(
    description: "The ball's speed, in units a second.",
    fields: (
        speed: (type: Float, default: 320.0),
    ),
)
```

```ron
// game/score/score.component.ron
(
    description: "Paddle hits and misses this session.",
    fields: (
        hits: (type: Int),
        misses: (type: Int),
    ),
)
```

`transform` is declared by the engine: `position: Vec2` (default `(0, 0)`),
`rotation: Float` in radians (default `0`) and `scale: Vec2` (default
`(1, 1)`). It is relative to the parent entity. An entity without a
`transform` adds nothing to its children's placement. It is replicated.

`transform3d` is the replicated 3D transform. Its `position`, `rotation`
and `scale` fields are `Vec3`. See topic `3d` for defaults and coordinates.

## Events

An event is a named payload sent to one entity or to all. It says
something happened and returns nothing.

```ron
// game/ball/hit.event.ron
(description: "The ball hit the paddle.")
```

```ron
// game/ball/missed.event.ron
(description: "The ball fell into the pit.")
```

An event with fields declares them under `payload`, as a component does
under `fields`:

```ron
// shove.event.ron (not part of the paddle game)
(
    description: "Push an entity sideways.",
    payload: (
        by: (type: Float, default: 1.0),
        from: (type: Entity),
    ),
)
```

Engine events (`builtins` adds `collision` and `timer`):

| Event | Payload | Sent |
| --- | --- | --- |
| `tick` | `dt: Float` | to every entity, once per step |
| `spawned` | none | to each entity built from a prefab, parent before child |
| `removed` | none | to an entity being removed and each descendant, children first |
| `scene_loaded` | `scene: Str` | to every entity, after a scene's entities exist |
| `action_pressed` | `action: Str`, `player: Int` | to every entity, when a player's input action becomes held |
| `action_released` | `action: Str`, `player: Int` | to every entity, when a player's input action stops being held |
| `player_joined` | `player: Int` | to every entity, when a player joins; standalone's player 1 in the first step |
| `player_left` | `player: Int` | to every entity, when a player leaves, after its held actions are released |

Scripts cannot send these, nor the built-in `collision` and `timer`.
While an entity handles `removed` it still has its components and may
make requests; it hears no other event, other scripts no longer see it,
and it is deleted when the step ends.

Delivery:

- `send_to(id, ..)` reaches that entity only, not its parent or children.
  `send(..)` reaches every entity that has a handler for it.
- Events are queued and delivered first in, first out. A handler never runs
  inside another handler.
- One event reaches its recipients in ascending entity id, and on one entity
  its behaviours in the order they were attached.
- An event reaches the entities that exist, and have a handler for it, when
  it is delivered.

Loop bounds, in every build: an event caused by a handler is one longer in
its chain than the event the handler was handling, and an event longer than
`max_event_chain` (64) is dropped; a step delivers at most
`max_events_per_step` (10,000) events and drops the rest of the queue. A
drop is reported as `EventDropped` with the chain of event names. The game
continues. A handler may send the event it is handling.

## Prefabs and scenes

A prefab describes one entity and its children.

```ron
// game/score/score.prefab.ron
(
    description: "The score line.",
    components: (
        transform: (),
        text: (text: "hits 0  misses 0", size: 24.0),
        score: (),
    ),
    behaviours: ["score"],
)
```

Fields, all optional: `description`, `prefab` (start as this other prefab),
`name`, `visible`, `enabled`, `persistent`, `components` (component name to
the fields to set; `()` adds the component with its defaults), `behaviours`
(names), `children` (a list of nodes). A child node takes the same fields
(except `description`), plus an optional `key`: a non-empty string, unique
among siblings (including children inherited from `prefab`). Giving a scene
or prefab child a `key` pins its hot-reload identity to that key, so
removing, inserting, or reordering siblings during a live edit keeps
existing entity IDs and scripted state attached to the right children;
children without a `key` continue matching by position among unkeyed
siblings. One entity is built in this order:

1. If `prefab` is given, everything that prefab describes.
2. `components`: each named component is added if absent, then each field
   given is set. Other fields keep the value from step 1, else the declared
   default.
3. `behaviours` are attached after those from step 1. Attaching a behaviour
   adds, with default values, any component the behaviour declares that the
   entity lacks.
4. `children` are added after those from step 1.

A node overrides values only on the entity of the prefab it names, not on
that prefab's children. A prefab that contains itself is an error.

A scene is a prefab loaded as the play space: the paddle game's scene puts
a camera, three walls, the pit, the paddle, the ball and the score in the
court. Several children reuse the `wall` prefab with their own sizes.

```ron
// game/court/court.prefab.ron
(
    description: "The scene: walls on three sides, the paddle, the ball, the pit and the score.",
    children: [
        (components: (transform: (), camera: ())),
        (prefab: "wall", components: (
            transform: (position: (0.0, -266.0)),
            collider: (size: (960.0, 8.0)),
            rect: (size: (960.0, 8.0)),
        )),
        (prefab: "wall", components: (
            transform: (position: (-476.0, 0.0)),
            collider: (size: (8.0, 540.0)),
            rect: (size: (8.0, 540.0)),
        )),
        (prefab: "wall", components: (
            transform: (position: (476.0, 0.0)),
            collider: (size: (8.0, 540.0)),
            rect: (size: (8.0, 540.0)),
        )),
        (prefab: "pit", components: (transform: (position: (0.0, 290.0)))),
        (prefab: "paddle", components: (transform: (position: (0.0, 230.0)))),
        (prefab: "ball"),
        (prefab: "score", components: (transform: (position: (0.0, -230.0)))),
    ],
)
```

The root entity always exists, has id 1, and is built from the `root`
prefab when one is set. A scene is built as a child of the root. Changing
scene removes the old scene entity and everything under it; the root and
anything else not under the scene stay. Keep state that must outlive a
scene (a session score, settings) on the root.

## Behaviours

One behaviour is one Nybl file. One script instance serves every entity the
behaviour is attached to; prefabs attach it.

```nybl
// game/score/score.behaviour.nybl
components("score", "text")

pub fn on_hit(me, event) {
    me.score.hits += 1
    return show(me)
}

pub fn on_missed(me, event) {
    me.score.misses += 1
    return show(me)
}

fn show(me) {
    let hits = me.score.hits
    let misses = me.score.misses
    me.text.text = "hits {hits}  misses {misses}"
    return me
}
```

- `components(..)`, once at the top (after any `use`), names the components
  the handlers receive. Each must be declared. Attaching the behaviour
  gives an entity any of them it lacks.
- `side("authority")`, `side("presentation")` or `side("any")`, once at the
  top, says which roles run the behaviour. Without it the behaviour is
  `authority`: it runs standalone and on a server, never on a client. Leave
  game logic unmarked (topic `multiplayer`). Only an `authority` behaviour
  may change replicated components, spawn, remove or change scene.
- A handler is `pub fn on_<event>(me, event)`, for a declared event. An
  answer is `pub fn answer_<ask>(me, params)` (see Asks). Any other `pub fn`
  is an error; helpers are plain `fn`.
- `me.id` is the entity's id. `me.<component>` is each component named in
  `components(..)`, and no other.
- `event.<field>` is each payload field.
- **Return `me`.** The components in the returned `me` are checked and
  written to the entity. Returning nothing, or a field of the wrong type,
  fails the handler.
- A handler that fails changes nothing: no component, no other entity, no
  event sent, no entity spawned, no random number used. The failure is
  reported once per source line while the script stays loaded, and the game
  continues.
- Use `const` for constants. Declare shared mutable state with `export_var`.
- `use std.math`, `std.iter`, `std.collections`, `std.string` and
  `std.json` are available, and `use <name>` imports game module `<name>`.
  Nybl's own `rand` is disabled; use `random()` and its kin.
- Limits per call, shared with the answers to its asks: `max_script_steps`
  interpreter steps, 16 MiB of memory for all of the world's scripts, and
  shallow recursion: a simple function may recurse 30 calls deep, fewer
  when the recursive call sits inside nested blocks or in an answer that
  was asked from deep code. Exceeding one
  fails the call (`Too much nested code across active
  function calls`). Use loops, not recursion.

### Exported variables

In `mover.behaviour.nybl`, declare a variable at the top and read or write
it by name inside a handler.

```nybl
export_var("steps", "Int", 0)

pub fn on_tick(me, event) {
    set_var("steps", get_var("steps") + 1)
    return me
}
```

Every entity running `mover` in this world contributes to the same count.
Another behaviour can export its own `steps`. Exports use the component
field types, including `Vec2` (a default such as `[0, 0]`), `Entity` and
`List(Int)`. A handler sees its own writes immediately. If it fails, the
writes are discarded. An ask can read its behaviour's exports.

Hot reload keeps each named value that fits its declaration, even if you
edit the default. New or incompatible variables take the declared default.
Removing a declaration removes its value. A failed reload keeps the last
working declarations and values. World snapshots include exports. Each
game process owns its own copy, and a fresh world starts from defaults.

### Nybl in brief

Nybl is a small dynamically typed language (full docs:
https://nybl-lang.com/docs).

```nybl
use std.math                        // flat import: clamp(..), PI
use launch.{upward}                 // one name from a game module
use launch as l                     // namespaced: l.upward(..)

const MAX = 3

fn helper(a, b) {
    let total = a + b               // let only inside functions
    if total > MAX {
        total = MAX
    } else if total < 0 {
        total = 0
    }
    for item in [1, 2, 3] { total += item }
    let text = "total {total}"      // interpolates a plain variable only
    let angle = 0.5
    return angle.sin() * text.len()  // math is methods on the number: angle.sin()
}
```

`none` is the absent value. Records (`me.transform.position`) are copied by
value: change a field and assign the record back through `me`, or write the
path in full (`me.motion.velocity.x *= 1.05`). Maps are `{"key": value}`,
read with `m["key"]`. `/` always gives a float: `3 / 2` is `1.5`.

### What scripts can call

Each entry below was run in this engine. Anything not listed here or in the
host API is not there.

**Numbers are methods, not functions.** `x.min(y)` works; `min(x, y)`
fails with "Function `min` not found". Write `a.abs()`, not `abs(a)`. A
negative literal needs brackets: `(-1.5).abs()`.

| On a number `x` | Gives |
| --- | --- |
| `x.abs()`, `x.sqrt()`, `x.pow(y)`, `x.exp()`, `x.log()` (natural) | the usual |
| `x.sin()`, `x.cos()`, `x.tan()` | radians in. There is no `asin`, `acos`, `atan` or `atan2`. |
| `x.min(y)`, `x.max(y)` | the smaller, the larger; a float if either is a float |
| `x.floor()`, `x.ceil()`, `x.round()` | an Int |
| `x.to_int()`, `x.to_float()`, `x.to_str()` | conversions |
| `x % y` | remainder |

From `use std.math` (plain functions, only after the `use`):
`clamp(x, low, high)`, `sign(x)` (-1, 0 or 1), `mean(list)`, `gcd(a, b)`,
`lcm(a, b)`, `factorial(n)`, and the constants `PI`, `TAU`, `E`. Without
the `use`, `clamp` and `PI` are not found. `use std.math as m` gives
`m.clamp(..)`, `m.PI`.

| On a string `s` | Gives |
| --- | --- |
| `s.len()`, `s.contains(t)`, `s.starts_with(t)`, `s.ends_with(t)`, `s.index_of(t)` | as named |
| `s.split(sep)`, `s.replace(old, new)`, `s.upper()`, `s.lower()`, `s.trim()`, `s.slice(start, end)` | as named |
| `s.to_int()`, `s.to_float()` | the number it spells |

| On a list `l` | Gives |
| --- | --- |
| `l.len()`, `l.has(v)`, `l.index_of(v)`, `l.slice(start, end)`, `l.join(sep)` | as named |
| `l.push(v)`, `l.pop()`, `l.insert(i, v)`, `l.remove(i)`, `l.sort()`, `l.reverse()`, `l.truncate(n)`, `l.clear()` | change `l` in place |

| On a map `m` | Gives |
| --- | --- |
| `m.len()`, `m.has(key)`, `m.keys()`, `m.values()`, `m.remove(key)` | as named |

On any value: `v.to_str()`, `v.type()`, `v.is_none()`, `v.is_some()`.

Plain functions without a `use`: `range(n)`, `range(start, end)`,
`range(start, end, step)` (a list, at most 10,000 values), `print(v)`,
`panic(message)` (fails the handler), and `try_call(fn() { ... })`, which
returns a `Result` with `r.is_ok()`, `r.is_err()`, `r.unwrap()`,
`r.unwrap_or(v)`. `rand` is switched off: use `random()`.

`use std.iter` adds `map`, `filter`, `reduce(list, initial, f)`, `sum`,
`product`, `min_array`, `max_array`, `take`, `drop`, `zip`, `enumerate`,
`all`, `any`, `count`, `find`, `find_index`, `flatten`, each taking the list
first: `sum(l)`, `map(l, fn(x) { return x * 2 })`. `use std.string` adds
`pad_left(s, width, ch)`, `pad_right`, `center`, `chars`, `reverse`,
`join(list, sep)`.

Not in Nybl, each a common first mistake:

| Written | Fails because | Write |
| --- | --- | --- |
| `for i in 0..10` | no `..` ranges | `for i in range(0, 10)`, or `repeat 10 { }` |
| `min(a, b)`, `abs(x)`, `sqrt(x)`, `len(l)`, `int(x)`, `str(x)` | not functions | `a.min(b)`, `x.abs()`, `x.sqrt()`, `l.len()`, `x.to_int()`, `x.to_str()` |
| `a // b` | `//` starts a comment | `(a / b).floor()` |
| `x ** 2` | no `**` | `x.pow(2)` or `x * x` |
| `a and b`, `not a` | no word operators | `a && b`, `!a` |
| `v + w`, `v * 2.0`, `v.length()` on a Vec2 or Vec3 | vectors have fields only | work on each field: `vec2(v.x * 2.0, v.y * 2.0)`, `(v.x * v.x + v.y * v.y).sqrt()` |

### Host API

Everything a script can call beyond the language. `id` is an entity id. A
wrong name, field or value type fails the handler at that line.

| Function | Does |
| --- | --- |
| `components(name, ...)` | Declares the handlers' components. Top of the script only. |
| `side(name)` | Declares where the behaviour runs: `"authority"`, `"presentation"` or `"any"`. Top of the script only. |
| `time() -> Float` | Simulated seconds since the world began: `tick() / tick_rate`. |
| `dt() -> Float` | Length of one step in seconds. |
| `tick() -> Int` | Number of the current step: 1 in the first step. |
| `random() -> Float` | Next value of the seeded random stream, in `[0, 1)`. |
| `random_range(low, high) -> Float` | Random float in `[low, high)`. |
| `random_int(low, high) -> Int` | Random integer in `[low, high)`. |
| `vec2(x, y) -> Vec2` | A Vec2 value. |
| `vec3(x, y, z) -> Vec3` | A Vec3 value. |
| `root() -> Int` | Id of the root entity. |
| `scene() -> Int or none` | Id of the current scene entity. |
| `parent(id) -> Int or none` | An entity's parent. |
| `children(id) -> [Int]` | An entity's children, in the order they were added. |
| `get(id, component) -> record or none` | A copy of another entity's component; `none` if the entity is gone or lacks it. |
| `find(component, ...) -> [Int]` | Ids of entities that have all the named components, ascending. |
| `spawn(prefab, overrides?) -> Int` | Requests a new entity under the scene. Returns its id at once. |
| `spawn_child(parent_id, prefab, overrides?) -> Int` | As `spawn`, under the given entity. |
| `remove(id)` | Requests removal of an entity and its children. |
| `send(event, payload?)` | Queues an event for every entity. |
| `send_to(id, event, payload?)` | Queues an event for one entity. |
| `set(id, component, field, value)` | Requests a change to one field of another entity. |
| `load_scene(prefab)` | Requests a scene change at the start of the next step. |
| `ask(id, ask, params?) -> answer` | Puts an ask to one entity and returns its answer now. |
| `action_held(action, player?) -> Bool` | Whether a player holds an input action. Without `player`, or with `0`: whether any player does. |
| `action_value(action, player?) -> Float` | A player's value of an input action, 0 to 1 (topic `builtins`). Without `player`, or with `0`: the largest value any player gives it. |
| `players() -> [Int]` | The players' numbers, ascending. Standalone has one, player 1. |
| `print(value)` | Logs the value; it shows in `read_logs`. |

`payload` and `params` are maps, `{"field": value}`; fields left out take
their defaults. `overrides` is `{"component": {"field": value}}`.

`spawn`, `spawn_child`, `remove`, `send`, `send_to`, `set` and `load_scene`
are requests. Inside the handler the world stays as it was when the handler
started: `get` shows old values, and a spawned entity does not exist yet
though its id is known. When the handler returns normally its returned
components are written first, then its requests are applied in the order it
made them. `set` or `remove` on an entity that is gone does nothing. Reads
of other entities see the world as of the last handler that returned.

In a `presentation` or `any` behaviour, `spawn`, `spawn_child`, `remove`,
`load_scene` and a `set` of a replicated component fail at their line, and
so does a handler returning `me` with a replicated component changed: such
a behaviour runs on a client, where all of that is the server's, and it is
refused the same in every role, a game test included (topic
`multiplayer`).

The paddle game's ball. The engine moves and bounces it; the script serves
it, aims it off the paddle and handles a miss:

```nybl
// game/ball/ball.behaviour.nybl
use launch.{upward}

components("transform", "motion", "timer", "ball")

// Serve: downwards, up to about 30 degrees either side.
pub fn on_timer(me, event) {
    let angle = random_range(-0.5, 0.5)
    me.motion.velocity = vec2(angle.sin() * me.ball.speed, angle.cos() * me.ball.speed)
    return me
}

pub fn on_collision(me, event) {
    if get(event.other, "paddle") != none {
        // The engine has bounced the ball already; the paddle decides the angle.
        let aim = ask(event.other, "aim", {"x": me.transform.position.x})
        me.motion.velocity = upward(aim, me.ball.speed)
        send("hit")
    } else if get(event.other, "pit") != none {
        me.transform.position = vec2(0.0, 0.0)
        me.motion.velocity = vec2(0.0, 0.0)
        me.timer.running = true
        send("missed")
    }
    return me
}
```

## Asks

An ask is a typed question put to one entity and answered inside the same
handler call. Answering changes nothing.

```ron
// game/paddle/aim.ask.ron
(
    description: "Where a ball at `x` should leave this paddle: -1 far left, 0 straight up, 1 far right.",
    params: (
        x: (type: Float),
    ),
    answer: (type: Float, default: 0.0),
)
```

`params` is optional; `answer` is required. Its `default` (the type's
default if not given) comes back whenever the ask cannot be answered. An ask
with several values answers a `List(..)`.

The paddle answers it, and steers itself from the input actions:

```nybl
// game/paddle/paddle.behaviour.nybl
use std.math

components("transform", "motion", "rect", "paddle")

pub fn on_action_pressed(me, event) {
    return steer(me)
}

pub fn on_action_released(me, event) {
    return steer(me)
}

pub fn answer_aim(me, params) {
    let half = me.rect.size.x / 2.0
    return clamp((params.x - me.transform.position.x) / half, -1.0, 1.0)
}

// Velocity follows the actions: both held, or neither, stops the paddle.
fn steer(me) {
    let direction = action_value("right") - action_value("left")
    me.motion.velocity = vec2(direction * me.paddle.speed, 0.0)
    return me
}
```

- An answer is `pub fn answer_<ask>(me, params)` and returns the answer,
  not `me`. `me` is a copy that is never written back. Do not name the
  second parameter `ask`: it would hide the `ask` function.
- `ask(id, "name", params?)` returns the answer of the one behaviour on
  that entity that answers it, or the default when none does or the entity
  is gone. Two behaviours on one entity answering the same ask is an error:
  the asking handler fails at the `ask`.
- **An answer must not change the world.** `spawn`, `spawn_child`,
  `remove`, `send`, `send_to`, `set`, `load_scene`, `random`,
  `random_range` and `random_int` fail an answer. To change something,
  answer, and let the asker send an event.
- An answer that fails, or returns the wrong type, is reported against the
  answering script and the asker receives the default.
- An answer may ask other entities. An ask that would re-enter a script
  already running is refused, reported, and returns the default. One script
  serves every entity of its behaviour, so a behaviour cannot ask another
  entity something that same behaviour answers. Nested answers share the
  call's nesting budget: an ask past it fails the answer, and the asker
  receives the default.
- An answer sees the world as the asking handler found it, without the
  asker's own pending changes.

## Modules

A module is a Nybl file of functions, constants and types that behaviours
share. It holds no state.

```nybl
// game/shared/launch.module.nybl
// Turn a paddle's aim (-1 to 1) into an upward velocity, up to 60 degrees
// either side of straight up. Up is -y.
const MAX_ANGLE = 1.0472

fn upward(aim, speed) {
    let angle = aim * MAX_ANGLE
    return vec2(angle.sin() * speed, -angle.cos() * speed)
}
```

- `use <name>` imports `<name>.module.nybl` from wherever it is, and brings
  all its names in unqualified: `use launch` then `upward(..)`. Name what
  you take with `use launch.{upward}`, or keep a prefix with
  `use launch as l` and call `l.upward(..)`. `launch.upward(..)` after a
  plain `use launch` fails: there is no `launch` variable.
- A module may import modules. A behaviour can never be imported.
- The top level of a module holds only `fn`, `const`, `struct`, `enum`,
  methods and `use`. A top-level `let`, or any statement that would run on
  import, is an error.
- Module functions may call the host API; they run as part of the calling
  behaviour. A failure inside a module is reported at the module's file and
  line.

## Wiring

The engine reads each behaviour's wiring from its script and the modules it
imports: the events it handles (its `on_<event>` functions), the events each
handler may send (the `send` and `send_to` calls it may reach), the asks it
answers and the asks it puts. That is why names in `send`, `send_to` and
`ask` must be string literals. Reach is by function name, so the wiring may
list more than a run does, never less.

A cycle is a run of
events that can cause each other without end, such as `ping` handled by a
script that sends `pong`, handled by one that sends `ping`. A cycle is
allowed; the loop bounds stop it at run time. When a change makes a new
cycle possible it is reported once as a `Wiring` diagnostic naming each
event and the behaviour that carries it on; it shows in `read_logs`.

## The step

The world advances in fixed steps of `1 / tick_rate` seconds. One step:

1. The tick counter advances.
2. A scene change requested during the previous step is applied.
3. `tick` is queued behind any event already waiting (input action events,
   events from tools, then the scene change's events).
4. The queue is delivered until it is empty.
5. Engine systems run: movement and collision, then timers.
6. The queue is delivered until it is empty again (`collision`, then
   `timer`, and whatever their handlers send).
7. Entities removed during the step are deleted.
8. Input actions tapped since the last step (pressed and released before a
   step saw them) are released: a tap is held for exactly one step.

Time comes only from the tick counter and randomness from one seeded
stream, so the same seed and the same input give the same world,
standalone and on a server. A velocity or position a handler sets in step
6 is used from the next step's movement.

A client's step is 3, 4, 7 and 8: its tick, scene and entities are the
server's, and engine systems do not run there.
