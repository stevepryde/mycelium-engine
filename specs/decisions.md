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
