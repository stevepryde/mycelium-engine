//! A client's session with its server: when the server's state arrives,
//! where the session stands, and what the player is told while it has not
//! joined.

use mycelium_core::World;
use mycelium_net::{ClientSession, ClientStatus};
use web_time::{Duration, Instant};

/// What [`Remote::receive`] did to the world.
pub(crate) enum Arrived {
    Nothing,
    /// The state of a later server step: what is drawn moves on to it.
    Step,
    /// Another session's state, or an earlier one: nothing leads from what
    /// was drawn to it.
    Jump,
}

pub(crate) struct Remote {
    session: ClientSession,
    /// The server's address as the player gave it.
    address: String,
    /// The status last reported by [`Remote::changed`].
    reported: Option<ClientStatus>,
    /// The session's clock counts from here.
    started: Instant,
    /// When the server state now drawn towards arrived.
    arrived: Option<Instant>,
    /// The length of a server step.
    tick: Duration,
}

impl Remote {
    /// A session with the server at `address`, for a client whose content
    /// hashes to `content` and steps `tick_rate` times a second.
    pub(crate) fn new(address: &str, content: Result<[u8; 32], String>, tick_rate: u32) -> Self {
        Self {
            session: ClientSession::with_content(address, content),
            address: address.to_string(),
            reported: None,
            started: Instant::now(),
            arrived: None,
            tick: Duration::from_secs(1) / tick_rate.max(1),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn joined(&self) -> bool {
        matches!(self.session.status(), ClientStatus::Joined { .. })
    }

    /// Before the world steps: connect when it is time and apply what the
    /// server sent.
    pub(crate) fn receive(&mut self, world: &mut World) -> Arrived {
        let (joined, tick) = (self.joined(), world.tick());
        self.session.receive(world, self.now_ms());
        if (!joined && self.joined()) || world.tick() < tick {
            self.arrived = None;
            Arrived::Jump
        } else if world.tick() != tick {
            self.arrived = Some(Instant::now());
            Arrived::Step
        } else {
            Arrived::Nothing
        }
    }

    /// The local player's actions as the world is given them for a step.
    pub(crate) fn input<'a>(&mut self, actions: impl IntoIterator<Item = (&'a str, bool, f64)>) {
        self.session.input(actions, self.now_ms());
    }

    /// After a reload: the hash of the content now loaded.
    #[cfg(feature = "editor")]
    pub(crate) fn set_content(&mut self, content: Result<[u8; 32], String>) {
        self.session.set_content_result(content);
    }

    /// How far what is drawn has moved from where it was when the server's
    /// latest state arrived to that state, `0..=1`: there one server step
    /// later. Arrival is uneven and the server's steps are not this
    /// process's, so the time since arrival paces it, not this process's
    /// own fixed step.
    pub(crate) fn blend(&self) -> f32 {
        self.arrived.map_or(1.0, |arrived| {
            (arrived.elapsed().as_secs_f32() / self.tick.as_secs_f32()).min(1.0)
        })
    }

    /// What to show over the game while this client has not joined: that
    /// it is connecting, or why it is not connected.
    pub(crate) fn message(&self) -> Option<String> {
        match self.session.status() {
            ClientStatus::Connecting => Some(format!("Connecting to {}", self.address)),
            ClientStatus::Joined { .. } => None,
            ClientStatus::NotConnected { reason } => Some(reason.clone()),
        }
    }

    /// Where the session stands, when that is not what was last reported.
    pub(crate) fn changed(&mut self) -> Option<String> {
        let status = self.session.status();
        if self.reported.as_ref() == Some(status) {
            return None;
        }
        self.reported = Some(status.clone());
        let address = &self.address;
        Some(match status {
            ClientStatus::Connecting => format!("Connecting to {address}"),
            ClientStatus::Joined { player } => format!("Joined {address} as player {player}"),
            ClientStatus::NotConnected { reason } => {
                format!("Not connected to {address}: {reason}")
            }
        })
    }
}
