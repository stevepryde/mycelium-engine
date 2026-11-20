# mycelium-net

The transports for both ends of a game session, on `sgl-net`. It carries
opaque bytes: no game world, message schema or handshake.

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
