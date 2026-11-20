# mycelium-net

Both ends of a game session, on `sgl-net`: the transports, which carry
opaque bytes, and the sessions over them, which carry a world
(`mycelium_core::wire` messages, `World` replication).

## Server

```rust
let mut server = mycelium_net::listen(port)?; // native only
```

`listen` binds UDP and WebSocket (TCP) on all IPv4 interfaces at the same
port number and returns a `Listener`, one `sgl_net::ServerIo` over both
whose connection ids are unique across them. `port()` reports the port
number; `listen(0)` picks one free for both. The WebSocket listener admits
browsers from any origin. A bind failure names the protocol and port.

## Client

```rust
let mut connection = mycelium_net::connect(address, now_ms)?;
```

`connect` starts a connection and returns a `Connection`
(`Box<dyn sgl_net::ClientIo>`); `poll` then reports `Connected`, `Denied`
or `Disconnected`. An address that cannot be parsed or resolved is an error
that names it.

| Address | Native | Browser |
| --- | --- | --- |
| `host[:port]` | UDP | `ws://host:port/mycelium`, `wss://` on an `https:` page |
| `ws://host[:port][/path]` | WebSocket | WebSocket |
| `wss://host[:port][/path]` | refused: no TLS | WebSocket |

The port of `host[:port]` defaults to 7777 (`DEFAULT_PORT`); IPv6 takes
brackets, `[::1]:7777`. A URL keeps its own port (80 or 443 when it names
none) and gains the path `/mycelium` when it names none. A native client
prefers an IPv4 address for a host name, since servers listen on IPv4.

Native WebSocket completes its handshake inside `connect` (up to 2 s), so a
refused or unreachable server is an `Err` there. UDP and the browser report
the outcome through `poll`.

## Limits

Both ends use `RELIABLE`: `sgl-net`'s lane defaults with a 4 MiB
(`MAX_MESSAGE_BYTES`) reliable message, so a full world snapshot goes as one
message. A lane holding anything unacknowledged admits a message only within
its 256 KiB outbound bound, so a large message waits (`WouldBlock`) until the
lane drains. The server takes at most 24 UDP and 32 WebSocket connections.

Lane 0, which carries the session, holds 8192 messages (`INBOUND_MESSAGES`)
and 8 MiB (`INBOUND_BYTES`) for an end between two of its polls, beside one
message of up to 4 MiB: eight seconds of deltas at 1000 steps a second, over
two minutes of them at 60. At the bound UDP and native WebSocket hold the
sender back. A browser cannot: one that is sent more between two polls is
disconnected (`InboundOverflow`), its player leaves, and it joins again as a
new one. A tab in the background runs about once a second, so the bound is
what keeps it joined. The memory is used only while messages wait.

## Session

Every message goes reliably, in order, on lane 0.

### Server

```rust
let mut session = ServerSession::new(Box::new(listen(port)?), content_hash(&content)?);
loop {
    for event in session.receive(&mut world, now_ms) { /* log it */ }
    world.step();
    for event in session.send(&mut world, now_ms) { /* log it */ }
}
// After a hot reload: session.set_content(content_hash(&content)?);
```

- `receive` polls: a new connection has 5 s to say hello. An accepted hello
  joins a player (`join_player`) and queues `Welcome`; input is given to
  `set_player_action`; a closed connection's player leaves.
- `send` calls `replicate()` once. Each joined connection gets, in order,
  its welcome, a snapshot, then every delta. A snapshot goes when its lane
  has room, made then from `replication_snapshot()` (once per call), so it
  is current and no delta waits behind an unsent one. `Update::Snapshot`
  means every connection needs one.
- What the lane will not take waits in the connection's outbox. Past 240
  deltas (4 s at 60 steps a second), or 4 MiB of them, the outbox is dropped
  and the connection gets a snapshot instead. From a snapshot until the
  outbox has next emptied only the byte bound counts: the deltas that built
  up behind a slow snapshot are sent once it has landed, not counted as
  falling behind and replaced by another snapshot as slow as the first.
- Both return `SessionEvent`s: `Joined`, `Left`, `Refused`, `Violation` and
  `InputSkipped`, each with a reason; `Display` gives a log line. `players()`
  counts joined connections.

What a client may send (NET-4): a hello, then only `Input` and
`RequestSnapshot`. A request is granted at most once a second per
connection; one that comes sooner waits. An input action the world refuses
(one `game.ron` does not declare, or a value outside 0 to 1) is skipped,
with the connection kept, and reported once per connection and action
name, for the first 16 names of a connection. Bytes that could not be an
action's name, longer than 64 bytes or not lower snake case, are not looked
up or kept: all of them are reported once, by their length. Anything else
(bytes that are not a client message, a second hello, anything before the
hello, no hello in 5 s) disconnects the connection and its player leaves;
nothing else in the world changes.

A hello is refused, with `Refused { reason }` and a graceful close, when:

| Differs | Reason says |
| --- | --- |
| `protocol` | the game, or the server, runs an older engine, which to update |
| `content` | the game's files differ from the server's |

or with `join_player`'s reason when no player can join.

### Client

```rust
let mut session = ClientSession::new(address, content_hash(&content)?);
// Each frame:
session.receive(&mut world, now_ms);       // before the world steps
session.input(actions, now_ms);            // (name, held, value) of every declared action
world.step();
// Draw session.status(). After a hot reload: session.set_content(hash).
```

- `receive` connects when due, says hello on `Connected`, calls
  `begin_session` on `Welcome` and applies `Snapshot` and `Delta`. While
  joined and `awaiting_snapshot()`, it sends `RequestSnapshot`: at once
  after `set_content`, and otherwise at most once a second while what
  arrives cannot be applied. It flushes.
- `input` sends what changed since the last call, in order, as one `Input`;
  after a welcome it sends everything held again. Nothing goes before the
  welcome. Changes the lane will not take go with the next call.
- `status()` is `Connecting`, `Joined { player }` or
  `NotConnected { reason }`. A reason is cut to 300 characters: a server
  words its own refusal. On `Denied`, `Disconnected`, `Reconnecting`,
  `Refused`, a server message it cannot read or a `connect` error, the
  session closes the connection, keeps the reason in its status and tries
  again 2 s later, for as long as it lives (D-40). An address that cannot be
  parsed is reported and never tried.
- `ClientSession::with_connector(connect, content)` takes any
  `FnMut(now_ms) -> Result<Connection, String>`: memory or simulated
  transports in tests.
