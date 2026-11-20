//! Both ends of a game session, on `sgl-net`: [`listen`] for UDP and
//! WebSocket on one port number as one [`sgl_net::ServerIo`], [`connect`] by
//! address as a [`Connection`], and the sessions over them that carry a
//! world: [`ServerSession`] beside an authoritative world, [`ClientSession`]
//! beside a client world.

use std::net::Ipv6Addr;

use sgl_net::ClientIo;
use sgl_net::websocket::WebSocketIdentity;
use sgl_net::{LaneConfig, RELIABLE_LANES, ReliableConfig};

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{Listener, connect, listen};

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
pub use browser::connect;

mod client;
mod server;
pub use client::{ClientSession, ClientStatus};
pub use server::{ServerSession, SessionEvent};

/// Port number a server listens on, and a client connects to when its
/// address names none.
pub const DEFAULT_PORT: u16 = 7777;

/// Largest reliable message, so a full world snapshot travels as one.
pub const MAX_MESSAGE_BYTES: usize = 4 << 20;

/// Messages the session's lane holds for an end between two of its polls:
/// eight seconds of deltas at 1000 steps a second, the highest `tick_rate`,
/// and over two minutes of them at 60.
pub const INBOUND_MESSAGES: usize = 8_192;

/// Bytes of messages the session's lane holds between two polls, beside one
/// message of up to [`MAX_MESSAGE_BYTES`].
pub const INBOUND_BYTES: usize = 8 << 20;

/// Lane settings both ends use: `sgl-net`'s defaults with a
/// [`MAX_MESSAGE_BYTES`] cap, and on lane 0, which carries the session,
/// room for [`INBOUND_MESSAGES`] and [`INBOUND_BYTES`] between two polls.
///
/// A browser cannot slow its sender, and a tab in the background runs about
/// once a second: a server that sends more than the lane holds meanwhile
/// disconnects it. The other transports hold the sender back at the bound
/// instead. Nothing is allocated until messages wait.
pub const RELIABLE: ReliableConfig = ReliableConfig {
    max_message_bytes: MAX_MESSAGE_BYTES,
    lanes: {
        let mut lanes = [LaneConfig::DEFAULT; RELIABLE_LANES];
        lanes[0].inbound_messages = INBOUND_MESSAGES;
        lanes[0].inbound_bytes = INBOUND_BYTES;
        lanes
    },
};

/// A client asks for a snapshot, and a server grants one, at most this
/// often.
const SNAPSHOT_REQUEST_INTERVAL_MS: u64 = 1_000;

/// UDP datagram and WebSocket envelope magic. It stays the same across
/// engine versions: the engine checks its version in the session's hello.
const MAGIC: [u8; 3] = *b"MYC";
/// HTTP path the WebSocket listener accepts.
const WEBSOCKET_PATH: &str = "/mycelium";
/// WebSocket subprotocol both ends name.
const WEBSOCKET_SUBPROTOCOL: &str = "mycelium";

fn websocket_identity() -> WebSocketIdentity {
    WebSocketIdentity::new(MAGIC, WEBSOCKET_PATH, WEBSOCKET_SUBPROTOCOL)
}

/// A client's end of a session. `connect` only starts it: `poll` reports
/// whether it connected, was denied or failed.
pub type Connection = Box<dyn ClientIo>;

/// What a client address names, before any lookup.
#[derive(Debug, PartialEq, Eq)]
enum Address {
    /// `host[:port]`, the port defaulting to [`DEFAULT_PORT`].
    Host { host: String, port: u16 },
    /// A `ws://` or `wss://` URL, with [`WEBSOCKET_PATH`] when it named no
    /// path.
    Url { secure: bool, url: String },
}

