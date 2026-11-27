//! The client's half of a game session: it connects, says hello, applies
//! what the server sends to a client world, sends its player's input, and
//! when it is not connected says why and tries again.

use std::collections::BTreeMap;

use mycelium_core::wire::{
    ActionInput, ClientMessage, MAX_INPUT_ACTIONS, PROTOCOL_VERSION, ServerMessage,
};
use mycelium_core::{PlayerId, World};
use sgl_net::{ClientEvent, Delivery, DenyReason, DisconnectReason};

use crate::{Connection, SNAPSHOT_REQUEST_INTERVAL_MS, parse_address};

/// How long a client that is not connected waits before it tries again.
const RETRY_MS: u64 = 2_000;
/// The most of a reason for not being connected that is kept, in
/// characters: a server words its own, and it is shown to the player.
const REASON_CHARS: usize = 300;

/// Where a [`ClientSession`] stands, for the engine to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientStatus {
    /// Connecting for the first time.
    Connecting,
    /// The server welcomed this client as `player`.
    Joined { player: PlayerId },
    /// Not joined, and why: the last failure, kept while it tries again.
    /// At most 300 characters of it, which is all of any reason this crate
    /// or a server's session words.
    NotConnected { reason: String },
}

/// Starts a connection at a time in milliseconds.
type Connector = Box<dyn FnMut(u64) -> Result<Connection, String>>;

/// One connection, from `connect` until it fails.
struct Link {
    io: Connection,
    connected: bool,
    /// Set by the server's welcome.
    player: Option<PlayerId>,
    /// Each action's state as last given, sent or in `unsent`.
    given: BTreeMap<String, (bool, f64)>,
    /// Changes the transport has not taken yet, in order.
    unsent: Vec<ActionInput>,
    /// When a snapshot was last asked for, or the welcome came.
    asked_ms: u64,
    /// State arrived that could not be applied since then.
    refused: bool,
}

impl Link {
    fn new(io: Connection) -> Self {
        Self {
            io,
            connected: false,
            player: None,
            given: BTreeMap::new(),
            unsent: Vec::new(),
            asked_ms: 0,
            refused: false,
        }
    }

    /// Handle one transport event; `Err` ends the connection, with the
    /// reason for the player.
    fn handle(
        &mut self,
        world: &mut World,
        content: &Result<[u8; 32], String>,
        event: ClientEvent,
        now_ms: u64,
    ) -> Result<(), String> {
        match event {
            ClientEvent::Connected => {
                if !self.connected {
                    let content = match content {
                        Ok(hash) => *hash,
                        Err(problem) => return Err(content_error_reason(problem)),
                    };
                    self.connected = true;
                    let hello = ClientMessage::Hello {
                        protocol: PROTOCOL_VERSION,
                        content,
                    };
                    self.io
                        .send(Delivery::RELIABLE_ORDERED, &hello.encode())
                        .map_err(|error| format!("Could not greet the server: {error}."))?;
                }
            }
            ClientEvent::Message { payload, .. } => {
                let message = ServerMessage::decode(&payload).map_err(|why| {
                    format!("The server sent a message this game cannot read: {why}.")
                })?;
                match message {
                    ServerMessage::Welcome { player } => {
                        world.begin_session(player)?;
                        self.player = Some(player);
                        // Everything held is sent again with the next input.
                        self.given.clear();
                        self.unsent.clear();
                        self.asked_ms = now_ms;
                        self.refused = false;
                    }
                    ServerMessage::Refused { reason } => return Err(reason),
                    ServerMessage::Snapshot(_) | ServerMessage::Delta(_)
                        if self.player.is_none() =>
                    {
                        return Err(
                            "The server sent the game's state before welcoming this client."
                                .to_string(),
                        );
                    }
                    ServerMessage::Snapshot(state) => {
                        self.refused |= world.apply_snapshot(&state).is_err();
                    }
                    ServerMessage::Delta(state) => {
                        self.refused |= world.apply_delta(&state).is_err();
                    }
                }
            }
            ClientEvent::Denied { reason } => return Err(denied(reason).to_string()),
            ClientEvent::Disconnected { reason } => {
                return Err(disconnected(reason, self.connected).to_string());
            }
            // `sgl-net`'s own reconnecting is not used: the session tries
            // again itself, with a new hello.
            ClientEvent::Reconnecting { .. } => {
                return Err("Lost the connection to the server.".to_string());
            }
        }
        Ok(())
    }

