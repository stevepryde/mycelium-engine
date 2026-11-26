# Multiplayer

One simulation, three roles. Game logic is written once against an
authoritative world, and the role a process runs in decides which parts of it
that process performs ([D-6](decisions.md)).

| Role | Authority | Presentation | Networking |
| --- | --- | --- | --- |
| Standalone | yes | yes | none |
| Server | yes | no | listens |
| Client | no | yes | connects |

## Requirements

- **NET-1** Scripts are written against the world. They never name a
  transport, and the game never writes a wire protocol.
- **NET-2** Every process runs in exactly one role from the table above. A
  solo game runs standalone and touches no networking.
- **NET-3** The server is a separate headless process and executable. The
  server role must run with no GPU and no window.
- **NET-4** The server is authoritative. Clients send input and intent, never
  state: after its hello a client sends only its input actions and a
  request for a fresh snapshot ([D-38](decisions.md)), and a client that
  sends anything else is disconnected with the world unchanged. An input
  action the server does not declare, or a value outside what an input
  device can give, is skipped.
- **NET-5** The engine replicates the state that definitions mark as
  replicated: a component declared `replicated: true`, the engine's
  `transform` and drawing components, and every entity's existence, parent
  and behaviours ([D-37](decisions.md)). Which `sgl-net` delivery class
  carries what is the engine's choice ([D-39](decisions.md)).
- **NET-6** Each behaviour declares whether it needs authority, presentation
  or neither, with `side(..)` in its script; one that declares nothing needs
  authority ([D-36](decisions.md)). Standalone runs them all, a server runs
  all but presentation, and a client runs presentation and those that need
  neither.
- **NET-7** Transports are `sgl-net`'s. A server must accept UDP and WebSocket
  connections in the same session, so native and browser clients play
  together. Tests use the in-memory and simulated transports.
- **NET-8** A client whose game content or engine protocol differs from the
  server's must be refused at connect, with a reason it can show
  ([D-40](decisions.md)).
- **NET-9** Under the dev host, a server and several clients of one project
  run on one machine, and hot reload reaches all of them
  ([AUTH-6](authoring.md)).
- **NET-10** Input belongs to a player: the local one in standalone and one
  per connection on a server. Scripts read a player's actions and hear
  players join and leave ([D-38](decisions.md)).
- **NET-11** On a client the world is a copy of the server's replicated
  state. Only a behaviour that needs authority may change replicated
  components, spawn, remove or change scene. One that does not is refused
  and reported in every role, standalone included, so a game test catches
  what a client would refuse.
- **NET-12** How a process is told its role, address and port is outside
  `game/` ([D-41](decisions.md)).

## Acceptance

- A game written for standalone becomes multiplayer by marking replicated
  state and behaviour sides, without rewriting its logic.
- A native client over UDP and a browser client over WebSocket share one
  session.
- The exported server starts on a machine with no GPU.

## Not yet

- A client that starts an internal server. Under this model it is standalone
  that also listens ([D-12](decisions.md)).
- Rooms, matchmaking, accounts and server-side persistence.

## Open questions

- Intent beyond input actions: events a client may send to the server.
- Events the server replicates to clients, and entities that exist only on
  a client. Until then a behaviour on a client can change nothing that is
  drawn: every drawing component is replicated ([NET-11](#requirements)).
- A view of the world that differs per client, such as a camera that follows
  the local player.
- Client prediction and lag compensation. A client draws the server's state
  as it arrives, blended over one step. SGL's networked mover shows how to send
  `sgl-physics` mover state over `sgl-net` and replay pending client input
  with `sgl-core::prediction`. See the [networked mover example](https://github.com/stevepryde/sgl/blob/v0.12.0/examples/sgl-physics/examples/net_mover.rs).
- Limits to lift before a public server: replicated state must fit one
  4 MiB message, a few hostile UDP peers can exhaust the shared inbound
  budget, and a native client looks up its server's name on the frame
  thread.
- Interest management and player limits.
- TLS. `sgl-net` native WebSocket is plaintext and expects TLS to end at the
  deployment edge.
