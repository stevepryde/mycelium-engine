# Multiplayer

One game, three roles. You write the game once against the world, and the
role a process runs in decides which parts of it that process performs. A
standalone game becomes a networked one by marking behaviour sides and
replicated components where it needs them, and often it needs neither: Pong
(`examples/pong`) needed no mark at all, only a few lines saying which
player steers which paddle and that the ball waits for a player.

## Roles

| Role | Started as | Runs | World | Players |
| --- | --- | --- | --- | --- |
| `standalone` | the client shell, no `--connect` | every behaviour, the engine systems; draws | its own | one, the local player, 1 |
| `server` | the server shell, `--port <n>` | every behaviour but `presentation` ones, the engine systems; no window, no GPU | its own, sent to its clients | one for each client that has joined |
| `client` | the client shell, `--connect <host[:port]>` | `presentation` and `any` behaviours; draws | a copy of the server's | its own |

- **The server decides everything.** Game logic runs there: movement,
  collision, timers and every unmarked behaviour. A client sends only its
  player's input actions and draws the state the server sends back.
- One client build plays alone or joins a server: `--connect` (in a
  browser, `?connect=` in the page address) makes it a client, and without
  it the same executable runs standalone. Addresses and ports are never in
  `game/`.
- Every process loads the same `game/`. Under the dev host every running
  process reloads every save.

## Sides

A behaviour says where it runs with `side(..)` at the top of its script,
beside `components(..)`:

| Side | Means | Runs in |
| --- | --- | --- |
| `side("authority")`, or nothing | it decides what happens | standalone, server |
| `side("presentation")` | it only shows what happened | standalone, client |
| `side("any")` | neither | every role |

- **Leave game logic unmarked.** An unmarked behaviour runs only where the
  world has authority, so a forgotten mark cannot make a client fight the
  server. Pong's `paddle`, `ball` and `scoreboard` are unmarked.
- An entity has the same behaviours in every role; the role decides which
  of them run, handlers and answers both. An ask whose answerer does not
  run in this role returns the ask's default.
- `describe_game` lists each behaviour's `side`. Saving the script reloads
  its side with it.
- **Only an unmarked behaviour changes what is replicated.** A
  `presentation` or `any` behaviour may change only components that are not
  replicated (below); it cannot `spawn`, `spawn_child`, `remove` or
  `load_scene` either. It is refused in every role, standalone included, so
  what a client would refuse fails wherever the behaviour runs, a game test
  among them. The built-in 2D and 3D drawing components are replicated,
  so this behaviour fails standalone and on a client alike (it does not
  run on a server):

  ```nybl
  // game/fx/blink.behaviour.nybl (not part of Pong)
  side("presentation")
  components("rect")

  pub fn on_tick(me, event) {
      me.rect.color = "#ffffff"
      return me
  }
  ```

  ```text
  error game/fx/blink.behaviour.nybl:4: `on_tick` changed `rect`, which is replicated: only a behaviour that needs authority changes it, and `blink` states another side. Change a component that is not replicated
  ```

  Everything visible is decided by unmarked behaviours, which run where the
  world has authority. `presentation` and `any` behaviours can keep state
  of their own in components that are not replicated, read replicated
  state, send game events, answer asks and `print`.

## Replicated state

A server sends its clients:

- every entity: that it exists, its parent and its behaviours;
- the values of replicated components: the engine's `transform`, `rect`,
  `circle`, `sprite`, `text`, `camera`, `audio_listener`, `audio_source3d`
  and 3D components, and a game's own components declared `replicated: true`;
- one-shot sound cues queued during the step with `play_sound` and
  `play_sound_at` (topic `audio`), sent to joined clients only;
- the root, the scene and its prefab's name, and the tick.

Nothing else crosses: not other components, not events, not the random
stream, not input, not which prefab an entity was built from. The engine's
`motion`, `collider` and `timer` are not replicated, and their systems run
only standalone and on a server.

