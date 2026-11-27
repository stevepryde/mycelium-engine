//! The server's half of a game session: connections that say hello become
//! players, their input reaches the authoritative world, and the world's
//! replicated state reaches them.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::rc::Rc;

use mycelium_core::wire::{ClientMessage, PROTOCOL_VERSION, ServerMessage};
use mycelium_core::{PlayerId, Update, World};
use sgl_net::{ConnectionId, Delivery, DisconnectReason, Lane, SendError, ServerEvent, ServerIo};

use crate::{MAX_MESSAGE_BYTES, SNAPSHOT_REQUEST_INTERVAL_MS};

/// How long a new connection has to say hello before it is disconnected.
const HELLO_TIMEOUT_MS: u64 = 5_000;
/// Deltas a connection may have waiting for its lane, about four seconds
/// at 60 steps a second, before a snapshot replaces them. Not counted from
/// a snapshot until the outbox has next emptied: what built up behind a
/// slow snapshot is sent, not replaced by another.
const OUTBOX_DELTAS: usize = 240;
/// Bytes of deltas a connection may have waiting for its lane before a
/// snapshot replaces them.
const OUTBOX_DELTA_BYTES: usize = MAX_MESSAGE_BYTES;
/// Input actions the server refuses that are reported for one connection.
const REPORTED_ACTIONS: usize = 16;
/// The longest an input action's name is taken to be. A declared name is
/// far shorter; a longer one is not looked up, kept or logged.
const ACTION_NAME_BYTES: usize = 64;

/// What a [`ServerSession`] did with its connections, for the host to log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    /// A connection's hello was accepted and it joined the world as
    /// `player`.
    Joined {
        conn: ConnectionId,
        player: PlayerId,
    },
    /// A joined connection ended, and its player left the world.
    Left {
        conn: ConnectionId,
        player: PlayerId,
        reason: String,
    },
    /// A hello was refused: the client was sent `reason` and closed.
    Refused { conn: ConnectionId, reason: String },
    /// A connection sent what a client may not and was disconnected. Its
    /// player, if it had joined, left the world; nothing else changed.
    Violation {
        conn: ConnectionId,
        player: Option<PlayerId>,
        reason: String,
    },
    /// An input action the world refused was skipped, with the world
    /// unchanged and the connection kept. Reported once per connection and
    /// action name, for the first 16 names of a connection; every name that
    /// could not be an action's is reported as one.
    InputSkipped {
        conn: ConnectionId,
        player: PlayerId,
        reason: String,
    },
}

impl fmt::Display for SessionEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Joined { conn, player } => {
                write!(f, "connection {} joined as player {player}", conn.raw())
            }
            Self::Left {
                conn,
                player,
                reason,
            } => write!(
                f,
                "player {player} left (connection {}): {reason}",
                conn.raw()
            ),
            Self::Refused { conn, reason } => {
                write!(f, "connection {} refused: {reason}", conn.raw())
            }
            Self::Violation {
                conn,
                player: Some(player),
                reason,
            } => write!(
                f,
                "player {player} disconnected (connection {}): {reason}",
                conn.raw()
            ),
            Self::Violation {
                conn,
                player: None,
                reason,
            } => write!(f, "connection {} disconnected: {reason}", conn.raw()),
            Self::InputSkipped {
                conn,
                player,
                reason,
            } => write!(
                f,
                "player {player} (connection {}): input skipped: {reason}",
                conn.raw()
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Welcome,
    Delta,
}

/// An encoded message waiting for its connection's lane. One delta is
/// shared by every connection it waits for.
struct Queued {
    kind: Kind,
    bytes: Rc<[u8]>,
}

/// One connection.
struct Peer {
    /// Set once its hello is accepted.
    player: Option<PlayerId>,
    connected_ms: u64,
    /// What the transport has not taken yet, in order.
    outbox: VecDeque<Queued>,
    /// The next state it is sent must be a snapshot. It is taken when the
    /// lane can take it, so it is current; no delta waits for it.
    needs_snapshot: bool,
    /// A snapshot was sent and the outbox has not emptied since: what
    /// waits in it built up behind the snapshot.
    catching_up: bool,
    /// It asked for a snapshot that has not been granted yet.
    requested: bool,
    /// When it was last granted a snapshot it asked for.
    granted_ms: Option<u64>,
    /// Actions skipped and reported, by name; the empty name stands for
    /// every name that could not be an action's.
    skipped: BTreeSet<String>,
}

