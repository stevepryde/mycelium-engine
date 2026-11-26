# Decisions

Durable decisions and why. Keep identifiers stable. Supersede a decision with
a new one instead of rewriting it.

- **D-1** One repository per game. The engine is a pinned Cargo dependency
  linked by thin shell binaries; a generic player and a multi-project engine
  instance are rejected.
  *Why:* the game owns its engine version, release builds strip the editor,
  and a Rust escape hatch stays possible, with no project registry to manage.
- **D-2** Editor capability is a Cargo feature that release builds omit.
  *Why:* the shipped game carries no control channel or reload machinery.
- **D-3** Project files are the source of truth. MCP authoring writes files.
  *Why:* the game stays diffable in Git, any coding agent can work on it, and
  there is one owner for every authored fact.
- **D-4** A dev host process is the single MCP endpoint. Game processes
  connect out to it.
  *Why:* an in-process endpoint dies on restart, needs one per process and
  cannot exist in a browser build.
- **D-5** 2D first, on `sgl-2d`. 3D follows.
  *Why:* the risk is the authoring loop, not rendering; 2D reaches that proof
  sooner and its screenshots are easier for an agent to judge.
- **D-6** One simulation with three roles (standalone, server, client), and
  engine-owned replication.
  *Why:* a solo game and a multiplayer game share one script model, and an
  internal server later needs no redesign.
- **D-7** Rust in a game is an escape hatch, not a normal authoring path.
  *Why:* Rust cannot hot reload; games stay Nybl and data unless they hit a
  wall.
- **D-8** The agent is the only editor. No editing interface for people.
  *Why:* the engine is AI-first; a human editor is a second product.
- **D-9** Mycelium Substrate contributes ideas only (definitions as data,
  sandboxed Nybl behaviour, events between small pieces). No dependency.
  *Why:* its governance and versioning model serves apps, not a game loop.
- **D-10** Built for the owner's games; source public as is, with no support
  or stability promise. The control channel is a trusted local tool.
  *Why:* same footing as SGL; hardening and onboarding are not goals yet.
- **D-11** Persistent state is engine-owned; script instances are disposable.
  *Why:* hot reload, replication and saving all need state the engine can
  see and keep while code is replaced.
- **D-12** A client-hosted internal server is deferred as an experiment.
  *Why:* it adds complexity before the dedicated server is proven.
- **D-13** Author on native first. The browser is a release target before it
  is an authoring target.
  *Why:* native gives the fastest loop; D-4 keeps browser authoring open.
- **D-14** Audio is added to SGL, not built in the engine.
  *Why:* it is reusable by any SGL game.
- **D-15** Authored data is RON.
  *Why:* SGL games already use it, and it has comments, enums and typed
  structs. No strong reason for JSON was found; MCP results are JSON anyway.
- **D-16** A release ships the executable with the game bundle beside it, in
  one bundle format for native, server and browser. Embedding is not needed.
  *Why:* the browser build needs a separate bundle regardless.
- **D-17** The agent is a coding agent in the game repository (Codex, T3
  Code), on the same machine. MCP is HTTP on loopback with no authentication
  and has no file tools. Narrows D-3.
  *Why:* the only users; a second file path and OAuth would serve no one.
- **D-18** Scripts run on the Nybl tree-walker first; the bytecode VM is
  adopted only on a measurement of engine workloads.
  *Why:* on Nybl's embedding benchmark the walker is about 20% faster than the
  VM for host-call-heavy entity callbacks, the engine's workload. The VM wins
  only on compute-heavy scripts. Rechecked 2026-11-19 on Nybl 0.5.0: same
  direction.
- **D-19** The world is entities with data components, an optional parent
  hierarchy, event-driven Nybl behaviours that never call each other, and
  prefabs, with one script instance per behaviour.
  *Why:* each script reloads and tests alone, and state stays visible to the
  engine (D-11). Engine systems carry per-frame work because each script call
  costs about a microsecond.