So **a client draws an unmarked game correctly**: what it draws is
replicated. Pong's score shows on every client because the scoreboard's
handler writes it into `text` components, which are replicated; the
`scoreboard` component itself stays on the server.

Mark a game component `replicated: true` only when a behaviour running on a
client reads it:

```ron
// A scoreboard a client-side behaviour reads (not part of Pong).
(
    description: "Points in the current match, the points needed to win, and whether it is over.",
    replicated: true,
    fields: (
        left: (type: Int),
        right: (type: Int),
        target: (type: Int, default: 5),
        over: (type: Bool),
    ),
)
```

On a client an entity holds its replicated components and, with default
values, the components that are not replicated and that its behaviours
running there declare. Those are the client's own and keep their values
through what the server sends. Any other component is not there: `get`
returns `none` and `find` does not list the entity. In Pong, `find("paddle")`
on a client is empty; `find("rect")` lists the paddles. `query_entities` on
a client shows `prefab: null`. Read game state on the server process.

`describe_game` shows `"replicated": true` on every replicated component,
the engine's included. Marking or unmarking a component, or changing the
fields of a replicated one, sends every client a fresh snapshot.

## Players and input

- **Players are numbered from 1.** Standalone has one, the local player,
  player 1. A server has one per connection; a player that joins takes the
  lowest free number. A client knows only its own. `players()` lists them,
  ascending.
- A number belongs to a connection, not a person: a client that reconnects
  joins again and may get another number.
- `player_joined` and `player_left` go to every entity, with the number in
  `event.player`. Standalone queues player 1's `player_joined` when the
  game loads, so the start scene hears it in the first step. A joining
  player is in `players()` before its `player_joined` is delivered. A
  player that leaves first releases every action it holds, each with its
  `action_released`. No player joins or leaves on a client.
- `action_pressed` and `action_released` carry the player in
  `event.player` beside `event.action`.
- `action_held(action, player?)` and `action_value(action, player?)` read
  one player's state; a player that is not there holds nothing. Without a
  player, or with `0`, they read every player: held by any, and the
  largest value. Code written for one keyboard therefore keeps working for
  any player's input.
- An input value is 0 to 1: a key is 1, a stick direction its deflection.
  A server skips, and logs once, a client's input for an action `game.ron`
  does not declare or with a value outside 0 to 1; the client stays
  joined.
- **A tap is held for one step**: an action pressed and released between
  two steps counts as held in the next step. This holds for a client's
  input too: `inject_input` with `tap` on a client reaches the server.

A server runs with no players until a client joins. Write rules that hold
then: Pong's ball does not serve while nobody plays.

```nybl
// game/ball/ball.behaviour.nybl
// Serve after the pause, unless the match is over. With no one playing,
// pause again.
pub fn on_timer(me, event) {
    if players().len() == 0 {
        me.timer.running = true
        return me
    }
    // ...the serve, unchanged
}
```

Pong's paddles: alone, one player has both, as at one keyboard; with two,
player 1 steers the left paddle and player 2 the right, each with either
pair of keys, so a networked player need not know which side they are on.
A third player watches. The paddle names its player:

```ron
// game/paddle/paddle.component.ron
(
    description: "A bat. side is -1 for the left bat, 1 for the right; player is the player who steers it when two play.",
    fields: (
        side: (type: Int, default: -1),
        player: (type: Int, default: 1),
        speed: (type: Float, default: 480.0),
    ),
)
```

```ron
// game/main.prefab.ron, the right paddle
(prefab: "paddle", components: (
    transform: (position: (440.0, 0.0)),
    paddle: (side: 1, player: 2),
    rect: (color: "#ff8a65"),
)),
```

