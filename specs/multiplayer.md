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
  state.
- **NET-5** The engine replicates the state that definitions mark as
  replicated. Which `sgl-net` delivery class carries what is the engine's
  choice.
- **NET-6** Each behaviour declares whether it needs authority, presentation
  or neither. Standalone runs them all.
- **NET-7** Transports are `sgl-net`'s. A server must accept UDP and WebSocket
  connections in the same session, so native and browser clients play
  together. Tests use the in-memory and simulated transports.
- **NET-8** A client whose game content or engine protocol differs from the
  server's must be refused at connect, with a reason it can show.
- **NET-9** Under the dev host, a server and several clients of one project
  run on one machine, and hot reload reaches all of them
  ([AUTH-6](authoring.md)).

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

- How definitions mark replicated state and behaviour sides.
- Client prediction, interpolation and lag compensation.
- Interest management and player limits.
- TLS. `sgl-net` native WebSocket is plaintext and expects TLS to end at the
  deployment edge.