impl Peer {
    fn new(now_ms: u64) -> Self {
        Self {
            player: None,
            connected_ms: now_ms,
            outbox: VecDeque::new(),
            needs_snapshot: false,
            catching_up: false,
            requested: false,
            granted_ms: None,
            skipped: BTreeSet::new(),
        }
    }

    /// Whether the deltas waiting are past the outbox bound.
    fn behind(&self) -> bool {
        let deltas = self
            .outbox
            .iter()
            .filter(|queued| queued.kind == Kind::Delta);
        let (count, bytes) = deltas.fold((0, 0), |(count, bytes), queued| {
            (count + 1, bytes + queued.bytes.len())
        });
        bytes > OUTBOX_DELTA_BYTES || (count > OUTBOX_DELTAS && !self.catching_up)
    }

    /// Hand the outbox to the transport in order until it takes no more.
    /// Fails only for a message larger than any the transport carries.
    fn drain(&mut self, io: &mut dyn ServerIo, conn: ConnectionId) -> Result<(), usize> {
        while let Some(next) = self.outbox.front() {
            match io.send(conn, Delivery::RELIABLE_ORDERED, &next.bytes) {
                Ok(()) => drop(self.outbox.pop_front()),
                Err(SendError::PayloadTooLarge) => return Err(next.bytes.len()),
                // A full lane takes it later; an ended connection is
                // reported by the next poll.
                Err(_) => return Ok(()),
            }
        }
        self.catching_up = false;
        Ok(())
    }
}

/// The server's end of a game session over one [`ServerIo`], such as
/// [`crate::listen`]'s.
///
/// Each loop iteration: [`ServerSession::receive`], then the world's step,
/// then [`ServerSession::send`].
pub struct ServerSession {
    io: Box<dyn ServerIo>,
    content: Result<[u8; 32], String>,
    peers: BTreeMap<ConnectionId, Peer>,
    /// The length of the last snapshot sent: one is not made for a lane
    /// with less room.
    snapshot_bytes: usize,
    /// Whether incoming `ClientMessage::Input` packets are applied to the
    /// world. Disabled while server-side scripted play drives input.
    accept_input: bool,
}

impl ServerSession {
    /// A session over `io` for a server whose content hashes to `content`
    /// ([`mycelium_core::content_hash`]).
    #[must_use]
    pub fn new(io: Box<dyn ServerIo>, content: [u8; 32]) -> Self {
        Self::with_content(io, Ok(content))
    }

    /// A session over `io` whose content hash may have failed to compute.
    /// When `content` is `Err(reason)`, new hellos are refused with that
    /// reason rather than compared against a sentinel hash.
    #[must_use]
    pub fn with_content(io: Box<dyn ServerIo>, content: Result<[u8; 32], String>) -> Self {
        Self {
            io,
            content,
            peers: BTreeMap::new(),
            snapshot_bytes: 0,
            accept_input: true,
        }
    }

    /// Enable or suppress applying incoming `ClientMessage::Input` packets to
    /// the world. Connections, disconnects, hellos, keepalives, and snapshot
    /// requests continue normally either way.
    pub fn set_accept_input(&mut self, accept: bool) {
        self.accept_input = accept;
    }

    /// The content hash hellos are compared with, after a reload. Players
    /// that joined stay.
    pub fn set_content(&mut self, content: [u8; 32]) {
        self.content = Ok(content);
    }

    /// Update the content hash after a reload, or record the error that
    /// prevented computing it so new hellos are refused with that reason.
    pub fn set_content_result(&mut self, content: Result<[u8; 32], String>) {
        self.content = content;
    }

    /// How many players are joined.
    #[must_use]
    pub fn players(&self) -> usize {
        self.peers
            .values()
            .filter(|peer| peer.player.is_some())
            .count()
    }