```nybl
// game/paddle/paddle.behaviour.nybl
components("transform", "motion", "paddle")

pub fn on_action_pressed(me, event) {
    return steer(me)
}

pub fn on_action_released(me, event) {
    return steer(me)
}

// Who steers which bat changes when a second player comes or goes.
pub fn on_player_joined(me, event) {
    return steer(me)
}

pub fn on_player_left(me, event) {
    return steer(me)
}

// Velocity follows the actions; both directions or neither stops the bat.
// The top and bottom walls block it, so it cannot leave the court. A player
// alone has the whole keyboard: W and S steer the left bat, the arrows the
// right. With two, each steers their own bat with either pair.
fn steer(me) {
    let direction = 0.0
    if players().len() < 2 {
        if me.paddle.side < 0 {
            direction = action_value("left_down") - action_value("left_up")
        } else {
            direction = action_value("right_down") - action_value("right_up")
        }
    } else {
        let p = me.paddle.player
        let down = action_value("left_down", p).max(action_value("right_down", p))
        let up = action_value("left_up", p).max(action_value("right_up", p))
        direction = down - up
    }
    me.motion.velocity = vec2(0.0, direction * me.paddle.speed)
    return me
}
```

The rest of Pong is unchanged. `new_match` needed nothing: the scoreboard
handles `action_pressed` for `new_match` from any player.

## What a client may do

- **What runs:** `presentation` and `any` behaviours. They hear `spawned`
  when an entity appears, `removed` when it goes, `scene_loaded` when the
  scene changes, the local player's `action_pressed` and
  `action_released`, `tick` once per client step, and game events sent on
  that client, which stay there. Engine systems do not run.
- **What it may change:** only components that are not replicated, which
  is all a `presentation` or `any` behaviour may change anywhere (Sides,
  above): a handler that returns `me` with a replicated component changed
  fails, and so do `spawn`, `spawn_child`, `remove`, `load_scene` and `set`
  of a replicated component, at their line. `eval` on a client is refused
  the same: ``eval failed at line 1, nothing changed: `spawn` is refused on
  a client: what exists is for a behaviour that needs authority to
  decide``.
- **Input:** the client's keys, and `inject_input` on it, are its player's
  input on the server.
- **Time:** `tick()` and `time()` are those of the server state it holds.

## The project

A networked project has a server shell beside the client and dev shells:

```text
shells/
  client/      mycelium_engine::run: standalone, or a client with --connect
  server/      mycelium_engine::serve: headless
  dev/         the dev host
```

```toml
# shells/server/Cargo.toml
[package]
name = "server"
version = "0.1.0"
edition = "2024"
publish = false

[features]
editor = ["mycelium-engine/editor"]

[dependencies]
mycelium-engine = { workspace = true, features = ["server"] }
```

```rust
// shells/server/src/main.rs
fn main() {
    if let Err(error) = mycelium_engine::serve("game") {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
```

The `server` feature builds no window or renderer, so the server runs on a
machine with no GPU. `myce.ron` names a role for each:

```ron
// myce.ron
(
    mcp_port: 7811,
    roles: {
        "standalone": (package: "client"),
        // The server and its clients agree on a port in their arguments.
        "server": (package: "server", args: ["--port", "7813"]),
        "client": (package: "client", args: ["--connect", "127.0.0.1:7813"]),
        // The client shell in a browser page (topic `workflow`).
        "web": (package: "client", browser: true),
        "web-client": (package: "client", browser: true, args: ["--connect", "127.0.0.1:7813"]),
    },
)
```

- `myce new` writes these five roles; the game port is 1000 above the MCP
  port.
- The server listens for UDP and WebSocket on one port number, on every
  IPv4 interface: `--port <n>`, 7777 without it, any free port with
  `--port 0`. `serve` takes no other argument.
- `--connect <host[:port]>` (port 7777 when none is given) connects a
  native client over UDP; `--connect ws://host:port` over WebSocket. `run`
  ignores any other argument, since launchers add their own; `--connect`
  with no address after it is an error.
- In a browser, `?connect=<host[:port]>` in the page address makes the page
  a client over WebSocket (`wss://` on an `https:` page); the value may
  also be a percent-encoded `ws://` or `wss://` URL. Without it the page
  runs standalone. Native WebSocket has no TLS: TLS ends at the deployment
  edge.
- A server takes at most 24 UDP and 32 WebSocket connections.
- A change to `myce.ron` needs the dev host restarted; a change to a shell
  needs `restart_process`.

