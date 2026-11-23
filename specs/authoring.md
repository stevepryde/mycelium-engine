# Authoring

How an agent builds a game while it runs.

Three parts. The **dev host** is a long-lived process and the project's one
MCP endpoint. The **control channel** joins the dev host to each running game
process. **Hot reload** applies file changes to those processes.

```text
agent --MCP--> dev host <--control channel-- client | server | standalone
   \                |
    +--edits--> game/ files --watched--> hot reload in every process
```

## Requirements

- **AUTH-1** Project files are the only source of truth for authored content.
  The agent is a coding agent working in the game repository and edits them
  with its own tools; runtime edits to exported variables affect the selected process only. No
  authored state exists only in a running process
  ([D-3](decisions.md), [D-17](decisions.md)).
- **AUTH-2** The dev host is the single MCP endpoint for a project, served
  over HTTP on loopback at a port fixed per project, with no authentication.
  The endpoint must stay up across game process restarts, crashes and
  rebuilds, and several agent sessions may use it at once
  ([D-4](decisions.md), [D-17](decisions.md)).
- **AUTH-3** The dev host starts, stops and restarts game processes in any
  role, several at once, and every tool call can address one of them.
- **AUTH-4** Game processes connect out to the dev host. They never listen
  for control connections, so a browser build can take part.
- **AUTH-5** The dev host and the engine linked into the game must come from
  the same engine revision ([PROJ-2](projects.md)).
- **AUTH-6** A change to anything under `game/` must take effect in every
  running process without a restart, at a tick boundary, keeping world state
  ([ARCH-3](architecture.md)) and reloading only what derives from the change
  ([WORLD-13](world.md)).
- **AUTH-7** A reload that fails (parse error, invalid data) must leave the
  last good version running and report the error with file and line. It must
  never apply half a change.
- **AUTH-8** A script error at run time in an editor build must be reported
  with its source location and must not end the process
  ([WORLD-8](world.md)).
- **AUTH-9** The agent must be able to check its own work with no person
  involved: see the game, read its state, drive it and step it.
- **AUTH-10** The control channel is a trusted local development tool. The
  dev host accepts loopback connections only, and from a browser only its
  own pages ([D-10](decisions.md), [D-43](decisions.md)).
- **AUTH-11** There is no editing interface for people. At most, an in-game
  overlay shows status and errors ([D-8](decisions.md)).
- **AUTH-12** A browser build of the client takes part in authoring as a
  native process does. The dev host builds, serves and opens it as a page,
  the page joins the control channel, and hot reload and every capability
  below work against it. Having no disk, the page gets the files under
  `game/` from the dev host ([D-43](decisions.md)).
- **AUTH-13** A person may watch and play the game the agent is working on.
  The window must keep drawing while the agent steps the game, must show
  when the agent has paused it or taken the controls, and the agent must be
  able to block real input while it drives ([D-31](decisions.md)).
- **AUTH-14** An edit followed at once by a tool call must see the edit.
- **AUTH-15** The guides an agent needs are served by the dev host, so they
  match the pinned engine ([PROJ-11](projects.md)).

## MCP capabilities

Capabilities, not tool names.

| Area | The agent can |
| --- | --- |
| Lifecycle | Start, stop and restart processes; rebuild shells; export |
| Observe | Take a screenshot; query entities, components and scenes; read logs, errors and performance figures; read the recent trace of events, the handlers that ran and what they changed |
| Control | Read and set exported variables; pause, resume and step the simulation; inject input actions; evaluate Nybl against the live world; load a scene or a single prefab |
| Isolate | Snapshot and restore the world; run game tests headless ([WORLD-14](world.md), [WORLD-15](world.md)) |
| Reference | Read the declared components, events, actions and host API of the running game ([WORLD-16](world.md)) |

There are no file tools: the agent has the repository
([D-17](decisions.md)).

## Acceptance

- Starting from the empty template, an agent using only MCP and file edits
  adds a visible, behaving entity to the running game without a restart.
- Two agent sessions attached to one dev host see the same running game.
- A saved script with a syntax error leaves the game running and returns the
  error with file and line.
- Killing a game process does not drop the agent's MCP connection.

## Open questions

- Playing a stretch of the live game under script control in one call.
