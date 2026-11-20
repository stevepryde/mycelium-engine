//! A browser client over the page's WebSocket.

use sgl_net::websocket::{BrowserWebSocketClient, BrowserWebSocketConfig};

use crate::{Address, Connection, RELIABLE, host_url, parse_address, websocket_identity};

/// Starts connecting to `address` over WebSocket. `now_ms` is unused here;
/// it keeps the native signature.
///
/// `host[:port]` (port [`DEFAULT_PORT`](crate::DEFAULT_PORT) when omitted)
/// becomes `ws://host:port/<path>`, or `wss://` when the page was loaded
/// over `https:`. A `ws://` or `wss://` URL is used as given, gaining the
/// shared path when it names none.
pub fn connect(address: &str, _now_ms: u64) -> Result<Connection, String> {
    let url = match parse_address(address)? {
        Address::Host { host, port } => host_url(&host, port, page_is_https()),
        Address::Url { url, .. } => url,
    };
    let mut config = BrowserWebSocketConfig::new(url, websocket_identity());
    config.reliable = RELIABLE;
    let client = BrowserWebSocketClient::connect(config)
        .map_err(|error| format!("cannot connect to {address}: {error:?}"))?;
    Ok(Box::new(client))
}

fn page_is_https() -> bool {
    web_sys::window()
        .and_then(|window| window.location().protocol().ok())
        .is_some_and(|protocol| protocol == "https:")
}
