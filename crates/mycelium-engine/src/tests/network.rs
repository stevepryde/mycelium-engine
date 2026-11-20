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
    let drawn_from = player.game.drawing.shown(player.world(), 0.0)[&id];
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
    for bad in [&["--connect"][..], &["play.example.com"]] {
        let refused = server(bad).expect_err("refused");
        assert!(refused.contains("--connect"), "{bad:?}: {refused}");
    }
}
