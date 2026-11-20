//! Native sockets: the server's listener and a client over UDP or `ws://`.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};

use sgl_net::udp::{EndpointConfig, UdpClient, UdpServer};
use sgl_net::websocket::{
    NativeWebSocketClient, NativeWebSocketClientConfig, NativeWebSocketServer,
    NativeWebSocketServerConfig, OriginPolicy,
};
use sgl_net::{
    ConnectionId, Delivery, Lane, ReliableCapacity, SendError, ServerEvent, ServerIo, ServerIoMux,
};

use crate::{Address, Connection, MAGIC, RELIABLE, parse_address, websocket_identity};

/// Origin a native WebSocket client sends. It is not a page, but the
/// handshake must carry one; the listener admits any.
const NATIVE_ORIGIN: &str = "http://localhost";

/// Times `listen(0)` tries another free UDP port number whose TCP twin is
/// taken.
const FREE_PORT_TRIES: usize = 16;

fn udp_config() -> EndpointConfig {
    EndpointConfig {
        reliable: RELIABLE,
        ..EndpointConfig::new(MAGIC)
    }
}

/// A server's UDP and WebSocket listeners on one port number, as one
/// [`ServerIo`] whose connection ids are unique across both.
#[derive(Debug)]
pub struct Listener {
    io: ServerIoMux,
    port: u16,
}

impl Listener {
    /// The port number both listeners are on.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }
}

/// Listens for UDP and WebSocket (TCP) on all IPv4 interfaces at `port`.
/// Port 0 picks a port number free for both. The WebSocket listener accepts
/// browsers from any origin.
pub fn listen(port: u16) -> io::Result<Listener> {
    let tries = if port == 0 { FREE_PORT_TRIES } else { 1 };
    let mut taken = None;
    for _ in 0..tries {
        // The caller-thread server: a caller that polls at up to 1000 Hz
        // already turns more often than the threaded server's worker
        // (2 ms), which would add a thread, a queue hop and a clock.
        let udp = UdpServer::bind(any_ipv4(port), udp_config())
            .map_err(|error| bind_error("UDP", port, &error))?;
        let port = udp.local_addr()?.port();
        let mut config = NativeWebSocketServerConfig::new(any_ipv4(port), websocket_identity())
            .with_origin_policy(OriginPolicy::allow_any());
        config.reliable = RELIABLE;
        match NativeWebSocketServer::bind(config) {
            Ok(websocket) => {
                let mut io = ServerIoMux::new();
                io.push(udp);
                io.push(websocket);
                return Ok(Listener { io, port });
            }
            Err(error) if tries > 1 && error.kind() == io::ErrorKind::AddrInUse => {
                taken = Some(error);
            }
            Err(error) => return Err(bind_error("WebSocket (TCP)", port, &error)),
        }
    }
    let error = taken.expect("every try found the TCP port taken");
    Err(io::Error::new(
        error.kind(),
        format!(
            "cannot listen for WebSocket (TCP) on a free UDP port number: \
             {FREE_PORT_TRIES} were taken for TCP; last: {error}"
        ),
    ))
}

fn any_ipv4(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))
}

fn bind_error(protocol: &str, port: u16, error: &io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("cannot listen for {protocol} on port {port}: {error}"),
    )
}

impl ServerIo for Listener {
    fn poll(&mut self, now_ms: u64) -> Vec<ServerEvent> {
        self.io.poll(now_ms)
    }

    fn send(
        &mut self,
        conn: ConnectionId,
        delivery: Delivery,
        payload: &[u8],
    ) -> Result<(), SendError> {
        self.io.send(conn, delivery, payload)
    }

    fn capacity(&self, conn: ConnectionId, lane: Lane) -> ReliableCapacity {
        self.io.capacity(conn, lane)
    }

    fn flush(&mut self, now_ms: u64) {
        self.io.flush(now_ms);
    }

    fn disconnect(&mut self, conn: ConnectionId, now_ms: u64) {
        self.io.disconnect(conn, now_ms);
    }

    fn stop_admission(&mut self) {
        self.io.stop_admission();
    }
}

/// Starts connecting to `address` at `now_ms`, the caller's clock.
///
/// `host[:port]` (port [`DEFAULT_PORT`](crate::DEFAULT_PORT) when omitted)
/// connects over UDP, after looking the host up. `ws://host[:port][/path]`
/// connects over WebSocket, completing its handshake before returning.
/// `wss://` is refused: the native client has no TLS.
pub fn connect(address: &str, now_ms: u64) -> Result<Connection, String> {
    match parse_address(address)? {
        Address::Host { host, port } => {
            let resolved: Vec<SocketAddr> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|error| format!("cannot resolve {address}: {error}"))?
                .collect();
            // A server listens on IPv4, so prefer an IPv4 address.
            let server = resolved
                .iter()
                .find(|resolved| resolved.is_ipv4())
                .or_else(|| resolved.first())
                .copied()
                .ok_or_else(|| format!("cannot resolve {address}: no addresses"))?;
            let client = UdpClient::connect(server, udp_config(), now_ms)
                .map_err(|error| format!("cannot connect to {address}: {error}"))?;
            Ok(Box::new(client))
        }
        Address::Url { secure: true, .. } => Err(format!(
            "cannot connect to {address}: TLS (wss://) is not supported by the native client; use ws://"
        )),
        Address::Url { url, .. } => {
            let mut config =
                NativeWebSocketClientConfig::new(url, NATIVE_ORIGIN, websocket_identity());
            config.reliable = RELIABLE;
            let client = NativeWebSocketClient::connect(config)
                .map_err(|error| format!("cannot connect to {address}: {error}"))?;
            Ok(Box::new(client))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_native_client_refuses_tls_and_names_the_address() {
        let error = connect("wss://127.0.0.1:9000", 0)
            .err()
            .expect("wss refused");
        assert!(error.contains("wss://127.0.0.1:9000"), "{error}");
        assert!(error.contains("TLS"), "{error}");
    }

    #[test]
    fn an_unresolvable_host_is_an_error_that_names_it() {
        // RFC 6761 reserves `.invalid`: it never resolves.
        let error = connect("nowhere.invalid:9000", 0)
            .err()
            .expect("unresolvable");
        assert!(error.contains("nowhere.invalid:9000"), "{error}");
    }

    #[test]
    fn a_taken_port_names_the_port_and_protocol() {
        let first = listen(0).expect("listen on a free port");
        let error = listen(first.port()).expect_err("port already taken");
        let message = error.to_string();
        assert!(message.contains(&first.port().to_string()), "{message}");
        assert!(message.contains("UDP"), "{message}");
    }
}
