# Built-in components, events and input

The engine declares these in every game. Use them in prefabs and in a
behaviour's `components(..)` like your own; a game cannot redeclare them.
Every field is optional in a prefab and takes the default shown.

`transform` and the drawing components (`rect`, `circle`, `sprite`, `text`)
and `camera` are replicated: a server sends them to its clients, so a
client draws a game correctly without any mark. `motion`, `collider` and
`timer` are not replicated, and movement, collision and timers run only
standalone and on a server (topic `multiplayer`).

The replicated components `transform3d`, `mesh3d`, `camera3d` and
`directional_light3d` are covered in topic `3d`.

In 2D, positions and sizes are canvas units (one unit is one canvas pixel
at camera zoom 1), +x right and **+y down**. Rotations are radians,
clockwise on screen. Velocities are units per second, times seconds. A
colour is `#rrggbb` or `#rrggbbaa`; anything else is reported and that item
is not drawn.

## Drawing

Data only: the game window draws them; a headless world (tests, a
server) ignores them. Each is placed by its entity's world transform,
smoothed between the previous and current step.

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `rect` | `size` | `Vec2` | `(16.0, 16.0)` | Width and height, centred on the entity. |
| `circle` | `radius` | `Float` | `8.0` | Centred on the entity. |
| `sprite` | `texture` | `Str` | `""` | Image path in `game/`, such as `"ball/ball.png"`. |
| | `size` | `Vec2` | `(0.0, 0.0)` | Drawn size; `(0, 0)` uses the image's own. `color` tints it. |
| `text` | `text` | `Str` | `""` | One line of text. |
| | `size` | `Float` | `16.0` | Height in units. |
| | `align` | `Str` | `"center"` | `left`, `center` or `right` of the entity's position. |

All four also have `color: Str` (default `"#ffffff"`), `z: Float` (default
`0.0`) and `screen: Bool` (default `false`).

- An entity may carry several of them; each draws at the entity.
- Higher `z` draws on top. Every world item draws below every
  `screen: true` item.
- `screen: true` places the item in canvas coordinates, (0, 0) at the
  top-left of the window, unaffected by the camera: use it for a HUD.
- A rect and a sprite rotate with the transform. A rect's size, a sprite's
  size and a text's height scale with it; a circle's radius scales by the
  larger axis.
- Text is centred vertically on the entity.
- A sprite's texture loads on first use and again when its file changes. One
  that cannot load is reported once and not drawn.

## Camera

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `camera` | `zoom` | `Float` | `1.0` | Above 0. The view shows `canvas / zoom` units. |

The view is centred on the world position of the camera entity with the
lowest id. With no camera, world (0, 0) is the top-left corner of the
canvas and the view shows (0, 0) to (canvas width, canvas height). To
follow something, make the camera a child of it, or move the camera
entity.

## Movement and collision

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `motion` | `velocity` | `Vec2` | `(0.0, 0.0)` | Units per second, in world space. |
| `collider` | `size` | `Vec2` | `(16.0, 16.0)` | Width and height of a box. |
| | `radius` | `Float` | `0.0` | Above 0, the collider is a circle of this radius and `size` is ignored. |
| | `trigger` | `Bool` | `false` | Reports contact, blocks nothing, is never blocked. |
| | `bounce` | `Bool` | `false` | When this entity's motion hits a solid, reflect its velocity. |
| | `touching` | `List(Entity)` | `[]` | Kept by the engine: the colliders touching this one, ascending id. Do not set it. |

| Event | Payload | Sent |
| --- | --- | --- |
| `collision` | `other: Entity`, `normal: Vec2` | to both entities when two colliders start touching |

- **Movement.** Every step, each entity with `motion` and `transform` moves
  by `velocity * dt()`. The engine converts the world-space move into the
  entity's own `transform.position`.
- **Shapes.** A collider is centred on its entity and scaled by its world
  scale (a circle by the larger axis). Rotation is ignored: boxes stay
  axis-aligned.