    /// Ask for a snapshot while the world waits for one: at once after a
    /// reload, and otherwise at most once a second while what arrives
    /// cannot be applied.
    fn ask_for_snapshot(&mut self, world: &World, reloaded: bool, now_ms: u64) {
        if self.player.is_none() {
            return;
        }
        if world.awaiting_snapshot().is_none() {
            self.refused = false;
            return;
        }
        let due =
            reloaded || (self.refused && now_ms >= self.asked_ms + SNAPSHOT_REQUEST_INTERVAL_MS);
        let request = ClientMessage::RequestSnapshot.encode();
        if due && self.io.send(Delivery::RELIABLE_ORDERED, &request).is_ok() {
            self.asked_ms = now_ms;
            self.refused = false;
        }
    }

    fn send_input(&mut self) {
        while !self.unsent.is_empty() {
            let chunk_len = self.unsent.len().min(MAX_INPUT_ACTIONS);
            let input = ClientMessage::Input(self.unsent[..chunk_len].to_vec()).encode();
            // Refused for now, this chunk and what follows go with the next attempt.
            if self.io.send(Delivery::RELIABLE_ORDERED, &input).is_ok() {
                self.unsent.drain(..chunk_len);
            } else {
                break;
            }
        }
    }
}

/// The client's end of a game session with one server.
///
/// Each frame: [`ClientSession::receive`] before the world steps, and
/// [`ClientSession::input`] with the input actions the world is given.
pub struct ClientSession {
    connect: Connector,
    content: Result<[u8; 32], String>,
    valid_address: bool,
    link: Option<Link>,
    status: ClientStatus,
    /// When to connect next; `None` for an address that cannot be used or
    /// unreadable content.
    retry_ms: Option<u64>,
    reloaded: bool,
}

impl ClientSession {
    /// A session with the server at `address` ([`crate::connect`]), for a
    /// client whose content hashes to `content`
    /// ([`mycelium_core::content_hash`]). It connects on the first
    /// [`ClientSession::receive`]. An address that cannot be parsed is
    /// reported in the status and never tried.
    #[must_use]
    pub fn new(address: &str, content: [u8; 32]) -> Self {
        Self::with_content(address, Ok(content))
    }

    /// A session with the server at `address` whose content hash may have
    /// failed to compute. When `content` is `Err(problem)`, the real error
    /// is surfaced in [`ClientSession::status`] and no hello is sent until
    /// readable content is supplied via [`ClientSession::set_content_result`].
    #[must_use]
    pub fn with_content(address: &str, content: Result<[u8; 32], String>) -> Self {
        let parsed = parse_address(address);
        let address = address.to_owned();
        let mut session = Self::with_connector_content(
            move |now_ms| crate::connect(&address, now_ms),
            content,
        );
        if let Err(reason) = parsed {
            session.valid_address = false;
            session.status = ClientStatus::NotConnected { reason };
            session.retry_ms = None;
        }
        session
    }

    /// A session that starts each connection with `connect`, given the
    /// time: memory or simulated transports in tests.
    #[must_use]
    pub fn with_connector(
        connect: impl FnMut(u64) -> Result<Connection, String> + 'static,
        content: [u8; 32],
    ) -> Self {
        Self::with_connector_content(connect, Ok(content))
    }

    /// [`ClientSession::with_connector`], accepting a fallible content hash.
    #[must_use]
    pub fn with_connector_content(
        connect: impl FnMut(u64) -> Result<Connection, String> + 'static,
        content: Result<[u8; 32], String>,
    ) -> Self {
        let (status, retry_ms) = match &content {
            Ok(_) => (ClientStatus::Connecting, Some(0)),
            Err(problem) => (
                ClientStatus::NotConnected {
                    reason: truncate_reason(content_error_reason(problem)),
                },
                None,
            ),
        };
        Self {
            connect: Box::new(connect),
            content,
            valid_address: true,
            link: None,
            status,
            retry_ms,
            reloaded: false,
        }
    }

    /// After a reload: the hash of the content now loaded, sent with the
    /// next hello. A world that then waits for a snapshot asks for one at
    /// the next [`ClientSession::receive`].
    pub fn set_content(&mut self, content: [u8; 32]) {
        self.set_content_result(Ok(content));
    }

