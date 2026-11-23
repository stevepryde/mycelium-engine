# World model

Entities carry data. Behaviours react to events and can export shared
variables to the world. The engine’s systems do the per-frame work in Rust
and scripts make the decisions ([D-19](decisions.md)).

The exact file names and formats, handler signature, script host API and step
order are in the [core reference](../crates/mycelium-core/README.md).

| Concept | What it is |
| --- | --- |
| Entity | An id, a set of components and an optional parent. |
| Component | A named, typed record of entity state declared in RON. |
| Behaviour | One Nybl script that handles events for the entities it is attached to. |
| Exported variable | A named, typed value owned by the world and shared by the entities running one behaviour. |
| Event | A named, typed payload declared in RON, sent by the engine or a script. Says something happened; returns nothing. |
| Ask | A named, typed question declared in RON, put to one entity. Returns an answer; changes nothing. |
| Module | A Nybl file of shared functions that behaviours import. Holds no state. |
| Prefab | A RON file describing an entity: components, behaviours, children. A scene is a prefab. |

## Requirements

- **WORLD-1** Persistent game state lives in components and exported behaviour variables
  ([ARCH-3](architecture.md)). Components are declared in RON with field types
  and defaults. Behaviours declare their exports with types and defaults. The
  engine validates writes, preserves compatible exports on reload and exposes
  their live values through MCP in the selected process.
- **WORLD-2** An entity may have a parent. A child's transform is relative to
  its parent, and a child is removed with it. A world with no hierarchy is
  valid.
- **WORLD-3** A prefab may nest other prefabs and override their values. A
  scene is a prefab loaded as the play space; there is one format. World-level
  state sits on a root entity that outlives scene changes.
- **WORLD-4** One behaviour is one Nybl file. It declares the events it
  handles and the components it needs, and prefabs attach it to entities. One
  script instance serves every entity the behaviour is attached to.
- **WORLD-5** Behaviours share code through modules. A behaviour never
  imports another behaviour or reaches its script instance; behaviours reach
  each other only through component data, events and asks
  ([D-21](decisions.md)).
  *Why:* a behaviour depends on declarations, not on other scripts, so it
  reloads and tests alone.
- **WORLD-6** A handler receives its entity's declared components and the
  event payload. Its changes to them are applied when it returns normally.
- **WORLD-7** Every other effect (spawn, remove, send an event, change another
  entity) is a request the engine applies after the handler returns, at fixed
  points in the step.
- **WORLD-8** A handler that fails must leave no partial change. The failure
  is reported once per source location until that script changes, and the
  rest of the game continues ([AUTH-8](authoring.md)).
- **WORLD-9** An event is addressed to one entity or broadcast. Delivery is
  queued, never re-entrant, and in a deterministic order. The engine sends
  events for input actions, collisions, timers, entity lifecycle, scene
  changes and connections.
- **WORLD-10** The step order is fixed and documented. The same inputs and
  seed produce the same world. Time and randomness come only from the engine.
- **WORLD-11** Engine systems in Rust carry the per-frame load: transforms,
  drawing, cameras, movement, collision, timers, animation and input mapping.
  A behaviour should rarely need a handler that runs every tick.
  *Why:* each script call costs a few microseconds
  ([D-18](decisions.md)).
- **WORLD-12** Scripts read input as named actions bound in RON, never raw
  keys or buttons.
- **WORLD-13** A change reloads only what derives from it: one behaviour for
  its script, the importing behaviours for a shared module, the instances of
  a prefab or component for its definition.
- **WORLD-14** The whole world must serialise at a tick boundary and restore
  from that snapshot.
- **WORLD-15** A world must run headless, and a behaviour or prefab must be
  usable in a world that holds nothing else, so game tests can build a small
  world, feed it events and input, step it and compare component values.
- **WORLD-16** Definitions may carry a description. The declared components,
  events, asks, actions and host API of a running game must be queryable.
- **WORLD-17** An ask is declared in RON with typed parameters, an answer
  type and a default answer. A behaviour puts it to one entity and receives
  the answer inside the same handler call. At most one behaviour on an entity
  answers a given ask; with none, the default is returned.
- **WORLD-18** Answering an ask must not change the world: no component
  writes and no effects. A behaviour that needs a change asks, then sends an
  event; the gap between the two is accepted ([D-24](decisions.md)).
  *Why:* asks can then nest and run in any order without disturbing
  WORLD-6 to WORLD-8.
- **WORLD-19** What a file is comes from its name, not its folder. The
  template groups a game by feature ([D-22](decisions.md)).
- **WORLD-20** The engine reads each behaviour's wiring from its script and
  the modules it imports: the events it handles and sends, and the asks it
  answers and puts. Event and ask names in a script must be literal; a
  computed name fails to load. This wiring is part of what WORLD-16 makes
  queryable.
- **WORLD-21** Loops are bounded in every build ([D-25](decisions.md)). The
  chain of events caused by one event within a step may be at most 64 long,
  and a step delivers at most 10,000 events; a game may change either in
  `game.ron`. An event past a bound is dropped and reported with its chain.
  Editor builds also report each cycle in the wiring when a change
  introduces it, with its path. A handler may send the event it is handling.
- **WORLD-22** An ask that would re-enter a script instance already running
  is refused: it is reported and the default answer returned. Two behaviours
  on one entity answering the same ask is an error. An ask with several
  values returns a list; to gather answers from several entities, a
  behaviour asks each ([D-24](decisions.md)).

## Acceptance

- Editing one behaviour script in a running game reloads that script only,
  and entities keep their component values.
- Editing a module reloads exactly the behaviours that import it.
- Editing the script that answers an ask does not reload the scripts that
  put it.
- Two behaviours that answer each other's events without end stop at the
  chain bound in the step they started; the game keeps running and the report
  names the cycle.
- A handler that sends two events for each one it receives stops at the
  per-step bound.
- In an editor build, saving a script that closes a cycle in the wiring
  reports the cycle before any event is sent.
- A handler that raises an error half way through leaves its entity's
  components as they were before the call.
- Two runs of one scene with the same seed and recorded input end in
  identical snapshots.

## Open questions

- A batch form of handler for behaviours attached to many entities.