- **Solids.** A collider that is not a `trigger` is solid. A moving solid is
  swept along its whole path, so it cannot pass through another solid
  however fast it goes or however thin the other is. Where it would hit, it
  stops 0.01 units short of the surface, then:
  - with `bounce: true` its velocity is reflected off the surface at the
    same speed, it travels the rest of the step in the new direction, and
    `motion.velocity` is updated;
  - with `bounce: false` it slides along the surface for the rest of the
    step. `motion.velocity` is left as set, so it keeps pressing against
    the surface until a script changes it.

  At most 4 contacts are resolved per entity per step. An entity that
  starts a step overlapping a solid is not pushed out; it is only blocked
  from moving deeper.
- **What moves what.** Only an entity's own `motion` moves it. A moving
  solid is blocked by every other solid and pushes nothing. A solid without
  `motion` never moves: use one for walls and bricks.
- **Triggers.** A trigger reports contact with any collider its path
  crosses, or that crosses it, and changes neither entity's movement.
- **Contact.** Only pairs where at least one has `motion` are checked: two
  colliders without `motion` never report each other. Two colliders are in
  contact when a moving one hits, crosses or ends the step within 0.02
  units of the other.
- **The event.** `collision` is sent once when a contact starts, not again
  while the two stay in contact, and again after they part and meet once
  more. It goes to both entities, lower id first. `other` is the other
  entity. `normal` is the unit direction from the other entity towards this
  one, so the two get opposite normals: a ball hitting a wall on its right
  gets `(-1, 0)`; the wall gets `(1, 0)`.
- **Order.** Entities move one at a time in ascending id, each against
  where the others are at that moment.

In the paddle game, walls are solids without motion. The scene gives each
its own size (topic `world`, the scene):

```ron
// game/court/wall.prefab.ron
(
    description: "A solid bar. The scene sets its size.",
    components: (
        transform: (),
        collider: (),
        rect: (color: "#2e5e4e"),
    ),
)
```

The pit is a trigger below the paddle, invisible because it has nothing to
draw. Its `pit` component only marks it, so the ball can tell what it hit:

```ron
// game/court/pit.prefab.ron
(
    description: "A trigger below the paddle: it reports the ball without stopping it.",
    components: (
        transform: (),
        collider: (size: (960.0, 20.0), trigger: true),
        pit: (),
    ),
)
```

The paddle is a moving solid without `bounce`: the side walls stop it, and
its script sets its velocity only when input changes:

```ron
// game/paddle/paddle.prefab.ron
(
    description: "The bat. The left and right actions move it; the side walls stop it.",
    components: (
        transform: (),
        motion: (),
        collider: (size: (120.0, 14.0)),
        rect: (size: (120.0, 14.0), color: "#e0e0e0"),
        paddle: (),
    ),
    behaviours: ["paddle"],
)
```

## Timers

| Component | Field | Type | Default | Meaning |
| --- | --- | --- | --- | --- |
| `timer` | `interval` | `Float` | `1.0` | Seconds of game time between firings. |
| | `repeat` | `Bool` | `false` | Fire every `interval` instead of once. |
| | `running` | `Bool` | `true` | Counting. Set it to start or stop the timer. |
| | `elapsed` | `Float` | `0.0` | Seconds counted towards the next firing. |

| Event | Payload | Sent |
| --- | --- | --- |
| `timer` | none | to the timer's own entity when `interval` has passed |

- Each step a running timer adds `dt()` to `elapsed`, counting the step it
  was added in, and fires in the step `elapsed` reaches `interval`. At 60
  steps a second, a timer in the start scene with `interval: 0.5` fires in
  step 30, when `time()` is 0.5.
- A one-shot timer then sets `running` to `false` and `elapsed` to 0; set
  `running` to `true` to run it again. A repeating timer keeps running.
