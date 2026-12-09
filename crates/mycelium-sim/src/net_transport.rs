//! Shared `sgl-net` transport constructors for in-memory, simulated UDP, native UDP,
//! native WebSocket, `ServerIoMux`, and browser WASM WebSocket (`NET-2`, `ARCH-10`).

use std::net::SocketAddr;

use sgl_net::udp::simulated::{SimulatedConfig, SimulatedNetwork, SimulatedTransport};
use sgl_net::udp::{ClientEndpoint, EndpointConfig, ServerEndpoint};
use sgl_net::websocket::{GAME_PATH, WebSocketIdentity};
use sgl_net::{
    DEFAULT_LANE_INBOUND_MESSAGES, DEFAULT_LANE_OUTBOUND_MESSAGES, MemoryClientIo, MemoryServerIo,
    RELIABLE_LANES, memory_duplex_with,
};

use crate::net_wire::mycelium_reliable_config;

/// Three-byte datagram magic for Mycelium UDP sessions.
pub const MYCELIUM_UDP_MAGIC: [u8; 3] = *b"MYU";
/// Three-byte WebSocket envelope magic for Mycelium WebSocket sessions.
pub const MYCELIUM_WS_MAGIC: [u8; 3] = *b"MYC";
/// RFC 6455 WebSocket subprotocol token for Mycelium sessions.
pub const MYCELIUM_WS_SUBPROTOCOL: &str = "mycelium-v1";

/// Default [`WebSocketIdentity`] shared by native and browser WebSocket peers.
#[must_use]
pub fn mycelium_ws_identity() -> WebSocketIdentity {
    WebSocketIdentity::new(MYCELIUM_WS_MAGIC, GAME_PATH, MYCELIUM_WS_SUBPROTOCOL)
}

/// Construct an in-process deterministic memory transport pair with Mycelium's 4-lane DRR config.
#[must_use]
pub fn memory_pair() -> (MemoryClientIo, MemoryServerIo) {
    memory_duplex_with(&mycelium_reliable_config())
        .expect("mycelium reliable config must satisfy sgl-net bounds")
}

/// Build an `sgl_net::udp::EndpointConfig` configured for Mycelium's 4-lane DRR weights and
/// up to `max_peers` concurrent peers (clamped to `1..=256`).
#[must_use]
pub fn mycelium_udp_endpoint_config(max_peers: usize) -> EndpointConfig {
    let reliable = mycelium_reliable_config();
    let peers = max_peers.clamp(1, 256);
    let total_lanes = peers * RELIABLE_LANES;
    let mut cfg = EndpointConfig::new(MYCELIUM_UDP_MAGIC);
    cfg.max_peers = peers;
    cfg.max_datagrams_per_poll = 4_096;
    cfg.max_packets_per_peer_flush = 128;
    cfg.challenge_responses_per_poll = 256;
    cfg.challenge_prefix_burst = 64;
    cfg.global_reliable_outbound_messages =
        (total_lanes * DEFAULT_LANE_OUTBOUND_MESSAGES).clamp(1, 1 << 20);
    cfg.global_reliable_outbound_bytes = (total_lanes * (512 * 1024))
        .max(reliable.max_message_bytes)
        .min(1 << 30);
    cfg.global_reliable_inbound_messages =
        (total_lanes * DEFAULT_LANE_INBOUND_MESSAGES).clamp(1, 1 << 20);
    cfg.global_reliable_inbound_bytes = (total_lanes * (512 * 1024))
        .max(reliable.max_message_bytes)
        .min(1 << 30);
    cfg.reliable = reliable;
    cfg
}

/// Create a simulated UDP server endpoint attached to `network`.
pub fn simulated_udp_server(
    network: &SimulatedNetwork,
    server_addr: SocketAddr,
    max_peers: usize,
    cookie_key: [u8; 32],
) -> Result<ServerEndpoint<SimulatedTransport>, String> {
    let transport = network.transport(server_addr);
    let cfg = mycelium_udp_endpoint_config(max_peers);
    ServerEndpoint::new(transport, cfg, cookie_key)
        .map_err(|e| format!("simulated udp server error: {e}"))
}