- **D-20** The crate games depend on is `mycelium-engine`. The command is
  `myce`.
  *Why:* Mycelium Substrate already has a crate called `mycelium`.
- **D-21** Behaviours share code through stateless Nybl modules, with reload
  following the import graph, and get values from each other through asks:
  declared, read-only questions with an answer. Replaces "never call each
  other" in D-19.
  *Why:* modules remove duplication; asks give a return value while a
  behaviour still depends only on declarations, so reload stays per script.
- **D-22** Game content is grouped by feature. A file's kind comes from its
  name.
  *Why:* everything about one thing sits together for the agent.
- **D-23** SGL audio follows milestone 1.
  *Why:* Pong and Breakout prove the loop without sound.
- **D-24** Asks stay read-only and have one answerer per entity. A change
  goes through an event after the ask, and the race between the two is
  accepted. There is no collecting ask: an ask may return a list, and a
  behaviour gathers from several entities by asking each.
  *Why:* races are normal in an event-driven game, and a second kind of ask
  would only save a loop.
- **D-25** Loops are bounded, not forbidden. Event chain length and events
  per step are capped in every build, editor builds report cycles in the
  wiring, and an ask that re-enters a running script is refused. A handler
  may send the event it is handling.
  *Why:* a loop in a shipped game must not hang it. Forbidding a handler from
  sending its own event was considered and dropped: propagation (a chain
  reaction, passing an event to children) is legitimate, and the ban only
  pushes the same loop through a second event where it is harder to see.
- **D-26** Wiring is read from the script, with literal event and ask names,
  not declared beside it.
  *Why:* a separate declaration can drift from the code.
- **D-27** A handler is `on_<event>(me, event)` and returns `me`, which holds
  the components the behaviour declares. A behaviour has no top-level state.
  An addressed event reaches that entity only. Reads of other entities see
  the world as of the last handler that returned.
  *Why:* own-component access then crosses the host boundary once per call,
  and a failed handler has nothing to roll back.
- **D-28** The engine reads RON with its own reader.
  *Why:* validation reports need the line of every value, which the `ron`
  crate does not keep.
- **D-29** Reload keeps played state. A component that changes shape keeps
  each value whose field remains and still fits; an edited prefab moves a
  field to its new authored value only where the entity still holds the old
  one, and adds or removes what the prefab gained or lost. The loaded scene
  is patched, never reset.
  *Why:* an agent editing a paddle's size should see it change without
  losing the score.
- **D-30** Development builds optimise the engine and every other
  dependency.
  *Why:* measured about 4.5 times faster per step for about 25 s more on a
  first build.
- **D-31** The window the agent works on is the one a person watches. A
  status line says when the agent has paused, is stepping, or has the
  controls, and it never appears in screenshots.
  *Why:* a paused game is otherwise indistinguishable from a hung one, and
  real key presses mixed with the agent's input.
- **D-32** `canvas`, `tick_rate`, `start_scene` and `root` apply at start;
  every other setting applies on reload.
  *Why:* the window and step rate cannot change under a running loop.
- **D-33** The bundle is one packed file, `game.bundle`, without test files.
  *Why:* a browser fetches it in one request, and a directory would need a
  listing file anyway.
- **D-34** A game's manifest holds no release settings. The exporter passes
  each target's own: native strips symbols; the browser build uses LTO at
  size optimisation.
  *Why:* Cargo profiles are not per target, and stripping breaks the browser
  build. Size optimisation cut the wasm from 2.5 MB to 1.85 MB with no
  measurable cost per frame on Breakout.
- **D-35** A key pressed and released between two steps counts as held for
  one step.
  *Why:* the world only sees held state at each step, so a quick tap was
  lost.
- **D-36** A behaviour states its side at the top of its script with
  `side("authority")`, `side("presentation")` or `side("any")`. One that
  states nothing needs authority.
  *Why:* the side is read from the script like the rest of its wiring
  (D-26), and unmarked game logic then runs only where the world is
  authoritative, so a forgotten mark cannot make a client fight the server.