## Running it under the dev host

```text
start_process {"role": "server"}     -> server-1
start_process {"role": "client"}     -> client-1, player 1
start_process {"role": "client"}     -> client-2, player 2
```

Each starts beside those already running. `start_process {"role":
"web-client"}` adds a client in a browser page (`web-client-1`), which
joins over WebSocket and takes every client tool as a native client does.
With several processes running,
**pass `process` to every game tool**: without it the call fails with
`several processes are running (client-1, client-2, server-1); pass
`process``.

`scene_info` gives each process's `role` and `players`; on a client, also
its `connection`:

```text
server-1   "role": "server",  "players": [1, 2]
client-1   "role": "client",  "players": [1], "connection": "Joined 127.0.0.1:7813 as player 1"
client-2   "role": "client",  "players": [2], "connection": "Joined 127.0.0.1:7813 as player 2"
```

Checking a networked rule, as for Pong:

1. `block_real_input` on each client, so a person's keys do not mix in.
2. `inject_input` on `client-1` (`right_up`, `press`, later `release`):
   player 1's input.
3. `inspect_entity` or `eval` on `server-1` for the state: the left
   paddle's `transform.position.y` went to -217. A client holds only
   replicated components, so read game components on the server.
4. `screenshot` on `client-2`: the other player sees the left paddle at the
   top.
5. Save an edit under `game/`, then `reload_status` on each process: each
   lists the save in `last_reload`. On a client an edited prefab changes no
   entity itself; the server's reload changes them and the client draws the
   result.
6. `stop_process` a client: it is killed, so its player leaves when the
   server notices it stopped answering, 10 s later over UDP. The server's
   `read_logs` shows `player 2 left (connection 2): the client stopped
   answering`. A client whose window closes, or that quits, leaves at once:
   `the client closed the connection`.

`pause` and `step` on the server stop and advance the match for every
client; a paused server still sends, so clients show each step and what a
tool changed. `restore_world` on the server puts the world back and keeps
its players: each stays joined, holding what it holds now, and the clients
are sent the restored state. A snapshot taken with other players than are
joined now is refused, with both named. `run_tests` works on any process. The server's `read_logs`
has one line per join, leave and refusal.

Tools a role refuses, with an error saying which process to call instead:

| Role | Refuses | Because |
| --- | --- | --- |
| server | `screenshot`, `inject_input`, `block_real_input` | it has no window or input |
| client | `pause`, `resume`, `step`, `load_scene`, `spawn_prefab`, `restore_world` | they change the server's world |

On a client, `block_real_input` with `blocked: false` gives the controls
back, since `resume` is refused there. `eval` on a client reads its copy
and may change only what is not replicated.

## When a client is not joined

A client that has not joined shows why in the middle of its canvas, over
whatever it last drew: `Connecting to <address>` at first, then the reason
it is not connected. It tries again every two seconds and joins without a
restart once the server is there. `screenshot` shows the message,
`scene_info`'s `connection` holds it, and each change is logged once:

```text
[info] Joined 127.0.0.1:7813 as player 1
[info] Not connected to 127.0.0.1:7813: The server stopped answering.
```

A client's hello carries the engine's wire protocol version and a hash of
the game's content (every file in `game/` but `*.test.nybl`). The server
refuses a mismatch with a reason the client shows: `This game's files differ
from the server's. Play with the same version of the game as the server.`,
or for another engine version which side runs the older one. Under the dev
host every process reloads the same files, so a client that reloads a
moment before the server joins on its next attempt.

## Testing networked rules

Game tests run headless in standalone worlds: every behaviour runs,
whatever its side, and player 1 is there, whose `player_joined` the first
`step` delivers. Add players to test networked rules:

| Function | Does |
| --- | --- |
| `join_player() -> Int` | Adds a player, as a connection does, and returns its number. |
| `leave_player(player)` | Removes a player, as a closed connection does: its actions are released, then `player_left`. |
| `set_action(action, held, value?, player?)` | Sets one player's action; `player` defaults to 1. Give `value` (1.0 held, 0.0 released) to name a player. |