/// Create a simulated UDP client endpoint attached to `network` connecting to `server_addr`.
pub fn simulated_udp_client(
    network: &SimulatedNetwork,
    client_addr: SocketAddr,
    server_addr: SocketAddr,
    now_ms: u64,
    nonce: u64,
) -> Result<ClientEndpoint<SimulatedTransport>, String> {
    let transport = network.transport(client_addr);
    let cfg = mycelium_udp_endpoint_config(1);
    ClientEndpoint::connect(transport, server_addr, cfg, now_ms, nonce.max(1))
        .map_err(|e| format!("simulated udp client error: {e}"))
}

/// Create a deterministic 2-peer simulated UDP `(client, server, server_addr)` triple on a
/// fresh [`SimulatedNetwork`]. Works identically on native and `wasm32-unknown-unknown`.
pub fn simulated_udp_pair(
    sim_config: SimulatedConfig,
    seed: u64,
    now_ms: u64,
    cookie_key: [u8; 32],
    nonce: u64,
) -> Result<
    (
        ClientEndpoint<SimulatedTransport>,
        ServerEndpoint<SimulatedTransport>,
        SocketAddr,
    ),
    String,
> {
    let network =
        SimulatedNetwork::new(sim_config, seed).map_err(|e| format!("sim network error: {e}"))?;
    let server_addr = SocketAddr::from(([127, 0, 0, 1], 32_100));
    let client_addr = SocketAddr::from(([127, 0, 0, 1], 40_100));
    let server = simulated_udp_server(&network, server_addr, 4, cookie_key)?;
    let client = simulated_udp_client(&network, client_addr, server_addr, now_ms, nonce)?;
    Ok((client, server, server_addr))
}

/// Bind a native non-blocking UDP server on `addr` (`NET-2`).
#[cfg(not(target_arch = "wasm32"))]
pub fn bind_udp_server(
    addr: SocketAddr,
    cookie_key: [u8; 32],
) -> Result<sgl_net::udp::UdpServer, String> {
    let cfg = mycelium_udp_endpoint_config(128);
    sgl_net::udp::UdpServer::bind_with_key(addr, cfg, cookie_key)
        .map_err(|e| format!("bind udp server at {addr} failed: {e}"))
}

/// Bind a native non-blocking UDP client on `bind_addr` and begin connecting to `server_addr`.
#[cfg(not(target_arch = "wasm32"))]
pub fn connect_udp_client(
    bind_addr: SocketAddr,
    server_addr: SocketAddr,
    now_ms: u64,
    nonce: u64,
) -> Result<ClientEndpoint<sgl_net::udp::UdpSocketTransport>, String> {
    let transport = sgl_net::udp::UdpSocketTransport::bind(bind_addr)
        .map_err(|e| format!("bind udp client at {bind_addr} failed: {e}"))?;
    let cfg = mycelium_udp_endpoint_config(1);
    ClientEndpoint::connect(transport, server_addr, cfg, now_ms, nonce.max(1))
        .map_err(|e| format!("connect udp client to {server_addr} failed: {e}"))
}

/// Bind a native WebSocket server on `addr` using [`mycelium_ws_identity`] (`NET-2`).
#[cfg(not(target_arch = "wasm32"))]
pub fn bind_ws_server(
    addr: SocketAddr,
) -> Result<sgl_net::websocket::NativeWebSocketServer, String> {
    let mut cfg =
        sgl_net::websocket::NativeWebSocketServerConfig::new(addr, mycelium_ws_identity())
            .with_origin_policy(sgl_net::websocket::OriginPolicy::allow_any());
    cfg.max_connections = 256;
    cfg.max_accepts_per_second = 512;
    cfg.max_events_per_poll = 1024;
    cfg.reliable = mycelium_reliable_config();
    sgl_net::websocket::NativeWebSocketServer::bind(cfg)
        .map_err(|e| format!("bind ws server at {addr} failed: {e}"))
}

