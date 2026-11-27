//! A server and its clients over real loopback sockets: the server's host
//! on a thread of its own, as `serve` runs it, and each client a `Game`
//! driven headless.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mycelium_client::Headless;
use mycelium_core::{MemorySource, Value, World};
use mycelium_editor::{Content, Event, GameMessage, Request, ToolOutcome};
use mycelium_server::{Host, Stepping};
use serde_json::{Value as Json, json};

use crate::client::Game;
use crate::server::Server;

/// A court where each player that joins gets a paddle, and `up` moves the
/// paddle of the player who pressed it. A ball crosses it, five units a
/// step.
const COURT: &[(&str, &str)] = &[
    (
        "game.ron",
        r##"(start_scene: "court", tick_rate: 60, background: "#ffffff", actions: (up: ["ArrowUp"]))"##,
    ),
    ("court.component.ron", "(fields: (joined: (type: Int)))"),
    (
        "court.prefab.ron",
        r#"(behaviours: ["court"], children: [(prefab: "ball")])"#,
    ),
    (
        "ball.prefab.ron",
        r##"(components: (transform: (), circle: (radius: 4.0, color: "#ffffff")), behaviours: ["ball"])"##,
    ),
    (
        "ball.behaviour.nybl",
        "components(\"transform\")\n\npub fn on_tick(me, event) {\n    let position = me.transform.position\n    position.x += 5.0\n    me.transform.position = position\n    return me\n}\n",
    ),
    (
        "court.behaviour.nybl",
        "components(\"court\")\n\npub fn on_player_joined(me, event) {\n    me.court.joined = me.court.joined + 1\n    spawn(\"paddle\", {\"paddle\": {\"owner\": event.player}})\n    return me\n}\n",
    ),
    (
        "paddle.component.ron",
        "(replicated: true, fields: (owner: (type: Int), taps: (type: Int)))",
    ),
    (
        "paddle.prefab.ron",
        r##"(components: (transform: (), paddle: (), rect: (size: (20.0, 80.0), color: "#ffffff")), behaviours: ["paddle"])"##,
    ),
    (
        "paddle.behaviour.nybl",
        "components(\"paddle\", \"transform\")\n\npub fn on_action_pressed(me, event) {\n    if event.action == \"up\" {\n        if event.player == me.paddle.owner {\n            me.paddle.taps = me.paddle.taps + 1\n            let position = me.transform.position\n            position.y -= 10.0\n            me.transform.position = position\n        }\n    }\n    return me\n}\n",
    ),
];

fn memory(files: &[(&str, &str)]) -> Arc<MemorySource> {
    let source = files
        .iter()
        .fold(MemorySource::new(), |source, (path, text)| {
            source.with(path, *text)
        });
    Arc::new(source)
}

/// Each paddle's owner, taps and height, by owner.
type Paddles = Vec<(i64, i64, f64)>;

fn paddles(world: &World) -> Paddles {
    let int = |id, field| match world.field(id, "paddle", field) {
        Some(Value::Int(value)) => *value,
        other => panic!("paddle.{field} is {other:?}"),
    };
    let mut paddles: Paddles = world
        .entities_with(&["paddle"])
        .map(|id| {
            let height = world.transform(id).expect("a transform").position.y;
            (int(id, "owner"), int(id, "taps"), f64::from(height))
        })
        .collect();
    paddles.sort_by(|a, b| a.partial_cmp(b).unwrap());
    paddles
}

/// The server's host with tool calls arriving from the test's thread.
struct Hosted {
    server: Server,
    requests: Receiver<Request>,
    stop: Arc<AtomicBool>,
}

impl Host for Hosted {
    fn wake(&mut self) -> Option<Stepping> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        for request in self.requests.try_iter() {
            let inbox = &mut self.server.process.tools.inbox;
            inbox.push_back(Event::Request(request));
        }
        self.server.wake()
    }

    fn step(&mut self) {
        self.server.step();
    }
}

/// A server of `COURT`, running at its tick rate.
struct Running {
    port: u16,
    requests: Sender<Request>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Paddles>>,
}

impl Running {
    /// On a free port.
    fn start() -> Self {
        Self::start_on(0)
    }