```nybl
// game/paddle/paddle.test.nybl
pub fn test_two_players_each_steer_their_own_paddle_with_either_keys() {
    load_scene("main")
    let left = paddle_on(-1)
    let right = paddle_on(1)
    let second = join_player()
    assert_eq(second, 2)
    set_action("right_up", true, 1.0, 1)
    step(15)
    assert_near(get(left, "transform").position.y, -120.0, 0.01)
    assert_eq(get(right, "transform").position.y, 0.0)
    set_action("right_up", false, 0.0, 1)
    set_action("left_down", true, 1.0, 2)
    step(15)
    assert_near(get(right, "transform").position.y, 120.0, 0.01)
    assert_near(get(left, "transform").position.y, -120.0, 0.01)
}

pub fn test_when_one_of_two_leaves_the_other_has_the_whole_keyboard() {
    load_scene("main")
    let left = paddle_on(-1)
    let right = paddle_on(1)
    join_player()
    set_action("right_down", true, 1.0, 2)
    set_action("right_up", true, 1.0, 1)
    step(15)
    assert_near(get(right, "transform").position.y, 120.0, 0.01)
    assert_near(get(left, "transform").position.y, -120.0, 0.01)
    // Player 2 goes: their bat stops, and player 1's up arrow steers the
    // right bat again.
    leave_player(2)
    step(15)
    assert_near(get(left, "transform").position.y, -120.0, 0.01)
    assert_near(get(right, "transform").position.y, 0.0, 0.01)
}
```

```nybl
// game/match/scoring.test.nybl
pub fn test_the_ball_waits_for_a_player_before_serving() {
    load_scene("main")
    let ball = find("ball")[0]
    leave_player(1)
    // No serve after the pause, nor after many more, and so no points.
    step(65)
    assert_eq(get(ball, "motion").velocity, vec2(0.0, 0.0))
    step(600)
    assert_eq(get(ball, "motion").velocity, vec2(0.0, 0.0))
    assert_eq(get(board(), "scoreboard").left + get(board(), "scoreboard").right, 0)
    // Served within a pause of someone joining.
    join_player()
    step(65)
    assert(get(ball, "motion").velocity.x != 0.0, "served")
}
```

A `presentation` or `any` behaviour is refused in a test world what it is
refused on a client, so a game test catches one that changes replicated
state: the handler fails, the test's assertion on what it should have done
does not hold, and the report is in the test's `diagnostics`.

## Exporting a server

`export` with target `server` (or `myce export server`) builds the `server`
role's package in release mode without `editor`. `export/server/` holds the
executable, `<project>-server`, and `game.bundle`; it needs no GPU, window
or project directory:

```sh
./pong-server --port 7813
```

Clients built with `export` `native` join with `--connect <host>:7813`;
the `web` export joins with `?connect=<host>:7813` in its page address.
Server and clients must ship the same `game/`, or the server refuses them.

## Limits

- **No prediction.** A client draws the server's state as it arrives,
  moving each thing to its new place over one step. Your own paddle moves
  when the server says so, a round trip after the key.
- **Intent is input actions only.** A client sends its player's actions
  and nothing else: no events, no values. Anything a player chooses must be
  an action declared in `game.ron`.
- **No events to clients.** Game events sent on the server stay there. What
  a client must see goes through replicated components.
- **No client-only entities**, and client-side behaviours cannot change
  drawn components: there are no client-side visual effects.
- **No per-client view.** Every client draws the same world with the same
  camera (the lowest-id `camera`); a camera cannot follow the local player.
- **Replicated state must fit one 4 MiB message.** A server whose snapshot
  is larger disconnects the client it was for.
- **A browser tab left in the background long enough rejoins as a new
  player.** It runs about once a second there; sent more than it can hold
  meanwhile, it is disconnected, and joins again with another number.
- No rooms, matchmaking, accounts or saved state on the server.
