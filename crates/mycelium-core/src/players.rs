//! Players and their input actions.
//!
//! Input belongs to a player. A standalone world has one, the local player,
//! numbered 1. A server gains one for each connection and loses it when the
//! connection goes. A client has its own, whose input it reads and whose
//! number the server gives it. Each player has its own state for every
//! input action, and a change of `held` is an event that carries the
//! player.

use crate::defs::{ACTION_PRESSED, ACTION_RELEASED, PLAYER_JOINED, PLAYER_LEFT, Role};
use crate::diagnostics::DiagnosticKind;
use crate::step::Target;
use crate::value::{PlayerId, Value};
use crate::world::{Player, World};

impl World {
    /// The players, in ascending order: the local player in a standalone
    /// world, each joined player on a server, and on a client only its own.
    pub fn players(&self) -> impl Iterator<Item = PlayerId> + '_ {
        self.state.players.keys().copied()
    }

    /// The player this process's own input belongs to: player 1 in a
    /// standalone world, the number the server gave on a client, and none
    /// on a server.
    pub fn local_player(&self) -> Option<PlayerId> {
        self.local
    }

    /// Add a player: a connection on a server, or another player in a
    /// headless standalone world. It takes the lowest number that is free,
    /// from 1, and `player_joined` is queued for every entity. Refused on a
    /// client, which knows no player but its own.
    pub fn join_player(&mut self) -> Result<PlayerId, String> {
        if self.role == Role::Client {
            return Err("a client cannot add a player: players join the server".to_string());
        }
        let free = (1..=u32::MAX)
            .map(PlayerId)
            .find(|player| !self.state.players.contains_key(player))
            .ok_or_else(|| "every player number is taken".to_string())?;
        self.state.players.insert(free, Player::default());
        self.announce(PLAYER_JOINED, free);
        Ok(free)
    }

    /// Remove a player. The actions it holds are released first, each with
    /// its `action_released`, and then `player_left` is queued for every
    /// entity. Returns whether there was such a player. A client's own
    /// player does not leave.
    pub fn leave_player(&mut self, player: PlayerId) -> bool {
        if self.role == Role::Client {
            return false;
        }
        let Some(left) = self.state.players.remove(&player) else {
            return false;
        };
        for (action, state) in &left.actions {
            if state.held {
                self.action_event(ACTION_RELEASED, action, player);
            }
        }
        self.announce(PLAYER_LEFT, player);
        true
    }

    /// On a client: begin a session with a server that has welcomed this
    /// client as `player`. The local player takes that number, keeping the
    /// action state it has, and its action events carry it from then on.
    ///
    /// Whatever the client held of a server before is another session's:
    /// those entities are removed, hearing `removed`, and the client waits
    /// for this session's first snapshot ([`World::apply_snapshot`]).
    pub fn begin_session(&mut self, player: PlayerId) -> Result<(), String> {
        if self.role != Role::Client {
            return Err("only a client begins a session with a server".to_string());
        }
        if player.0 == 0 {
            return Err("players are numbered from 1".to_string());
        }
        let state = std::mem::take(&mut self.state.players)
            .into_values()
            .next()
            .unwrap_or_default();
        self.state.players.insert(player, state);
        self.local = Some(player);
        self.forget_server();
        Ok(())
    }

    /// Set an input action of the local player, before a step: see
    /// [`World::set_player_action`], whose rules these are. What cannot be
    /// set is reported as an `Input` diagnostic and ignored.
    pub fn set_action(&mut self, action: &str, held: bool, value: f64) {
        let set = match self.local {
            Some(player) => self.set_player_action(player, action, held, value),
            None => Err(format!(
                "input action `{action}` was set for the local player, and a server has none"
            )),
        };
        if let Err(problem) = set {
            self.diagnostics
                .push(DiagnosticKind::Input, "game.ron", None, problem);
        }
    }

    /// Set an input action of one player, before a step. `held` is whether
    /// it counts as pressed and `value` its analog value, from 0 to 1: 1 or
    /// 0 for a key or button, the deflection for half a stick axis. The
    /// state stays as set until it is set again. When `held` changes, `action_pressed`
    /// or `action_released` is queued for every entity, to be delivered in
    /// the next step.
    ///
    /// An action that becomes held and is released again before the next
    /// step still counts as held, with the value it was pressed with, for
    /// that one step: it is released when the step ends, and
    /// `action_released` is delivered in the step after.
    ///
    /// Refused, with nothing changed, for a player that is not there, an
    /// action `game.ron` does not declare and a value that is not from 0 to
    /// 1, which no input device gives.
    pub fn set_player_action(
        &mut self,
        player: PlayerId,
        action: &str,
        held: bool,
        value: f64,
    ) -> Result<(), String> {
        if !self.defs.settings.actions.contains_key(action) {
            return Err(format!(
                "input action `{action}` is not declared: add it to `actions` in game.ron"
            ));
        }
        // Written so that a NaN is refused too.
        if !(0.0..=1.0).contains(&value) {
            return Err(format!(
                "input action `{action}` was given the value {value}, and an input value is from 0 to 1"
            ));
        }
        let Some(state) = self.state.players.get_mut(&player) else {
            return Err(format!("there is no player {player}"));
        };
        let state = state.actions.entry(action.to_string()).or_default();
        let event = if held {
            state.release = None;
            state.value = value;
            let pressed = !std::mem::replace(&mut state.held, true);
            state.fresh |= pressed;
            pressed.then_some(ACTION_PRESSED)
        } else if state.held && state.fresh {
            // No step has seen it held yet: the release waits for one.
            state.release = Some(value);
            None
        } else {
            state.value = value;
            std::mem::replace(&mut state.held, false).then_some(ACTION_RELEASED)
        };
        if let Some(event) = event {
            self.action_event(event, action, player);
        }
        Ok(())
    }

    /// Release an input action set by a controller script, immediately clearing
    /// it even if no step has run since it was pressed. No-op if the player or
    /// action is absent or already released.
    pub(crate) fn release_script_action(&mut self, player: PlayerId, action: &str) {
        let Some(state) = self.state.players.get_mut(&player) else {
            return;
        };
        let Some(entry) = state.actions.get_mut(action) else {
            return;
        };
        if !entry.held {
            entry.value = 0.0;
            entry.release = None;
            return;
        }
        entry.fresh = false;
        entry.release = None;
        let _ = self.set_player_action(player, action, false, 0.0);
    }

    /// End the step for input: every action held during it has now been
    /// seen held, and one that was released before the step is released.
    pub(crate) fn finish_taps(&mut self) {
        let mut released = Vec::new();
        for (player, state) in &mut self.state.players {
            for (name, action) in &mut state.actions {
                action.fresh = false;
                if let Some(value) = action.release.take() {
                    action.held = false;
                    action.value = value;
                    released.push((*player, name.clone()));
                }
            }
        }
        for (player, action) in released {
            self.action_event(ACTION_RELEASED, &action, player);
        }
    }

    pub(crate) fn action_event(&mut self, event: &str, action: &str, player: PlayerId) {
        if self.defs.handled(event, self.role) {
            let payload = vec![
                Value::Str(action.to_string()),
                Value::Int(i64::from(player.0)),
            ];
            self.enqueue(event, Target::Broadcast, payload, None);
        }
    }

    /// Queue `player_joined` or `player_left` for every entity.
    pub(crate) fn announce(&mut self, event: &str, player: PlayerId) {
        if self.defs.handled(event, self.role) {
            let payload = vec![Value::Int(i64::from(player.0))];
            self.enqueue(event, Target::Broadcast, payload, None);
        }
    }
}