    /// On `port`, once it can be listened on.
    fn start_on(port: u16) -> Self {
        let (port_known, known) = mpsc::channel();
        let (requests, received) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        // A world stays on the thread that made it.
        let thread = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let listener = loop {
                match mycelium_net::listen(port) {
                    Ok(listener) => break listener,
                    // A server that has just stopped may still hold it.
                    Err(error) => assert!(Instant::now() < deadline, "{error}"),
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            port_known.send(listener.port()).unwrap();
            let mut server = Server::new(memory(COURT), "game/".to_string(), 7, listener);
            server.process.collected = Some(Vec::new());
            let mut hosted = Hosted {
                server,
                requests: received,
                stop: stopped,
            };
            mycelium_server::run(60.0, &mut hosted);
            let reports = hosted.server.process.collected.as_ref().unwrap();
            assert!(reports.is_empty(), "{reports:?}");
            paddles(&hosted.server.process.world)
        });
        Self {
            port: known.recv().expect("the server started"),
            requests,
            stop,
            thread: Some(thread),
        }
    }

    /// Call a tool on the server, as the dev host does.
    fn call(&self, tool: &str, args: Json) -> ToolOutcome {
        let (request, answer) = Request::local(tool, args);
        self.requests.send(request).unwrap();
        match answer.recv_timeout(Duration::from_secs(30)) {
            Ok(GameMessage::Response { outcome, .. }) => outcome,
            other => panic!("{tool} on the server: {other:?}"),
        }
    }

