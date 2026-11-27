//! The messages a client and a server exchange, and their bytes.
//!
//! A client says hello with the wire protocol's version and the hash of
//! its content ([`crate::content_hash`]), and after that sends only the
//! changes of its player's input actions and requests for a fresh
//! snapshot. A server answers the hello with
//! the client's player number or the reason it is refused, and then sends
//! replicated state: a snapshot, and a delta for each step after it
//! ([`crate::World::replicate`]).
//!
//! This module names no transport. Which channel carries a message, and
//! how large one may be, is for the code that owns the sockets.

use crate::codec::{Reader, Writer};
use crate::value::PlayerId;

/// The version of these messages and of the replicated state they carry.
/// A client and a server of different versions do not talk.
pub const PROTOCOL_VERSION: u32 = 3;

/// Maximum number of action entries accepted in one [`ClientMessage::Input`].
pub const MAX_INPUT_ACTIONS: usize = 256;

/// One input action of a client's player, as it now is.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionInput {
    /// The action's name in `game.ron`.
    pub action: String,
    pub held: bool,
    pub value: f64,
}

/// What a client sends.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientMessage {
    /// The first message: the client's [`PROTOCOL_VERSION`] and the hash of
    /// the content it has loaded.
    Hello { protocol: u32, content: [u8; 32] },
    /// The input actions that changed, in the order they did. Give each to
    /// [`crate::World::set_player_action`].
    Input(Vec<ActionInput>),
    /// The client could not apply the replicated state it was sent, and
    /// asks for a snapshot ([`crate::World::awaiting_snapshot`]).
    RequestSnapshot,
}

/// What a server sends.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerMessage {
    /// The hello was accepted. `player` is the client's player number, for
    /// [`crate::World::begin_session`].
    Welcome { player: PlayerId },
    /// The hello was refused, and why. The server closes after it.
    Refused { reason: String },
    /// Replicated state in full, for [`crate::World::apply_snapshot`].
    Snapshot(Vec<u8>),
    /// What changed in one step, for [`crate::World::apply_delta`].
    Delta(Vec<u8>),
}

const HELLO: u8 = 1;
const INPUT: u8 = 2;
const REQUEST_SNAPSHOT: u8 = 3;

const WELCOME: u8 = 1;
const REFUSED: u8 = 2;
const SNAPSHOT: u8 = 3;
const DELTA: u8 = 4;

impl ClientMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        match self {
            ClientMessage::Hello { protocol, content } => {
                out.u8(HELLO);
                out.raw(&protocol.to_le_bytes());
                out.raw(content);
            }
            ClientMessage::Input(actions) => {
                out.u8(INPUT);
                out.varint(actions.len() as u64);
                for input in actions {
                    out.str(&input.action);
                    out.u8(u8::from(input.held));
                    out.f64(input.value);
                }
            }
            ClientMessage::RequestSnapshot => out.u8(REQUEST_SNAPSHOT),
        }
        out.0
    }

    /// Read a message. Bytes that are not exactly one message are refused
    /// with a reason, whatever they are.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut reader = Reader::new(bytes);
        let message = match reader.u8()? {
            HELLO => {
                let protocol = reader.take(4)?.try_into().expect("four bytes");
                ClientMessage::Hello {
                    protocol: u32::from_le_bytes(protocol),
                    content: reader.take(32)?.try_into().expect("thirty-two bytes"),
                }
            }
            INPUT => {
                let count = reader.count()?;
                if count > MAX_INPUT_ACTIONS {
                    return Err(format!(
                        "input message has {count} actions (max {MAX_INPUT_ACTIONS})"
                    ));
                }
                let mut actions = Vec::with_capacity(count);
                for _ in 0..count {
                    actions.push(ActionInput {
                        action: reader.str()?.to_string(),
                        held: reader.bool()?,
                        value: reader.f64()?,
                    });
                }
                ClientMessage::Input(actions)
            }
            REQUEST_SNAPSHOT => ClientMessage::RequestSnapshot,
            other => return Err(format!("{other} is not a kind of client message")),
        };
        reader.end()?;
        Ok(message)
    }
}

impl ServerMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        match self {
            ServerMessage::Welcome { player } => {
                out.u8(WELCOME);
                out.varint(u64::from(player.0));
            }
            ServerMessage::Refused { reason } => {
                out.u8(REFUSED);
                out.str(reason);
            }
            // Replicated state is the rest of the message.
            ServerMessage::Snapshot(state) => {
                out.u8(SNAPSHOT);
                out.raw(state);
            }
            ServerMessage::Delta(state) => {
                out.u8(DELTA);
                out.raw(state);
            }
        }
        out.0
    }

    /// Read a message. Bytes that are not exactly one message are refused
    /// with a reason, whatever they are. Replicated state is not read
    /// here: applying it checks it.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut reader = Reader::new(bytes);
        let message = match reader.u8()? {
            WELCOME => match u32::try_from(reader.varint()?) {
                Ok(player) if player > 0 => ServerMessage::Welcome {
                    player: PlayerId(player),
                },
                _ => return Err("the welcome does not carry a player number".to_string()),
            },
            REFUSED => ServerMessage::Refused {
                reason: reader.str()?.to_string(),
            },
            SNAPSHOT => return Ok(ServerMessage::Snapshot(reader.rest().to_vec())),
            DELTA => return Ok(ServerMessage::Delta(reader.rest().to_vec())),
            other => return Err(format!("{other} is not a kind of server message")),
        };
        reader.end()?;
        Ok(message)
    }
}