- A timer fires at most once per step. One timer per entity: for several,
  put each on a child entity.

The ball is a moving solid that bounces. Its one-shot timer serves it a
second after it appears, and its script restarts the timer after a miss:

```ron
// game/ball/ball.prefab.ron
(
    description: "The ball. The engine moves it and bounces it off walls and the paddle.",
    components: (
        transform: (),
        motion: (),
        collider: (radius: 8.0, bounce: true),
        circle: (radius: 8.0, color: "#ffcc33"),
        timer: (interval: 1.0),   // one-shot: serves the ball a second after it appears
        ball: (),
    ),
    behaviours: ["ball"],
)
```

## Built-in systems in the step

Movement and collision, then timers, run in step 5 of the step order
(topic `world`). The `collision` and `timer` events they send are delivered
in step 6 of the same step, collisions first. A velocity or position a
handler sets then is used from the next step's movement. A game rarely
needs a `tick` handler: set a velocity, react to `collision` and `timer`.

## Input actions

Scripts never see keys or buttons, only named actions. `game.ron` declares
each action and what is bound to it:

```ron
actions: (
    left: ["ArrowLeft", "KeyA", "LeftStickLeft"],
    jump: ["Space", "PadSouth"],
),
```

- An action name is lower snake case. Its state is world state, kept for
  each player: whether it is held, and its value, the largest of its
  bindings' values. A key or button reads 1 or 0. A stick direction reads
  its deflection, 0 below 0.2 and up to 1, and holds the action from 0.5.
  A process's own keys, mouse and controllers are its player's:
  standalone's player 1, or on a client the player the server gave it.
- When a player's action becomes held, `action_pressed` is sent to every
  entity with the name in `event.action` and the player's number in
  `event.player`; when it stops, `action_released`. They are delivered at
  the start of the next step, before `tick`, in the order the changes
  happened. Check `event.action` in the handler, or recompute
  from `action_value` as the paddle does.
- `action_held(name)` and `action_value(name)` read the state from any
  handler or answer: held by any player, and the largest value.
  `action_held(name, player)` and `action_value(name, player)` read one
  player's.
- A tap, pressed and released between two steps, counts as held for one
  step.
- Naming an action that `game.ron` does not declare is an error at that
  script line. An unknown binding name (`GamepadSouth` instead of
  `PadSouth`) is reported against `game.ron` when the game starts or
  `game.ron` is saved; that binding is ignored and the rest work.
- `inject_input` drives an action from MCP as the process's player would
  (topic `workflow`); `set_action` does it in a game test, for any player.
  A value outside 0 to 1 is refused wherever it is set: in a test at its
  line, and from a client by the server, which skips it.

Binding names:

| Kind | Names |
| --- | --- |
| Keys (W3C `KeyboardEvent.code`) | `KeyA`..`KeyZ`, `Digit0`..`Digit9`, `F1`..`F12`, `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `ShiftLeft`, `ShiftRight`, `ControlLeft`, `ControlRight`, `AltLeft`, `AltRight`, `Minus`, `Equal`, `Comma`, `Period`, `Slash` |
| Mouse buttons | `MouseLeft`, `MouseRight`, `MouseMiddle`, `MouseBack`, `MouseForward` |
| Controller buttons | `PadSouth`, `PadEast`, `PadWest`, `PadNorth`, `PadDPadUp`, `PadDPadDown`, `PadDPadLeft`, `PadDPadRight`, `PadLeftTrigger`, `PadRightTrigger` (the bumpers), `PadLeftTrigger2`, `PadRightTrigger2`, `PadLeftThumb`, `PadRightThumb`, `PadSelect`, `PadStart`, `PadMode` |
| Stick directions | `LeftStickUp`, `LeftStickDown`, `LeftStickLeft`, `LeftStickRight`, `RightStickUp`, `RightStickDown`, `RightStickLeft`, `RightStickRight` |

Controller bindings match every connected controller.