    /// Stop the server and take the paddles it ended with.
    fn finish(mut self) -> Paddles {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().expect("the server ran")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// A client process: the engine's game and the headless client driving it.
struct Player {
    game: Game,
    client: Headless,
    turned: Instant,
}

impl Player {
    fn connect(files: &[(&str, &str)], address: &str, client: fn(&Game) -> Headless) -> Self {
        let mut game = Game::new(memory(files), "game/".to_string(), 7, Some(address));
        game.process.collected = Some(Vec::new());
        Self {
            client: client(&game),
            game,
            turned: Instant::now(),
        }
    }

    /// One frame, after the time that has really passed.
    fn turn(&mut self) {
        let now = Instant::now();
        self.client.advance(&mut self.game, now - self.turned);
        self.turned = now;
    }

    fn world(&self) -> &World {
        &self.game.process.world
    }

    /// What the client shows instead of the game, if it has not joined.
    fn message(&self) -> Option<String> {
        self.game.remote.as_ref().unwrap().message()
    }

    /// The player number the server gave this client.
    fn number(&self) -> i64 {
        assert_eq!(self.message(), None, "joined");
        i64::from(self.world().local_player().expect("a player").0)
    }

    /// Call a tool on this client, as the dev host does.
    fn call(&mut self, tool: &str, args: Json) -> ToolOutcome {
        let (request, answer) = Request::local(tool, args);
        let inbox = &mut self.game.process.tools.inbox;
        inbox.push_back(Event::Request(request));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.turn();
            if let Ok(GameMessage::Response { outcome, .. }) = answer.try_recv() {
                return outcome;
            }
            assert!(Instant::now() < deadline, "{tool} was not answered");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn without_gpu(game: &Game) -> Headless {
    Headless::without_gpu(&game.config)
}

/// Run every client's frames until `done`.
fn until(players: &mut [Player], what: &str, done: impl Fn(&[Player]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(players) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        players.iter_mut().for_each(Player::turn);
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Run every client's frames for a while.
fn run_for(players: &mut [Player], time: Duration) {
    let end = Instant::now() + time;
    until(players, "time to pass", |_| Instant::now() >= end);
}

fn text(outcome: ToolOutcome) -> String {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(Content::Text { text }) => text,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

/// NET-7: a native client over UDP and one over WebSocket share a session.
#[test]
fn two_clients_over_udp_and_websocket_each_move_their_own_paddle_on_the_server() {
    let server = Running::start();
    let port = server.port;
    let mut players = [
        Player::connect(COURT, &format!("127.0.0.1:{port}"), without_gpu),
        Player::connect(COURT, &format!("ws://127.0.0.1:{port}"), without_gpu),
    ];
    until(&mut players, "both to join and see both paddles", |all| {
        all.iter()
            .all(|player| player.message().is_none() && paddles(player.world()).len() == 2)
    });
    let numbers = [players[0].number(), players[1].number()];
    assert_ne!(numbers[0], numbers[1], "each client is its own player");

    // Each client taps `up`: three times over UDP, five over WebSocket.
    for (index, taps) in [(0, 3), (1, 5)] {
        for tap in 1..=taps {
            players[index].client.input().inject_tap("up");
            let owner = numbers[index];
            until(
                &mut players,
                "the tap to come back from the server",
                |all| {
                    paddles(all[index].world())
                        .iter()
                        .any(|paddle| paddle.0 == owner && paddle.1 == tap)
                },
            );
            // The release has its own step before the next press.
            run_for(&mut players, Duration::from_millis(60));
        }
    }
    let mut expected: Paddles = vec![(numbers[0], 3, -30.0), (numbers[1], 5, -50.0)];
    expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
    until(&mut players, "both clients to hold both paddles", |all| {
        all.iter().all(|player| paddles(player.world()) == expected)
    });
    for player in &players {
        let reports = player.game.process.collected.as_ref().unwrap();
        let problems: Vec<_> = reports
            .iter()
            .filter(|report| report.kind != mycelium_core::DiagnosticKind::Log)
            .collect();
        assert!(problems.is_empty(), "{problems:?}");
    }
    assert_eq!(server.finish(), expected, "the server decided it");
}

/// NET-8: a client with other content is told why it cannot join.
#[test]
fn a_client_whose_content_differs_shows_the_servers_reason() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut other = COURT.to_vec();
    other.push(("extra.component.ron", "(fields: (more: (type: Int)))"));
    // Drawn when this machine has a GPU.
    let gpu = Headless::new(&Game::new(memory(COURT), "game/".into(), 7, None).config).is_ok();
    let client = if gpu {
        |game: &Game| Headless::new(&game.config).unwrap()
    } else {
        without_gpu
    };
    let mut players = [
        Player::connect(&other, &address, client),
        Player::connect(COURT, &address, client),
    ];
    until(&mut players, "one refused and one joined", |all| {
        let refused = all[0].message();
        refused.is_some_and(|message| !message.starts_with("Connecting"))
            && all[1].message().is_none()
    });
    let message = players[0].message().unwrap();
    assert!(
        message.contains("files differ from the server's"),
        "{message}"
    );
    let reports = players[0].game.process.collected.as_ref().unwrap();
    assert!(
        reports
            .iter()
            .any(|report| report.message.contains("files differ from the server's")),
        "the reason is logged: {reports:?}"
    );
    assert_eq!(paddles(players[0].world()), Vec::new(), "it holds no state");

    if !gpu {
        eprintln!("not drawn, no GPU");
        return;
    }
    // The canvas is white and so is the paddle: only the message is dark.
    run_for(&mut players, Duration::from_millis(50));
    let dark = |player: &Player| {
        let capture = player.client.capture().unwrap();
        (0..capture.height)
            .filter(|y| capture.pixel(capture.width / 2, *y).unwrap()[0] < 128)
            .count()
    };
    assert!(
        dark(&players[0]) > 0,
        "the message is drawn over the canvas"
    );
    assert_eq!(dark(&players[1]), 0, "nothing is drawn over a joined game");
}

#[test]
fn a_client_refuses_the_tools_that_change_the_servers_world_and_answers_the_rest() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to see its paddle", |all| {
        paddles(all[0].world()).len() == 1
    });
    let player = &mut players[0];
    let number = player.number();

    for (tool, args) in [
        ("pause", json!({})),
        ("resume", json!({})),
        ("step", json!({})),
        ("play_script", json!({ "code": "stop()", "ticks": 1 })),
        ("load_scene", json!({ "scene": "court" })),
        ("spawn_prefab", json!({ "prefab": "paddle" })),
        ("restore_world", json!({})),
    ] {
        match player.call(tool, args) {
            ToolOutcome::Error { message } => {
                assert!(message.contains("on the server process"), "{message}");
            }
            other => panic!("{tool}: {other:?}"),
        }
    }
    assert_eq!(paddles(player.world()).len(), 1, "nothing changed");

    let info: Json = serde_json::from_str(&text(player.call("scene_info", json!({})))).unwrap();
    assert_eq!(info["role"], json!("client"), "{info}");
    assert_eq!(info["players"], json!([number]), "{info}");
    let connection = info["connection"].as_str().unwrap();
    assert!(connection.contains("Joined"), "{info}");
    assert!(connection.contains(&address), "{info}");
    let found: Json = serde_json::from_str(&text(
        player.call("query_entities", json!({ "component": "paddle" })),
    ))
    .unwrap();
    assert_eq!(found["total"], json!(1), "{found}");
    let evaluated: Json =
        serde_json::from_str(&text(player.call("eval", json!({ "code": "players()" })))).unwrap();
    assert_eq!(evaluated["value"], json!([number]), "{evaluated}");

    // The server's own `scene_info` counts the client.
    let info: Json = serde_json::from_str(&text(server.call("scene_info", json!({})))).unwrap();
    assert_eq!(info["players"], json!([number]), "{info}");
}

/// A paused server takes no step, and still welcomes a client and sends it
/// what a tool changes.
#[test]
fn a_paused_server_welcomes_a_client_and_sends_it_what_a_tool_changes() {
    let server = Running::start();
    text(server.call("pause", json!({})));
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to join", |all| {
        all[0].message().is_none()
    });
    run_for(&mut players, Duration::from_millis(100));
    assert_eq!(
        paddles(players[0].world()),
        Vec::new(),
        "no step ran, so the court has not heard of the player"
    );

    text(server.call("spawn_prefab", json!({ "prefab": "paddle" })));
    until(
        &mut players,
        "the spawned paddle to reach the client",
        |all| paddles(all[0].world()).len() == 1,
    );
    assert_eq!(server.finish().len(), 1);
}

/// D-40: a client that loses its server joins the one that takes its place,
/// and draws that server's state where it is, not sliding there from where
/// the lost one left things.
#[test]
fn a_client_joins_a_restarted_server_and_draws_its_state_where_it_is() {
    let ball = |player: &Player| {
        let world = player.world();
        let id = world.entities_with(&["circle"]).next()?;
        Some((id, world.transform(id)?.position.x))
    };
    let server = Running::start();
    let port = server.port;
    // WebSocket: a closed TCP connection is noticed at once.
    let address = format!("ws://127.0.0.1:{port}");
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the ball to cross some of the court", |all| {
        ball(&all[0]).is_some_and(|(_, x)| x > 100.0)
    });
    let (_, far) = ball(&players[0]).unwrap();
    server.finish();
    until(&mut players, "the client to notice", |all| {
        all[0].message().is_some()
    });

    let _server = Running::start_on(port);
    let player = &mut players[0];
    let deadline = Instant::now() + Duration::from_secs(30);
    // The frame in which the new server's ball arrives.
    let (id, near) = loop {
        assert!(Instant::now() < deadline, "the client did not join again");
        player.turn();
        match ball(player) {
            Some(ball) if player.message().is_none() => break ball,
            _ => std::thread::sleep(Duration::from_millis(2)),
        }
    };
    assert_ne!(near, far, "the new server's ball is somewhere else");
    let drawn_from = player.game.drawing.placed(player.world(), id, 0.0);
    assert_eq!(drawn_from.position.x, near, "not drawn from {far}");
}

