//! A known world run by the server's host, headless, with tool calls
//! arriving as the dev host's do.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use mycelium_client::Headless;
use mycelium_core::{DiskSource, MemorySource, Value, World};
use mycelium_editor::{Content, Event, GameMessage, Request, ToolOutcome};
use mycelium_server::{Driver, Host, Stepping};
use serde_json::{Value as Json, json};

use crate::client::Game;
use crate::server::Server;

/// The server with tool calls and file change notices arriving.
struct Driven {
    server: Server,
    changes: Vec<Vec<String>>,
    calls: Vec<(&'static str, Json)>,
    waiting: Vec<Receiver<GameMessage>>,
    answers: Vec<ToolOutcome>,
}

impl Host for Driven {
    fn wake(&mut self) -> Option<Stepping> {
        let inbox = &mut self.server.process.tools.inbox;
        for paths in std::mem::take(&mut self.changes) {
            inbox.push_back(Event::FilesChanged(paths));
        }
        for (tool, args) in std::mem::take(&mut self.calls) {
            let (request, answer) = Request::local(tool, args);
            inbox.push_back(Event::Request(request));
            self.waiting.push(answer);
        }
        let stepping = self.server.wake();
        let answers = &mut self.answers;
        self.waiting.retain(|waiting| match waiting.try_recv() {
            Ok(GameMessage::Response { outcome, .. }) => {
                answers.push(outcome);
                false
            }
            _ => true,
        });
        stepping
    }