    /// Before the world steps: take what arrived. Hellos join players or
    /// are refused, input is set on the world, and connections that end or
    /// break the protocol take their players with them.
    pub fn receive(&mut self, world: &mut World, now_ms: u64) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        for event in self.io.poll(now_ms) {
            match event {
                ServerEvent::Connected { conn } => {
                    self.peers.entry(conn).or_insert_with(|| Peer::new(now_ms));
                }
                ServerEvent::Message { conn, payload, .. } => {
                    self.message(world, conn, &payload, now_ms, &mut events);
                }
                ServerEvent::Disconnected { conn, reason } => {
                    let player = self.peers.remove(&conn).and_then(|peer| peer.player);
                    if let Some(player) = player {
                        world.leave_player(player);
                        events.push(SessionEvent::Left {
                            conn,
                            player,
                            reason: ended(reason).to_string(),
                        });
                    }
                }
            }
        }
        let silent: Vec<ConnectionId> = self
            .peers
            .iter()
            .filter(|(_, peer)| {
                peer.player.is_none()
                    && now_ms.saturating_sub(peer.connected_ms) >= HELLO_TIMEOUT_MS
            })
            .map(|(conn, _)| *conn)
            .collect();
        for conn in silent {
            let reason = format!("sent no hello within {} s", HELLO_TIMEOUT_MS / 1000);
            self.violation(world, conn, reason, now_ms, &mut events);
        }
        events
    }

    /// After the world steps: replicate it once, send each joined
    /// connection what it needs in order, and flush.
    pub fn send(&mut self, world: &mut World, now_ms: u64) -> Vec<SessionEvent> {
        let (delta, mut snapshot) = match world.replicate() {
            Update::Delta(bytes) => (Some(encode(&ServerMessage::Delta(bytes))), None),
            Update::Snapshot(bytes) => (None, Some(encode(&ServerMessage::Snapshot(bytes)))),
        };
        let Self {
            io,
            peers,
            snapshot_bytes,
            ..
        } = self;
        let mut too_large = Vec::new();
        for (&conn, peer) in peers.iter_mut() {
            if peer.player.is_none() {
                continue;
            }
            match &delta {
                Some(delta) if !peer.needs_snapshot => peer.outbox.push_back(Queued {
                    kind: Kind::Delta,
                    bytes: Rc::clone(delta),
                }),
                Some(_) => {}
                None => peer.needs_snapshot = true,
            }
            if peer.requested
                && peer
                    .granted_ms
                    .is_none_or(|granted| now_ms >= granted + SNAPSHOT_REQUEST_INTERVAL_MS)
            {
                peer.requested = false;
                peer.granted_ms = Some(now_ms);
                peer.needs_snapshot = true;
            }
            peer.needs_snapshot |= peer.behind();
            if peer.needs_snapshot {
                peer.outbox.retain(|queued| queued.kind == Kind::Welcome);
            }
            if let Err(bytes) = peer.drain(&mut **io, conn) {
                too_large.push((conn, bytes));
                continue;
            }
            let room = io.capacity(conn, Lane::DEFAULT);
            if !peer.needs_snapshot
                || !peer.outbox.is_empty()
                || room.messages == 0
                || room.bytes < *snapshot_bytes
            {
                continue;
            }
            let snapshot = snapshot.get_or_insert_with(|| {
                encode(&ServerMessage::Snapshot(world.replication_snapshot()))
            });
            // One too large for any lane must not stop the next.
            *snapshot_bytes = snapshot.len().min(MAX_MESSAGE_BYTES);
            match io.send(conn, Delivery::RELIABLE_ORDERED, snapshot) {
                Ok(()) => {
                    peer.needs_snapshot = false;
                    peer.catching_up = true;
                }
                Err(SendError::PayloadTooLarge) => too_large.push((conn, snapshot.len())),
                Err(_) => {}
            }
        }
        let mut events = Vec::new();
        for (conn, bytes) in too_large {
            let Some(peer) = self.peers.remove(&conn) else {
                continue;
            };
            self.io.disconnect(conn, now_ms);
            if let Some(player) = peer.player {
                world.leave_player(player);
                events.push(SessionEvent::Left {
                    conn,
                    player,
                    reason: format!(
                        "the game's state no longer fits one message \
                         ({bytes} bytes, at most {MAX_MESSAGE_BYTES})"
                    ),
                });
            }
        }
        self.io.flush(now_ms);
        events
    }

    fn message(
        &mut self,
        world: &mut World,
        conn: ConnectionId,
        payload: &[u8],
        now_ms: u64,
        events: &mut Vec<SessionEvent>,
    ) {
        // A connection this session closed may still have had messages on
        // their way.
        let Some(peer) = self.peers.get_mut(&conn) else {
            return;
        };
        let message = match ClientMessage::decode(payload) {
            Ok(message) => message,
            Err(why) => {
                let reason = format!("sent bytes that are not a client message: {why}");
                return self.violation(world, conn, reason, now_ms, events);
            }
        };
        let (player, actions) = match (peer.player, message) {
            (None, ClientMessage::Hello { protocol, content }) => {
                return self.hello(world, conn, protocol, content, now_ms, events);
            }
            (None, _) => {
                let reason = "sent a message before its hello".to_string();
                return self.violation(world, conn, reason, now_ms, events);
            }
            (Some(_), ClientMessage::Hello { .. }) => {
                let reason = "said hello twice".to_string();
                return self.violation(world, conn, reason, now_ms, events);
            }
            (Some(_), ClientMessage::RequestSnapshot) => {
                peer.requested = true;
                return;
            }
            (Some(player), ClientMessage::Input(actions)) => {
                if !self.accept_input {
                    return;
                }
                (player, actions)
            }
        };
        for input in actions {
            let name = input.action;
            let could_be_a_name = name.len() <= ACTION_NAME_BYTES
                && name
                    .bytes()
                    .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'));
            let (set, name) = match could_be_a_name {
                true => (
                    world.set_player_action(player, &name, input.held, input.value),
                    name,
                ),
                false => (
                    Err(format!(
                        "{} bytes that are not an input action's name were sent as one",
                        name.len()
                    )),
                    String::new(),
                ),
            };
            if let Err(reason) = set
                && peer.skipped.len() < REPORTED_ACTIONS
                && peer.skipped.insert(name)
            {
                events.push(SessionEvent::InputSkipped {
                    conn,
                    player,
                    reason,
                });
            }
        }
    }

    fn hello(
        &mut self,
        world: &mut World,
        conn: ConnectionId,
        protocol: u32,
        content: [u8; 32],
        now_ms: u64,
        events: &mut Vec<SessionEvent>,
    ) {
        let joined = if protocol != PROTOCOL_VERSION {
            Err(other_protocol(protocol))
        } else {
            match &self.content {
                Err(reason) => Err(format!(
                    "The server cannot verify its game files: {reason}"
                )),
                Ok(expected) if content != *expected => Err("This game's files differ from the server's. \
                     Play with the same version of the game as the server."
                    .to_string()),
                Ok(_) => world.join_player(),
            }
        };
        match joined {
            Ok(player) => {
                let peer = self.peers.get_mut(&conn).expect("the peer said hello");
                peer.player = Some(player);
                peer.needs_snapshot = true;
                peer.outbox.push_back(Queued {
                    kind: Kind::Welcome,
                    bytes: encode(&ServerMessage::Welcome { player }),
                });
                events.push(SessionEvent::Joined { conn, player });
            }
            Err(reason) => {
                self.peers.remove(&conn);
                // The first message on an empty lane: always taken. The
                // close flushes it first.
                let refused = ServerMessage::Refused {
                    reason: reason.clone(),
                };
                let _ = self
                    .io
                    .send(conn, Delivery::RELIABLE_ORDERED, &refused.encode());
                self.io.disconnect(conn, now_ms);
                events.push(SessionEvent::Refused { conn, reason });
            }
        }
    }

    fn violation(
        &mut self,
        world: &mut World,
        conn: ConnectionId,
        reason: String,
        now_ms: u64,
        events: &mut Vec<SessionEvent>,
    ) {
        let Some(peer) = self.peers.remove(&conn) else {
            return;
        };
        self.io.disconnect(conn, now_ms);
        if let Some(player) = peer.player {
            world.leave_player(player);
        }
        events.push(SessionEvent::Violation {
            conn,
            player: peer.player,
            reason,
        });
    }
}

fn encode(message: &ServerMessage) -> Rc<[u8]> {
    message.encode().into()
}

/// Why a client of another protocol version is refused, for its player.
fn other_protocol(protocol: u32) -> String {
    if protocol < PROTOCOL_VERSION {
        format!(
            "This game is older than the server (engine protocol {protocol}, \
             the server's is {PROTOCOL_VERSION}). Update the game."
        )
    } else {
        format!(
            "The server runs an older engine than this game (engine protocol \
             {protocol}, the server's is {PROTOCOL_VERSION}). The server must \
             be updated."
        )
    }
}

fn ended(reason: DisconnectReason) -> &'static str {
    match reason {
        DisconnectReason::Local => "disconnected by the server",
        DisconnectReason::Peer => "the client closed the connection",
        DisconnectReason::TimedOut => "the client stopped answering",
        DisconnectReason::ProtocolViolation => "the client sent data the transport cannot read",
        DisconnectReason::InboundOverflow => "the client sent more than the server could take",
        DisconnectReason::Transport => "the connection failed",
    }
}