fn parse_address(address: &str) -> Result<Address, String> {
    let invalid = |why: &str| format!("invalid address {address:?}: {why}");
    if let Some((scheme, rest)) = address.split_once("://") {
        let secure = match scheme.to_ascii_lowercase().as_str() {
            "ws" => false,
            "wss" => true,
            _ => return Err(invalid("the scheme must be ws:// or wss://")),
        };
        let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
        if authority.is_empty() {
            return Err(invalid("it names no host"));
        }
        let (path, suffix) = tail.split_at(tail.find(['?', '#']).unwrap_or(tail.len()));
        let path = if path.is_empty() || path == "/" {
            WEBSOCKET_PATH
        } else {
            path
        };
        let scheme = if secure { "wss" } else { "ws" };
        return Ok(Address::Url {
            secure,
            url: format!("{scheme}://{authority}{path}{suffix}"),
        });
    }

    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| invalid("an IPv6 address needs its closing ]"))?;
        let port = match after {
            "" => None,
            _ => Some(
                after
                    .strip_prefix(':')
                    .ok_or_else(|| invalid("expected :port after ]"))?,
            ),
        };
        (host, port)
    } else if address.matches(':').count() > 1 {
        // A bare IPv6 address; it takes a port only in brackets.
        (address, None)
    } else {
        match address.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        }
    };
    if host.is_empty()
        || host.contains(|c: char| c.is_whitespace() || "/?#@[]".contains(c))
        || (host.contains(':') && host.parse::<Ipv6Addr>().is_err())
    {
        return Err(invalid("it is not a host name or IP address"));
    }
    let port = match port {
        None => DEFAULT_PORT,
        Some(port) => port
            .parse::<u16>()
            .ok()
            .filter(|&port| port != 0)
            .ok_or_else(|| invalid("the port must be a number from 1 to 65535"))?,
    };
    Ok(Address::Host {
        host: host.to_owned(),
        port,
    })
}

/// The WebSocket URL a browser uses for `host:port`.
#[cfg(any(target_arch = "wasm32", test))]
fn host_url(host: &str, port: u16, secure: bool) -> String {
    let scheme = if secure { "wss" } else { "ws" };
    if host.contains(':') {
        format!("{scheme}://[{host}]:{port}{WEBSOCKET_PATH}")
    } else {
        format!("{scheme}://{host}:{port}{WEBSOCKET_PATH}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(host: &str, port: u16) -> Result<Address, String> {
        Ok(Address::Host {
            host: host.to_owned(),
            port,
        })
    }

    fn url(secure: bool, url: &str) -> Result<Address, String> {
        Ok(Address::Url {
            secure,
            url: url.to_owned(),
        })
    }

    #[test]
    fn a_host_takes_the_default_port_unless_it_names_one() {
        assert_eq!(parse_address("example.com"), host("example.com", 7777));
        assert_eq!(parse_address("example.com:9000"), host("example.com", 9000));
        assert_eq!(parse_address("10.0.0.2:1"), host("10.0.0.2", 1));
        assert_eq!(parse_address("[::1]:9000"), host("::1", 9000));
        assert_eq!(parse_address("[::1]"), host("::1", 7777));
        assert_eq!(parse_address("::1"), host("::1", 7777));
    }

    #[test]
    fn a_websocket_url_keeps_its_port_and_path_and_gains_the_path_it_lacks() {
        assert_eq!(
            parse_address("ws://127.0.0.1:9000"),
            url(false, "ws://127.0.0.1:9000/mycelium")
        );
        assert_eq!(
            parse_address("WSS://game.example.com/"),
            url(true, "wss://game.example.com/mycelium")
        );
        assert_eq!(
            parse_address("wss://game.example.com/play?room=2"),
            url(true, "wss://game.example.com/play?room=2")
        );
        assert_eq!(
            parse_address("ws://[::1]:9000?room=2"),
            url(false, "ws://[::1]:9000/mycelium?room=2")
        );
    }

    #[test]
    fn a_malformed_address_is_an_error_that_names_it() {
        for bad in [
            "",
            "example.com:",
            "example.com:0",
            "example.com:65536",
            "example.com:port",
            "two words",
            "user@example.com",
            "[::1",
            "[::1]9000",
            "1:2:3",
            "http://example.com",
            "ws://",
            "ws:///path",
        ] {
            let error = parse_address(bad).expect_err(bad);
            assert!(error.contains(&format!("{bad:?}")), "{error}");
        }
    }

    #[test]
    fn a_browser_reaches_a_host_on_the_shared_path_with_the_page_security() {
        assert_eq!(
            host_url("example.com", 7777, false),
            "ws://example.com:7777/mycelium"
        );
        assert_eq!(host_url("::1", 9000, true), "wss://[::1]:9000/mycelium");
    }
}