    fn step(&mut self) {
        self.server.step();
    }
}

/// One entity that scores a point every step, and counts the steps it
/// was shown in.
const SCORE_GAME: &[(&str, &str)] = &[
    ("game.ron", r#"(start_scene: "room", tick_rate: 10)"#),
    (
        "score.component.ron",
        "(replicated: true, fields: (points: (type: Int)))",
    ),
    ("seen.component.ron", "(fields: (frames: (type: Int)))"),
    ("room.prefab.ron", r#"(behaviours: ["scorer", "glow"])"#),
    ("scorer.behaviour.nybl", SCORER),
    (
        "glow.behaviour.nybl",
        "side(\"presentation\")\ncomponents(\"seen\")\n\npub fn on_tick(me, event) {\n    me.seen.frames = me.seen.frames + 1\n    return me\n}\n",
    ),
];

const SCORER: &str = "components(\"score\")\n\npub fn on_tick(me, event) {\n    me.score.points = me.score.points + 1\n    return me\n}\n";

fn memory(files: &[(&str, &str)]) -> Arc<MemorySource> {
    let source = files
        .iter()
        .fold(MemorySource::new(), |source, (path, text)| {
            source.with(path, *text)
        });
    Arc::new(source)
}

/// A server and the driver `serve` would run it with.
fn driven(mut server: Server) -> (Driven, Driver) {
    server.process.collected = Some(Vec::new());
    let tick_rate = server.process.world.definitions().settings.tick_rate;
    let driven = Driven {
        server,
        changes: Vec::new(),
        calls: Vec::new(),
        waiting: Vec::new(),
        answers: Vec::new(),
    };
    (driven, Driver::new(tick_rate as f32))
}

fn score_server() -> (Driven, Driver) {
    driven(Server::new(
        memory(SCORE_GAME),
        "game/".to_string(),
        7,
        mycelium_net::listen(0).expect("a free port"),
    ))
}

/// Make a call and wake the server, with no time passing, until it is
/// answered.
fn call(app: &mut Driven, driver: &mut Driver, tool: &'static str, args: Json) -> ToolOutcome {
    let answered = app.answers.len();
    app.calls.push((tool, args));
    let started = Instant::now();
    while app.answers.len() == answered {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "{tool} was not answered"
        );
        driver.advance(app, Duration::ZERO);
    }
    app.answers[answered].clone()
}

/// The text of a call that must succeed.
fn text(app: &mut Driven, driver: &mut Driver, tool: &'static str, args: Json) -> String {
    match call(app, driver, tool, args) {
        ToolOutcome::Ok { content } => match &content[0] {
            Content::Text { text } => text.clone(),
            other => panic!("{tool}: {other:?}"),
        },
        other => panic!("{tool}: {other:?}"),
    }
}

fn json_of(app: &mut Driven, driver: &mut Driver, tool: &'static str, args: Json) -> Json {
    let text = text(app, driver, tool, args);
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{tool}: {error}: {text}"))
}

fn count(world: &World, component: &str, field: &str) -> i64 {
    let entity = world.entities_with(&[component]).next().unwrap();
    match world.field(entity, component, field) {
        Some(Value::Int(count)) => *count,
        other => panic!("{component}.{field} is {other:?}"),
    }
}

#[test]
fn a_server_steps_at_the_tick_rate_and_pauses_steps_and_resumes_as_asked() {
    let (mut app, mut driver) = score_server();
    // `tick_rate: 10`: 0.3 s is three steps.
    driver.advance(&mut app, Duration::from_millis(300));
    assert_eq!(app.server.process.world.tick(), 3);
    assert_eq!(count(&app.server.process.world, "score", "points"), 3);

    text(&mut app, &mut driver, "pause", json!({}));
    for _ in 0..3 {
        driver.advance(&mut app, Duration::from_secs(1));
    }
    assert_eq!(app.server.process.world.tick(), 3, "paused");

    let stepped = text(&mut app, &mut driver, "step", json!({ "ticks": 700 }));
    assert_eq!(app.server.process.world.tick(), 703);
    assert!(stepped.contains("to tick 703"), "{stepped}");
    for _ in 0..3 {
        driver.advance(&mut app, Duration::from_secs(1));
    }
    assert_eq!(app.server.process.world.tick(), 703, "still paused");

    text(&mut app, &mut driver, "resume", json!({}));
    driver.advance(&mut app, driver.tick());
    assert_eq!(app.server.process.world.tick(), 704, "running again");
    let reports = app.server.process.collected.as_ref().unwrap();
    assert!(reports.is_empty(), "{reports:?}");
}

#[test]
fn spawning_a_mesh_overrides_only_the_requested_local_axes() {
    let (mut app, mut driver) = driven(Server::new(
        memory(&[
            ("game.ron", r#"(start_scene:"room")"#),
            (
                "room.prefab.ron",
                "(components:(transform3d:(position:(0,10,20))))",
            ),
            (
                "prop.prefab.ron",
                "(components:(mesh3d:(),transform3d:(position:(1,2,3))))",
            ),
        ]),
        "game/".into(),
        7,
        mycelium_net::listen(0).expect("a free port"),
    ));
    for (args, expected) in [
        (
            json!({"prefab":"prop","x":8}),
            json!({"x":8.0,"y":12.0,"z":23.0}),
        ),
        (
            json!({"prefab":"prop","z":-4}),
            json!({"x":1.0,"y":12.0,"z":16.0}),
        ),
    ] {
        text(&mut app, &mut driver, "spawn_prefab", args);
        let id = app
            .server
            .process
            .world
            .entities_with(&["mesh3d"])
            .last()
            .unwrap();
        let entity = json_of(
            &mut app,
            &mut driver,
            "inspect_entity",
            json!({"entity":id}),
        );
        assert_eq!(entity["world_transform3d"]["position"], expected);
    }
}

#[test]
fn a_server_answers_the_world_tools() {
    let (mut app, mut driver) = score_server();
    driver.advance(&mut app, Duration::from_millis(300));

    let info = json_of(&mut app, &mut driver, "scene_info", json!({}));
    assert_eq!(info["role"], json!("server"), "{info}");
    assert_eq!(info["scene"], json!("room"), "{info}");
    assert_eq!(info["tick"], json!(3), "{info}");

    let found = json_of(
        &mut app,
        &mut driver,
        "query_entities",
        json!({ "component": "score" }),
    );
    let id = found["entities"][0]["id"].clone();
    let set = format!("set({id}, \"score\", \"points\", 40)\ntick()");
    let evaluated = json_of(&mut app, &mut driver, "eval", json!({ "code": set }));
    assert_eq!(evaluated["value"], json!(3), "{evaluated}");
    let entity = json_of(
        &mut app,
        &mut driver,
        "inspect_entity",
        json!({ "entity": id }),
    );
    assert_eq!(
        entity["components"]["score"]["points"],
        json!(40),
        "{entity}"
    );

    // Marked in the content: `score` is replicated and `glow` is for
    // presentation; `seen` and `scorer` say nothing.
    let game = json_of(&mut app, &mut driver, "describe_game", json!({}));
    let components = &game["components"];
    assert_eq!(components["score"]["replicated"], json!(true), "{game}");
    assert_ne!(components["seen"]["replicated"], json!(true), "{game}");
    let behaviours = &game["behaviours"];
    assert_eq!(behaviours["glow"]["side"], json!("presentation"), "{game}");
    assert_eq!(behaviours["scorer"]["side"], json!("authority"), "{game}");

    // The rest answer too.
    text(&mut app, &mut driver, "snapshot_world", json!({}));
    text(
        &mut app,
        &mut driver,
        "spawn_prefab",
        json!({ "prefab": "room" }),
    );
    assert_eq!(
        app.server.process.world.entities_with(&["score"]).count(),
        2
    );
    text(&mut app, &mut driver, "restore_world", json!({}));
    assert_eq!(
        app.server.process.world.entities_with(&["score"]).count(),
        1
    );
    text(
        &mut app,
        &mut driver,
        "load_scene",
        json!({ "scene": "room" }),
    );
    assert_eq!(count(&app.server.process.world, "score", "points"), 0);
    for tool in ["performance", "read_trace", "reload_status", "run_tests"] {
        text(&mut app, &mut driver, tool, json!({}));
    }
}

#[test]
fn a_server_refuses_the_tools_that_need_a_window_or_input_devices() {
    let (mut app, mut driver) = score_server();
    for (tool, args) in [
        ("screenshot", json!({})),
        ("inject_input", json!({ "action": "flip" })),
    ] {
        match call(&mut app, &mut driver, tool, args) {
            ToolOutcome::Error { message } => {
                assert!(message.contains("a server has none"), "{message}");
                assert!(message.contains("on a client"), "{message}");
            }
            other => panic!("{tool}: {other:?}"),
        }
    }
}

#[test]
fn a_presentation_behaviour_runs_standalone_and_not_on_a_server() {
    let (mut app, mut driver) = score_server();
    driver.advance(&mut app, Duration::from_millis(300));
    let world = &app.server.process.world;
    assert_eq!(count(world, "score", "points"), 3);
    assert_eq!(count(world, "seen", "frames"), 0, "not on a server");
    let reports = app.server.process.collected.as_ref().unwrap();
    assert!(reports.is_empty(), "{reports:?}");

    let mut game = Game::new(memory(SCORE_GAME), "game/".to_string(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client = Headless::without_gpu(&game.config);
    client.advance(&mut game, Duration::from_millis(300));
    let world = &game.process.world;
    assert_eq!(count(world, "score", "points"), 3);
    assert_eq!(count(world, "seen", "frames"), 3, "standalone runs it");
}

#[test]
fn editing_an_export_while_paused_changes_the_next_step() {
    let scorer = format!(
        "export_var(\"points\", \"Int\", 1)\nexport_var(\"history\", \"List(Entity)\", [])\n{}",
        SCORER.replace("+ 1", "+ get_var(\"points\")")
    );
    let mut source = (*memory(SCORE_GAME)).clone();
    source.insert("scorer.behaviour.nybl", scorer);
    let (mut app, mut driver) = driven(Server::new(
        Arc::new(source),
        "game/".to_string(),
        7,
        mycelium_net::listen(0).unwrap(),
    ));
    text(&mut app, &mut driver, "pause", json!({}));
    let description = json_of(&mut app, &mut driver, "describe_game", json!({}));
    assert_eq!(
        description["behaviours"]["scorer"]["exports"]["history"]["default"],
        json!([])
    );
    let out_of_range = json!({"behaviour":"scorer", "name":"history", "value":[u64::MAX]});
    assert!(matches!(
        call(&mut app, &mut driver, "set_export", out_of_range),
        ToolOutcome::Error { .. }
    ));
    let edit = |value: Json| json!({"behaviour":"scorer", "name":"points", "value":value});
    text(&mut app, &mut driver, "set_export", edit(json!(5)));
    assert!(matches!(
        call(&mut app, &mut driver, "set_export", edit(json!("bad"))),
        ToolOutcome::Error { .. }
    ));
    assert_eq!(
        json_of(&mut app, &mut driver, "list_exports", json!({}))["scorer"]["points"],
        5
    );
    assert_eq!(app.server.process.world.tick(), 0);
    text(&mut app, &mut driver, "step", json!({}));
    assert_eq!(count(&app.server.process.world, "score", "points"), 5);
}

#[test]
fn a_server_reloads_a_changed_file_between_steps_and_keeps_the_world() {
    let dir = std::env::temp_dir().join(format!("mycelium-engine-server-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in SCORE_GAME {
        std::fs::write(dir.join(path), text).unwrap();
    }
    let source = Arc::new(DiskSource::new(&dir));
    let (mut app, mut driver) = driven(Server::new(
        source,
        "game/".to_string(),
        7,
        mycelium_net::listen(0).expect("a free port"),
    ));
    driver.advance(&mut app, Duration::from_millis(300));

    std::fs::write(
        dir.join("scorer.behaviour.nybl"),
        SCORER.replace("+ 1", "+ 10"),
    )
    .unwrap();
    app.changes.push(vec!["game/scorer.behaviour.nybl".into()]);
    let status = json_of(&mut app, &mut driver, "reload_status", json!({}));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        status["last_reload"]["changed"],
        json!(["game/scorer.behaviour.nybl"]),
        "{status}"
    );
    assert_eq!(status["failing"], json!([]), "{status}");

    let world = &app.server.process.world;
    assert_eq!(count(world, "score", "points"), 3, "the world is kept");
    driver.advance(&mut app, driver.tick());
    let world = &app.server.process.world;
    assert_eq!(count(world, "score", "points"), 13, "the new script runs");
}

#[test]
fn a_server_runs_play_script_and_leaves_the_world_paused() {
    let mut source = (*memory(SCORE_GAME)).clone();
    source.insert(
        "game.ron",
        r#"(start_scene: "room", tick_rate: 10, actions: (boost: ["Space"]))"#,
    );
    let (mut app, mut driver) = driven(Server::new(
        Arc::new(source),
        "game/".to_string(),
        7,
        mycelium_net::listen(0).expect("a free port"),
    ));
    let player = app.server.process.world.join_player().unwrap();
    let result = json_of(
        &mut app,
        &mut driver,
        "play_script",
        json!({
            "code": format!(
                "let id = find(\"score\")[0]\nif get(id, \"score\").points >= 15 {{\n    stop(get(id, \"score\").points)\n}}\nset_action(\"boost\", true, 1.0, {})\n",
                player.0
            ),
            "ticks": 100,
        }),
    );
    assert_eq!(result["from_tick"], json!(0), "{result}");
    assert_eq!(result["to_tick"], json!(15), "{result}");
    assert_eq!(result["ticks_run"], json!(15), "{result}");
    assert_eq!(result["stopped"], json!(true), "{result}");
    assert_eq!(result["result"], json!(15), "{result}");
    assert_eq!(
        app.server
            .process
            .world
            .eval(r#"action_held("boost")"#)
            .unwrap()
            .value,
        json!(false)
    );
    for _ in 0..3 {
        driver.advance(&mut app, Duration::from_secs(1));
    }
    assert_eq!(app.server.process.world.tick(), 15, "left paused");
}

#[test]
fn the_port_comes_from_the_arguments() {
    let port = |args: &[&str]| crate::server::port(args.iter().map(|arg| arg.to_string()));
    assert_eq!(port(&[]), Ok(7777));
    assert_eq!(port(&["--port", "9001"]), Ok(9001));
    for bad in [
        &["--port"][..],
        &["--port", "http"],
        &["--port", "70000"],
        &["--port", "-1"],
        &["9001"],
    ] {
        let refused = port(bad).expect_err("refused");
        assert!(refused.contains("--port"), "{bad:?}: {refused}");
    }
}

#[test]
fn shutdown_event_ends_server_loop_cleanly() {
    let (mut app, mut driver) = score_server();
    assert!(driver.advance(&mut app, driver.tick()).is_some());

    // Queue a long step and then Shutdown: Shutdown must interrupt immediately.
    let (step_req, _step_ans) = Request::local("step", json!({ "ticks": 5000 }));
    app.server
        .process
        .tools
        .inbox
        .push_back(Event::Request(step_req));
    assert!(driver.advance(&mut app, Duration::ZERO).is_some());
    assert!(app.server.process.tools.stepping.is_some());

    app.server.process.tools.inbox.push_back(Event::Shutdown);
    assert!(
        driver.advance(&mut app, Duration::ZERO).is_none(),
        "Event::Shutdown should end the server loop cleanly"
    );
}