/// Connect a native WebSocket client to `url` (`ws://...`) using [`mycelium_ws_identity`].
#[cfg(not(target_arch = "wasm32"))]
pub fn connect_ws_client(
    url: &str,
    _now_ms: u64,
) -> Result<sgl_net::websocket::NativeWebSocketClient, String> {
    let mut cfg = sgl_net::websocket::NativeWebSocketClientConfig::new(
        url,
        "http://localhost",
        mycelium_ws_identity(),
    );
    cfg.reliable = mycelium_reliable_config();
    sgl_net::websocket::NativeWebSocketClient::connect(cfg)
        .map_err(|e| format!("connect ws client to {url} failed: {e}"))
}

/// Bind a unified `ServerIoMux` serving native UDP and native WebSocket concurrently (`NET-2`).
#[cfg(not(target_arch = "wasm32"))]
pub fn bind_dual_server(
    udp_addr: SocketAddr,
    ws_addr: SocketAddr,
    cookie_key: [u8; 32],
) -> Result<(sgl_net::ServerIoMux, SocketAddr, SocketAddr), String> {
    let udp = bind_udp_server(udp_addr, cookie_key)?;
    let actual_udp = udp
        .local_addr()
        .map_err(|e| format!("udp local_addr failed: {e}"))?;
    let ws = bind_ws_server(ws_addr)?;
    let actual_ws = ws.local_addr();
    let mut mux = sgl_net::ServerIoMux::new();
    mux.push(udp);
    mux.push(ws);
    Ok((mux, actual_udp, actual_ws))
}

/// Connect a browser WASM WebSocket client to `url` (`ws://` or `wss://`) using [`mycelium_ws_identity`].
#[cfg(target_arch = "wasm32")]
pub fn connect_browser_ws_client(
    url: &str,
    _now_ms: u64,
) -> Result<sgl_net::websocket::BrowserWebSocketClient, String> {
    let mut cfg = sgl_net::websocket::BrowserWebSocketConfig::new(url, mycelium_ws_identity());
    cfg.reliable = mycelium_reliable_config();
    sgl_net::websocket::BrowserWebSocketClient::connect(cfg)
        .map_err(|e| format!("browser ws connect to {url} failed: {e:?}"))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use sgl_net::{ClientEvent, ClientIo, Delivery, ServerEvent, ServerIo};

    #[test]
    fn dual_server_accepts_native_udp_and_ws_clients() {
        let (mut mux, udp_addr, ws_addr) = bind_dual_server(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            SocketAddr::from(([127, 0, 0, 1], 0)),
            [11u8; 32],
        )
        .expect("bind dual");
        let mut udp_cli =
            connect_udp_client(SocketAddr::from(([127, 0, 0, 1], 0)), udp_addr, 0, 77)
                .expect("udp client");
        let mut ws_cli =
            connect_ws_client(&format!("ws://{ws_addr}/game/ws"), 0).expect("ws client");

        let mut server_conns = 0usize;
        let mut udp_ok = false;
        let mut ws_ok = false;
        for step in 0..200u64 {
            let now = step * 5;
            for ev in mux.poll(now) {
                if let ServerEvent::Connected { .. } = ev {
                    server_conns += 1;
                }
            }
            for ev in udp_cli.poll(now) {
                if ev == ClientEvent::Connected {
                    udp_ok = true;
                    let _ = udp_cli.send(Delivery::RELIABLE_ORDERED, b"hi");
                }
            }
            for ev in ws_cli.poll(now) {
                if ev == ClientEvent::Connected {
                    ws_ok = true;
                    let _ = ws_cli.send(Delivery::RELIABLE_ORDERED, b"hi");
                }
            }
            mux.flush(now);
            udp_cli.flush(now);
            ws_cli.flush(now);
            if server_conns >= 2 && udp_ok && ws_ok {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(udp_ok && ws_ok && server_conns >= 2);
    }
}