- **D-37** A component is replicated when its declaration says
  `replicated: true`. The engine's `transform` and drawing components are
  replicated; its movement, collision and timer components are not. Every
  entity's existence, parent and behaviours replicate.
  *Why:* a client then draws an unmarked game correctly, and a game marks
  only what its own presentation reads.
- **D-38** Input belongs to a player: the local one in standalone (player 1)
  and one per connection on a server, numbered from 1 with the lowest free
  number. `action_pressed` and `action_released` carry the player,
  `action_held` and `action_value` take an optional player and mean any
  player without one, and `player_joined` and `player_left` are engine
  events. After its hello a client sends only its input actions and a
  request for a fresh snapshot.
  On a server the players are the session's: restoring a snapshot keeps who
  is connected and what they hold, and refuses a snapshot taken with other
  players.
  *Why:* the same script serves one keyboard and several connections, and a
  client has no message that could carry state.
- **D-39** The server sends a joining client a full snapshot of replicated
  state and then one delta per step, reliably and in order. A snapshot
  describes its own layout, a client applies only what fits the definitions
  it has loaded, and the server sends a new snapshot when its layout
  changes, when a client falls behind and when a client that could not apply
  what it was sent asks for one. A client draws the server's state as it arrives,
  without prediction.
  *Why:* ordered deltas need no acknowledgement bookkeeping, and a
  self-describing snapshot keeps a server and client that hot reload at
  different moments from misreading each other.
- **D-40** A client's hello carries the engine's wire protocol version and a
  hash of the content a bundle ships. The server answers a mismatch with the
  reason and closes. A client that is not connected shows why and tries
  again.
  *Why:* the reason reaches the player, and under the dev host a client that
  reloaded a moment before the server joins on the next attempt.
- **D-41** The client shell runs as a client when given `--connect
  <host[:port]>` (in a browser, `?connect=` in the page address) and
  standalone otherwise. The server shell listens for UDP and WebSocket on
  one port number, `--port <n>`, 7777 by default. Addresses are not content.
  *Why:* one client build plays alone or joins a server, and `game/` stays
  free of deployment facts.
- **D-42** `mycelium-engine` has no default features. A shell names its
  role's feature, `client` or `server`, and forwards `editor`.
  *Why:* the server build must not compile wgpu or winit, and Cargo ignores
  `default-features = false` on a member unless the workspace also sets it.
- **D-43** A browser page is a game process. The dev host builds a role
  marked `browser: true` for the browser with the editor feature, serves it
  on a loopback listener of its own and opens it in the person's browser.
  The page's address carries what a native process reads from its
  environment, and the page gets the game's files on the control channel,
  ahead of each change notice. It lives while its channel does: the host
  stops it by closing the channel and restarts it by telling it to load
  itself again. The control channel refuses a page from any other origin.
  Follows D-13.
  *Why:* a page cannot read the project or be spawned and killed. Files on
  the one ordered channel keep an edit ahead of the tool call that follows
  it, where a fetch could arrive behind it. A WebSocket on loopback is open
  to every site a browser visits unless its origin is checked.
- **D-44** Skeletal animation is data. A model's clips play through
  replicated `animation3d` children: the engine advances their time and
  weight where the world has authority, and the client samples, layers and
  masks them with SGL each frame. Bones place entities (`bone3d`) and take
  turns (`bone_rotation3d`) only in presentation. The simulation never
  evaluates a pose. A model loads as SGL loads it: skins, morph targets,
  clips, GPU instancing and lights.
  *Why:* SGL leaves transitions, masks and layer order to the game, and a
  server build compiles no SGL3D. Gameplay that needs a hand or blade uses
  its own data, as a sampled hit window does. `ModelRig` poses an entity
  without a GPU for tests and checks.