    /// After a reload: update the content hash, or record the error that
    /// prevented computing it.
    pub fn set_content_result(&mut self, content: Result<[u8; 32], String>) {
        self.content = content;
        self.reloaded = true;
        if self.link.is_none() && self.valid_address {
            match &self.content {
                Ok(_) => {
                    if self.retry_ms.is_none() {
                        self.status = ClientStatus::Connecting;
                        self.retry_ms = Some(0);
                    }
                }
                Err(problem) => {
                    self.status = ClientStatus::NotConnected {
                        reason: truncate_reason(content_error_reason(problem)),
                    };
                    self.retry_ms = None;
                }
            }
        }
    }

    #[must_use]
    pub fn status(&self) -> &ClientStatus {
        &self.status
    }

    /// Before the world steps: connect when it is time, take what arrived
    /// and apply it to `world`, a client world, and flush.
    pub fn receive(&mut self, world: &mut World, now_ms: u64) {
        let reloaded = std::mem::take(&mut self.reloaded);
        if self.link.is_none()
            && self.content.is_ok()
            && self.retry_ms.is_some_and(|at| now_ms >= at)
        {
            match (self.connect)(now_ms) {
                Ok(io) => self.link = Some(Link::new(io)),
                Err(reason) => return self.fail(reason, now_ms),
            }
        }
        let Some(link) = &mut self.link else {
            return;
        };
        let mut failure = None;
        for event in link.io.poll(now_ms) {
            if let Err(reason) = link.handle(world, &self.content, event, now_ms) {
                failure = Some(reason);
                break;
            }
        }
        if let Some(reason) = failure {
            return self.fail(reason, now_ms);
        }
        if let Some(player) = link.player {
            self.status = ClientStatus::Joined { player };
        }
        link.ask_for_snapshot(world, reloaded, now_ms);
        link.send_input();
        link.io.flush(now_ms);
    }

    /// The local player's input actions as the world is given them before
    /// a step: every declared action, by name, with whether it is held and
    /// its value. What changed since the last call is sent, in order, as
    /// one message; after a welcome, everything held is sent again. Called
    /// more than once before a step, each call's changes are sent, so a
    /// press and release given in two calls stay a tap. Nothing is sent
    /// until the server has welcomed this client.
    pub fn input<'a>(
        &mut self,
        actions: impl IntoIterator<Item = (&'a str, bool, f64)>,
        now_ms: u64,
    ) {
        let Some(link) = self.link.as_mut().filter(|link| link.player.is_some()) else {
            return;
        };
        for (action, held, value) in actions {
            let before = link.given.get(action).copied().unwrap_or((false, 0.0));
            if before != (held, value) {
                link.given.insert(action.to_owned(), (held, value));
                link.unsent.push(ActionInput {
                    action: action.to_owned(),
                    held,
                    value,
                });
            }
        }
        link.send_input();
        link.io.flush(now_ms);
    }

    /// End the connection, say why, and try again later.
    fn fail(&mut self, reason: String, now_ms: u64) {
        if let Some(mut link) = self.link.take() {
            link.io.disconnect(now_ms);
        }
        if let Err(problem) = &self.content {
            self.status = ClientStatus::NotConnected {
                reason: truncate_reason(content_error_reason(problem)),
            };
            self.retry_ms = None;
            return;
        }
        self.status = ClientStatus::NotConnected {
            reason: truncate_reason(reason),
        };
        self.retry_ms = Some(now_ms + RETRY_MS);
    }
}

fn content_error_reason(problem: &str) -> String {
    format!("Cannot read this game's files: {problem}")
}

fn truncate_reason(mut reason: String) -> String {
    if let Some((cut, _)) = reason.char_indices().nth(REASON_CHARS) {
        reason.truncate(cut);
        reason.push('…');
    }
    reason
}

fn denied(reason: DenyReason) -> &'static str {
    match reason {
        DenyReason::ServerFull => "The server is full.",
        DenyReason::NotAdmitting => "The server is not accepting players.",
        DenyReason::OriginRejected => "The server does not accept players from this page.",
        DenyReason::Unsupported => "The server refused the connection.",
    }
}

fn disconnected(reason: DisconnectReason, connected: bool) -> &'static str {
    match reason {
        DisconnectReason::TimedOut if !connected => "No server answered.",
        DisconnectReason::TimedOut => "The server stopped answering.",
        DisconnectReason::Transport if !connected => "Could not reach the server.",
        DisconnectReason::Transport => "The connection to the server failed.",
        DisconnectReason::Peer => "The server closed the connection.",
        DisconnectReason::Local => "The connection was closed.",
        DisconnectReason::ProtocolViolation => "The server sent data this game cannot read.",
        DisconnectReason::InboundOverflow => "The game fell too far behind the server.",
    }
}