/// A native client whose run ends leaves the server at once, over UDP
/// too, rather than after the server's 10 s timeout: macOS's Quit (Cmd+Q)
/// ends the process from inside the event loop, without dropping the game,
/// so the end of the run closes the connection.
#[test]
fn a_client_whose_run_ends_leaves_the_server_at_once() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to join", |all| {
        all[0].message().is_none()
    });
    let joined = |server: &Running| {
        let info: Json = serde_json::from_str(&text(server.call("scene_info", json!({})))).unwrap();
        info["players"].as_array().unwrap().len()
    };
    assert_eq!(joined(&server), 1);

    mycelium_client::App::exit(&mut players[0].game);
    let ended = Instant::now();
    while joined(&server) == 1 {
        assert!(
            ended.elapsed() < Duration::from_secs(2),
            "the server still has the player"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_servers_address_comes_from_the_arguments() {
    let server = |args: &[&str]| crate::client::server(args.iter().map(|arg| arg.to_string()));
    assert_eq!(server(&[]), Ok(None), "standalone");
    assert_eq!(
        server(&["--connect", "play.example.com:9001"]),
        Ok(Some("play.example.com:9001".to_string()))
    );
    // A launcher's own arguments are not the game's to refuse: macOS adds
    // a process serial number, a debugger its flags.
    assert_eq!(server(&["-psn_0_12345", "--verbose"]), Ok(None));
    assert_eq!(
        server(&["-psn_0_12345", "--connect", "10.0.0.2", "play.example.com"]),
        Ok(Some("10.0.0.2".to_string()))
    );
    let refused = server(&["--verbose", "--connect"]).expect_err("refused");
    assert!(refused.contains("--connect"), "{refused}");
}

/// D-38: a server's players are its connections. `restore_world` there
/// refuses a snapshot taken with other players, saying who, and through
/// one it restores the client stays joined and its input still arrives.
#[test]
fn a_server_keeps_its_clients_through_restore_world() {
    let server = Running::start();
    text(server.call("snapshot_world", json!({ "name": "empty" })));
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to see its paddle", |all| {
        paddles(all[0].world()).len() == 1
    });
    let number = players[0].number();
    let tap = |players: &mut [Player], taps: i64| {
        players[0].client.input().inject_tap("up");
        until(players, "the tap to come back from the server", |all| {
            paddles(all[0].world()) == [(number, taps, -10.0 * taps as f64)]
        });
        // The release has its own step.
        run_for(players, Duration::from_millis(60));
    };

    match server.call("restore_world", json!({ "snapshot": "empty" })) {
        ToolOutcome::Error { message } => {
            assert!(message.contains("no player joined"), "{message}");
            assert!(
                message.contains(&format!("player {number} is")),
                "{message}"
            );
            assert!(message.contains("unchanged"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    tap(&mut players, 1);

    text(server.call("snapshot_world", json!({ "name": "one tap" })));
    tap(&mut players, 2);
    text(server.call("restore_world", json!({ "snapshot": "one tap" })));
    until(
        &mut players,
        "the restored paddle to reach the client",
        |all| paddles(all[0].world()) == [(number, 1, -10.0)],
    );
    assert_eq!(players[0].message(), None, "still joined");
    tap(&mut players, 2);
    let info: Json = serde_json::from_str(&text(server.call("scene_info", json!({})))).unwrap();
    assert_eq!(info["players"], json!([number]), "{info}");
    assert_eq!(server.finish(), [(number, 2, -20.0)]);
}

/// On a client `resume` is the server's and is refused, so the answer of
/// `block_real_input` there names the one way the block is lifted, and
/// that way lifts it.
#[test]
fn a_client_is_told_how_its_blocked_input_is_given_back() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to join", |all| {
        all[0].message().is_none()
    });
    let player = &mut players[0];
    let told = text(player.call("block_real_input", json!({})));
    assert!(player.client.input().real_blocked());
    assert!(told.contains("`blocked: false`"), "{told}");
    assert!(!told.contains("resume"), "{told}");

    match player.call("resume", json!({})) {
        ToolOutcome::Error { message } => {
            assert!(message.contains("on the server process"), "{message}");
            assert!(message.contains("`blocked: false`"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(player.client.input().real_blocked(), "still blocked");
    text(player.call("block_real_input", json!({ "blocked": false })));
    assert!(!player.client.input().real_blocked());
}

/// NET-11: what a server sends is not trusted, and it may say any tick. A
/// client holding the last tick there is still takes its player's input.
#[test]
fn a_client_at_the_last_tick_takes_input() {
    // No server lives to count that far: one is restored there.
    let mut server = World::with_role(7, mycelium_core::Role::Server);
    server.load_project(memory(COURT).as_ref());
    let player = server.join_player().unwrap();
    server.step();
    let mut saved: Json = serde_json::from_str(&server.snapshot()).unwrap();
    saved["tick"] = json!(u64::MAX);
    server.restore(&saved.to_string()).unwrap();
    let state = server.replication_snapshot();

    // A client of no server at all, given that state.
    let mut me = Player::connect(COURT, "127.0.0.1:1", without_gpu);
    let world = &mut me.game.process.world;
    world.begin_session(player).unwrap();
    world.apply_snapshot(&state).unwrap();
    assert_eq!(world.tick(), u64::MAX);
    me.client.input().inject_tap("up");
    me.client.advance(&mut me.game, Duration::from_millis(100));
    assert_eq!(me.world().tick(), u64::MAX);
    assert_eq!(paddles(me.world()).len(), 1);
}

/// Incoming client `ClientMessage::Input` packets (e.g. press/release input
/// from a connected client) must not overwrite actions held by a server-side
/// `play_script` across multiple 4 ms server wakes, and client input must work
/// again once `play_script` finishes.
#[test]
fn server_play_script_ignores_client_input_across_wakes_and_restores_it_after() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to see its paddle", |all| {
        paddles(all[0].world()).len() == 1
    });
    let number = players[0].number();
    // Pause first so no client input can slip in before `play_script` starts.
    text(server.call("pause", json!({})));
    let paused_tick = players[0].world().tick();

    // Send a play_script request on the server without blocking the client loop,
    // so the client sends real `ClientMessage::Input` press+release packets
    // while the script runs across many 4 ms wakes.
    let (request, answer) = Request::local(
        "play_script",
        json!({
            "code": format!(
                r#"
// Burn enough work per tick that 300 ticks span many 4 ms server wakes.
let n = 0
for i in range(0, 200) {{
    n += i
}}
if step == 0 {{
    set_action("up", true, 1.0, {number})
}} else {{
    // If a client Input(up=false) packet overwrote `up` between wakes,
    // `action_held("up")` would drop to false here.
    if !action_held("up", {number}) {{
        stop({{"clobbered_at_step": step}})
    }}
}}
"#
            ),
            "ticks": 300,
        }),
    );
    server.requests.send(request).unwrap();

    // Once the client observes `play_script` advancing ticks, repeatedly toggle
    // `up` during the first half of the run so `ClientMessage::Input` packets
    // (both held=true and held=false) arrive at the server between wakes, then
    // release well before the script ends so no packet races with completion.
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut toggle = false;
    let mut toggled = 0u32;
    let outcome = loop {
        assert!(Instant::now() < deadline, "play_script timed out");
        let tick = players[0].world().tick();
        if tick > paused_tick && tick < paused_tick + 150 {
            toggle = !toggle;
            toggled += 1;
            if toggle {
                players[0].client.input().inject_press("up");
            } else {
                players[0].client.input().inject_release("up");
            }
        } else if toggle {
            toggle = false;
            players[0].client.input().inject_release("up");
        }
        players[0].turn();
        if let Ok(GameMessage::Response { outcome, .. }) = answer.try_recv() {
            break outcome;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(toggled >= 2, "client should have sent input mid-run");

    let result: Json = serde_json::from_str(&text(outcome)).unwrap();
    assert_eq!(result["stopped"], json!(false), "{result}");
    assert_eq!(result["ticks_run"], json!(300), "{result}");
    // Because `up` stayed held continuously from step 0 through step 299 without
    // being clobbered to false and re-pressed, the paddle heard exactly 1 press.
    until(
        &mut players,
        "client to receive the post-script paddle state",
        |all| paddles(all[0].world()) == vec![(number, 1, -10.0)],
    );

    // Resume the server, flush the released state, and confirm client input works again.
    text(server.call("resume", json!({})));
    run_for(&mut players, Duration::from_millis(60));
    players[0].client.input().inject_tap("up");
    until(
        &mut players,
        "client input works again after play_script",
        |all| paddles(all[0].world()) == vec![(number, 2, -20.0)],
    );
    assert_eq!(server.finish(), vec![(number, 2, -20.0)]);
}

/// Issue #60: server-side `play_sound` and `play_sound_at` replicate over
/// `ServerSession`/`ClientSession` and play through the joined client's
/// `AudioPlayer::sync`, while a late-joining client does not replay them.
#[test]
fn server_sound_cues_replicate_and_play_on_joined_clients_but_not_late_joiners() {
    use mycelium_core::SoundCue;

    const AUDIO_GAME: &[(&str, &str)] = &[
        (
            "game.ron",
            r##"(start_scene: "stage", tick_rate: 60, actions: (ring: ["Space"]))"##,
        ),
        (
            "bell.component.ron",
            "(replicated: true, fields: (rings: (type: Int)))",
        ),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (
                        name: "ear",
                        components: (
                            transform3d: (position: (0.0, 0.0, 0.0)),
                            audio_listener: (active: true, volume: 1.0),
                        ),
                    ),
                    (
                        name: "bell",
                        components: (
                            transform3d: (position: (3.0, 0.0, -4.0)),
                            bell: (),
                        ),
                        behaviours: ["bell"],
                    ),
                ],
            )"#,
        ),
        (
            "bell.behaviour.nybl",
            r#"components("bell", "transform3d")

pub fn on_action_pressed(me, event) {
    if event.action == "ring" {
        me.bell.rings += 1
        play_sound("audio/chime.wav", 0.65)
        play_sound_at("audio/boom.wav", me.transform3d.position, 15.0, 0.85)
    }
    return me
}
"#,
        ),
        ("audio/chime.wav", "fake-chime-bytes"),
        ("audio/boom.wav", "fake-boom-bytes"),
    ];

    let (port_known, known) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let server_thread = std::thread::spawn(move || {
        let listener = mycelium_net::listen(0).expect("free port");
        port_known.send(listener.port()).unwrap();
        let mut server = Server::new(memory(AUDIO_GAME), "game/".to_string(), 7, listener);
        server.process.collected = Some(Vec::new());
        let (_tx, received) = mpsc::channel();
        let mut hosted = Hosted {
            server,
            requests: received,
            stop: stopped,
        };
        mycelium_server::run(60.0, &mut hosted);
        let reports = hosted.server.process.collected.as_ref().unwrap();
        assert!(reports.is_empty(), "{reports:?}");
    });
    let port = known.recv().expect("server started");
    let address = format!("127.0.0.1:{port}");

    let mut joined = [Player::connect(AUDIO_GAME, &address, without_gpu)];
    until(&mut joined, "first client to join", |all| {
        all[0].message().is_none() && all[0].world().singleton("bell").is_some()
    });

    // Trigger both play_sound and play_sound_at on the server via client input.
    joined[0].client.input().inject_tap("ring");
    until(
        &mut joined,
        "client AudioPlayer to play both replicated sound cues",
        |all| all[0].game.audio.played_cues().len() >= 2,
    );

    let expected = vec![
        SoundCue {
            clip: "audio/chime.wav".to_string(),
            position: None,
            range: 0.0,
            volume: 0.65,
        },
        SoundCue {
            clip: "audio/boom.wav".to_string(),
            position: Some((3.0, 0.0, -4.0)),
            range: 15.0,
            volume: 0.85,
        },
    ];
    assert_eq!(joined[0].game.audio.played_cues(), expected.as_slice());
    assert!(joined[0].game.audio.engine().has_clip("audio/chime.wav"));
    assert!(joined[0].game.audio.engine().has_clip("audio/boom.wav"));

    // A client joining after the sound fired receives the updated bell.rings
    // state but does NOT replay the historical one-shot sound cues.
    let mut late = [Player::connect(AUDIO_GAME, &address, without_gpu)];
    until(&mut late, "late client to join", |all| {
        all[0].message().is_none()
            && all[0]
                .world()
                .singleton("bell")
                .and_then(|id| all[0].world().field(id, "bell", "rings"))
                == Some(&Value::Int(1))
    });
    run_for(&mut late, Duration::from_millis(80));
    assert!(
        late[0].game.audio.played_cues().is_empty(),
        "late joiner must not replay old one-shot cues: {:?}",
        late[0].game.audio.played_cues()
    );
    assert!(!late[0].game.audio.engine().has_clip("audio/chime.wav"));
    assert!(!late[0].game.audio.engine().has_clip("audio/boom.wav"));

    stop.store(true, Ordering::Relaxed);
    server_thread.join().expect("server stopped cleanly");
}

#[test]
fn shutdown_event_on_udp_client_quits_and_leaves_server_immediately() {
    let server = Running::start();
    let address = format!("127.0.0.1:{}", server.port);
    let mut players = [Player::connect(COURT, &address, without_gpu)];
    until(&mut players, "the client to join", |all| {
        all[0].message().is_none()
    });
    let joined = |server: &Running| {
        let info: Json = serde_json::from_str(&text(server.call("scene_info", json!({})))).unwrap();
        info["players"].as_array().unwrap().len()
    };
    assert_eq!(joined(&server), 1);

    players[0]
        .game
        .process
        .tools
        .inbox
        .push_back(Event::Shutdown);
    players[0].turn();
    assert!(
        players[0].client.quit_requested(),
        "Event::Shutdown should request quit"
    );
    assert!(
        players[0].game.remote.is_none(),
        "Event::Shutdown should drop the remote session cleanly"
    );

    let ended = Instant::now();
    while joined(&server) == 1 {
        assert!(
            ended.elapsed() < Duration::from_secs(2),
            "the server still has the player after Event::Shutdown"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A content source whose files fail to read, simulating permission or I/O errors.
struct UnreadableSource {
    error: String,
}

impl mycelium_core::ContentSource for UnreadableSource {
    fn list(&self) -> Result<Vec<String>, String> {
        Ok(vec!["game.ron".to_string()])
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, String> {
        Err(self.error.clone())
    }
}

#[test]
fn unreadable_content_does_not_hash_as_zeroes_and_surfaces_real_error() {
    // 1. Process::content_hash returns Err (never [0; 32]) on read errors.
    let bad_source: crate::process::Source = Arc::new(UnreadableSource {
        error: "permission denied on game.ron".to_string(),
    });
    let mut process =
        crate::process::Process::new(bad_source.clone(), "game/".to_string(), 7, mycelium_core::Role::Server);
    let err = process
        .content_hash()
        .expect_err("unreadable content must return Err");
    assert!(err.contains("permission denied on game.ron"), "{err}");

    // 2. A server with unreadable content refuses clients with the real error,
    //    not "files differ" and never matching [0; 32].
    let (port_tx, port_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let server_source = bad_source.clone();
    let server_thread = std::thread::spawn(move || {
        let listener = mycelium_net::listen(0).unwrap();
        port_tx.send(listener.port()).unwrap();
        let mut server = Server::new(server_source, "game/".to_string(), 7, listener);
        server.process.collected = Some(Vec::new());
        let (_req_tx, req_rx) = mpsc::channel();
        let mut hosted = Hosted {
            server,
            requests: req_rx,
            stop: stopped,
        };
        mycelium_server::run(60.0, &mut hosted);
    });
    let port = port_rx.recv().unwrap();
    let address = format!("127.0.0.1:{port}");

    // A normal readable client connecting to the unreadable server sees the server's real error.
    let mut readable_client = [Player::connect(COURT, &address, without_gpu)];
    until(&mut readable_client, "refusal from unreadable server", |all| {
        all[0]
            .message()
            .is_some_and(|m| !m.starts_with("Connecting"))
    });
    let server_reason = readable_client[0].message().unwrap();
    assert!(
        server_reason.contains("permission denied on game.ron"),
        "expected real server content error, got: {server_reason}"
    );
    assert!(
        !server_reason.contains("files differ"),
        "must not misreport as files differ: {server_reason}"
    );

    // 3. A client whose own content is unreadable surfaces its own real error
    //    and never connects (even when the server ALSO has unreadable content).
    let mut bad_game = Game::new(bad_source, "game/".to_string(), 7, Some(&address));
    bad_game.process.collected = Some(Vec::new());
    let mut headless = without_gpu(&bad_game);
    for _ in 0..10 {
        headless.advance(&mut bad_game, Duration::from_millis(16));
    }
    let client_msg = bad_game.remote.as_ref().unwrap().message().unwrap();
    assert!(
        client_msg.contains("permission denied on game.ron"),
        "expected real client content error, got: {client_msg}"
    );

    stop.store(true, Ordering::Relaxed);
    server_thread.join().unwrap();
}
