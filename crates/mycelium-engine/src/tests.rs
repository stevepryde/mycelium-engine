//! A known world run through the real client, headless.

use std::sync::Arc;
use std::time::Duration;

use mycelium_client::{Capture, Headless};
use mycelium_core::MemorySource;

use crate::client::Game;

mod network;
#[cfg(feature = "render-3d")]
mod scene3d;
mod server;

/// A game built from in-memory content, collecting its reports.
fn game(files: &[(&str, &str)]) -> Game {
    let source = files
        .iter()
        .fold(MemorySource::new(), |source, (path, text)| {
            source.with(path, *text)
        });
    let mut game = Game::new(Arc::new(source), "game/".to_string(), 7, None);
    game.process.collected = Some(Vec::new());
    game
}

const DRAW_SCENE: &str = r##"(
    children: [
        (components: (transform: (), camera: (zoom: 2.0))),
        // Pushed before the red square but drawn over it: higher z.
        (components: (transform: (position: (100.0, 50.0)), rect: (size: (10.0, 10.0), color: "#00ff00", z: 1.0))),
        // Placed by its parent's transform plus its own.
        (components: (transform: (position: (100.0, 0.0))), children: [
            (components: (transform: (position: (0.0, 50.0)), rect: (size: (20.0, 20.0), color: "#ff0000"))),
        ]),
        (components: (transform: (position: (50.0, 50.0)), rect: (size: (20.0, 20.0), color: "#0000ffff", screen: true))),
        (components: (transform: (position: (-100.0, 0.0)), rect: (color: "nope"))),
        (components: (transform: (position: (-50.0, -50.0)), circle: (radius: 5.0)), behaviours: ["mover"]),
    ],
)"##;

const MOVER: &str = r#"components("transform")

pub fn on_tick(me, event) {
    let position = me.transform.position
    position.x += 20.0
    me.transform.position = position
    return me
}
"#;

#[test]
fn pointer_click_reaches_the_original_position_after_leaving_before_the_step() {
    use mycelium_client::{MouseButton, Vec2};

    let mut game = game(&[
        (
            "game.ron",
            r#"(start_scene: "scene", actions: (choose: ["MouseLeft"]))"#,
        ),
        ("scene.prefab.ron", r#"(behaviours: ["choose"])"#),
        (
            "choose.behaviour.nybl",
            r#"components("pointer", "transform")
pub fn on_action_pressed(me, event) {
    if event.action == "choose" && me.pointer.press_inside {
        me.transform.position = me.pointer.press_position
    }
    return me
}
"#,
        ),
    ]);
    let mut client = Headless::without_gpu(&game.config);
    client
        .input()
        .cursor_moved(Vec2::new(1080., 540.), (1920, 1080), game.config.canvas, 2.);
    client.input().mouse(MouseButton::Left, true);
    client.input().mouse(MouseButton::Left, false);
    client.input().cursor_left();
    client.advance(&mut game, client.tick());
    let world = &game.process.world;
    let selected = world.transform(world.scene().unwrap()).unwrap().position;
    assert_eq!(selected, Vec2::new(540., 270.));
}

#[test]
fn pointer_focus_distinguishes_a_blur_release_from_an_injected_release() {
    use mycelium_client::{MouseButton, Vec2};
    let mut game = game(&[
        (
            "game.ron",
            r#"(start_scene: "scene", actions: (fire: ["MouseLeft"]))"#,
        ),
        ("scene.prefab.ron", r#"(behaviours: ["cast"])"#),
        (
            "cast.behaviour.nybl",
            r#"components("pointer", "transform")
pub fn on_action_released(me, event) {
    let count = me.transform.position
    count.y += 1.0
    if me.pointer.focused {
        count.x += 1.0
    }
    me.transform.position = count
    return me
}
"#,
        ),
    ]);
    let mut client = Headless::without_gpu(&game.config);
    let scene = game.process.world.scene().unwrap();
    client.input().mouse(MouseButton::Left, true);
    client.advance(&mut game, client.tick());
    client.input().set_window_focused(false);
    client.advance(&mut game, client.tick());
    let counts = game.process.world.transform(scene).unwrap().position;
    assert_eq!(counts, Vec2::new(0., 1.), "the blur release must not cast");

    client.input().block_real(true);
    client.input().inject_press("fire");
    client.advance(&mut game, client.tick());
    client.input().inject_release("fire");
    client.advance(&mut game, client.tick());
    let counts = game.process.world.transform(scene).unwrap().position;
    assert_eq!(
        counts,
        Vec2::new(1., 2.),
        "the editor drives the background window"
    );
}

#[test]
fn standalone_observer_sees_script_changes_and_writes_back_between_steps() {
    use mycelium_client::{ActionState, App};
    use mycelium_core::Value;

    let mut game = game(&[
        ("game.ron", r#"(start_scene: "scene")"#),
        ("scene.prefab.ron", r#"(behaviours: ["mover"])"#),
        ("mover.behaviour.nybl", MOVER),
    ]);
    game.set_observer(Some(Box::new(|world| {
        let id = world.scene().unwrap();
        let (x, y) = world
            .field(id, "transform", "position")
            .unwrap()
            .as_vec2()
            .unwrap();
        world
            .set_field(id, "transform", "position", Value::Vec2(x * 2.0, y))
            .unwrap();
    })));
    for _ in 0..2 {
        game.step(&ActionState::default(), 1.0 / 60.0);
    }
    // MOVER adds 20 each tick: the shell sees 20, then 60.
    let world = &game.process.world;
    assert_eq!(
        world.transform(world.scene().unwrap()).unwrap().position.x,
        120.0
    );
}

#[test]
fn connected_client_skips_the_standalone_observer() {
    use mycelium_client::{ActionState, App};

    let source = Arc::new(MemorySource::new().with("game.ron", "()"));
    let mut game = Game::new(source, "game/".into(), 7, Some("127.0.0.1:1"));
    game.set_observer(Some(Box::new(|_| panic!("called for a network client"))));
    game.step(&ActionState::default(), 1.0 / 60.0);
}

fn assert_near(capture: &Capture, (x, y): (u32, u32), expected: [u8; 3], what: &str) {
    let got = capture.pixel(x, y).unwrap();
    let close = got.iter().zip(expected).all(|(g, e)| g.abs_diff(e) <= 3);
    assert!(
        close,
        "{what}: pixel ({x}, {y}) is {got:?}, expected {expected:?}"
    );
}

#[test]
fn drawing_components_are_drawn_where_the_world_places_them() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "scene", tick_rate: 10, background: "#101418")"##,
        ),
        ("scene.prefab.ron", DRAW_SCENE),
        ("mover.behaviour.nybl", MOVER),
    ]);
    let mut client = match Headless::new(&game.config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped, no GPU: {e}");
            return;
        }
    };
    client.advance(&mut game, Duration::ZERO);
    // One step, and half of the next: the circle is drawn halfway between
    // where it was before the step and after it.
    client.advance(&mut game, Duration::from_millis(150));
    assert_eq!(game.process.world.tick(), 1);
    let c = client.capture().unwrap();

    // The camera centres world (0, 0) on the 960×540 canvas at zoom 2, so
    // world (x, y) is canvas (480 + 2x, 270 + 2y).
    const BACKGROUND: [u8; 3] = [0x10, 0x14, 0x18];
    assert_near(&c, (680, 370), [0, 255, 0], "green square on top");
    assert_near(&c, (665, 370), [255, 0, 0], "red square around it");
    assert_near(&c, (695, 385), [255, 0, 0], "red square, 40 px wide");
    assert_near(&c, (705, 370), BACKGROUND, "outside the red square");
    assert_near(
        &c,
        (50, 50),
        [0, 0, 255],
        "screen square ignores the camera",
    );
    assert_near(&c, (580, 370), BACKGROUND, "screen square not in the world");
    assert_near(&c, (280, 270), BACKGROUND, "bad colour not drawn");
    assert_near(&c, (400, 170), [255, 255, 255], "circle interpolated");
    assert_near(&c, (380, 170), BACKGROUND, "not where the circle was");
    assert_near(&c, (420, 170), BACKGROUND, "not where the circle is");

    client.advance(&mut game, Duration::from_millis(100));
    let reports = game.process.collected.as_ref().unwrap();
    let bad: Vec<_> = reports
        .iter()
        .filter(|r| r.message.contains("nope"))
        .collect();
    assert_eq!(bad.len(), 1, "a bad colour is reported once: {reports:?}");
}

/// Draw one frame of `game` headless, or `None` with no GPU.
fn render(mut game: Game) -> Option<Capture> {
    let mut client = match Headless::new(&game.config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped, no GPU: {e}");
            return None;
        }
    };
    client.advance(&mut game, Duration::ZERO);
    client.advance(&mut game, Duration::ZERO);
    Some(client.capture().unwrap())
}

#[test]
fn a_game_read_from_its_bundle_draws_as_it_does_from_disk() {
    let root = std::env::temp_dir().join(format!("mycelium-engine-bundle-{}", std::process::id()));
    let content = root.join("game");
    let release = root.join("release");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(content.join("art")).unwrap();
    std::fs::create_dir_all(&release).unwrap();
    const INK: [u8; 3] = [200, 40, 120];
    image::RgbaImage::from_pixel(8, 8, image::Rgba([INK[0], INK[1], INK[2], 255]))
        .save(content.join("art/ship.png"))
        .unwrap();
    let files = [
        (
            "game.ron",
            r##"(title: "bundled", start_scene: "scene", background: "#101418")"##,
        ),
        (
            "scene.prefab.ron",
            r##"(children: [
                (components: (transform: (position: (100.0, 100.0)), sprite: (texture: "art/ship.png", size: (40.0, 40.0)))),
                (components: (transform: (position: (300.0, 100.0)), rect: (size: (20.0, 20.0), color: "#00ff00"))),
            ])"##,
        ),
    ];
    for (path, text) in files {
        std::fs::write(content.join(path), text).unwrap();
    }

    let disk = mycelium_core::DiskSource::new(&content);
    let bundle = mycelium_core::pack_bundle(&disk).unwrap();
    std::fs::write(release.join(mycelium_core::BUNDLE_FILE), bundle).unwrap();
    let Some(from_disk) = render(Game::new(Arc::new(disk), "game/".into(), 7, None)) else {
        return;
    };

    // Nothing left on disk but the bundle.
    std::fs::remove_dir_all(&content).unwrap();
    let source = crate::process::bundle_in(&release)
        .unwrap()
        .expect("a bundle");
    let from_bundle = render(Game::new(Arc::new(source), "game/".into(), 7, None)).unwrap();
    let _ = std::fs::remove_dir_all(&root);

    assert_near(&from_bundle, (100, 100), INK, "the sprite's texture");
    assert_near(&from_bundle, (300, 100), [0, 255, 0], "the rect");
    assert_eq!(
        (from_bundle.width, from_bundle.height),
        (from_disk.width, from_disk.height)
    );
    assert!(
        from_bundle.rgba == from_disk.rgba,
        "the bundled game draws different pixels"
    );
}

#[cfg(feature = "editor")]
mod editor {
    use std::sync::mpsc::Receiver;

    use base64::Engine as _;
    use mycelium_client::{ActionState, App, Binding, Ctx, Frame, KeyCode, Stepping};
    use mycelium_core::{DiskSource, Value};
    use mycelium_editor::{Content, Event, GameMessage, Request, ToolOutcome};
    use serde_json::{Value as Json, json};

    use super::*;

    /// The game with tool calls arriving as the dev host's do.
    struct Driven {
        game: Game,
        /// File change notices, as the dev host sends them.
        changes: Vec<Vec<String>>,
        calls: Vec<(&'static str, Json)>,
        waiting: Vec<Receiver<GameMessage>>,
        answers: Vec<ToolOutcome>,
        /// Whether `flip` was held, per step.
        flip_held: Vec<bool>,
    }

    impl App for Driven {
        fn init(&mut self, ctx: &mut Ctx<'_>) {
            self.game.init(ctx);
        }
        fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
            for paths in std::mem::take(&mut self.changes) {
                self.game
                    .process
                    .tools
                    .inbox
                    .push_back(Event::FilesChanged(paths));
            }
            for (tool, args) in std::mem::take(&mut self.calls) {
                let (request, answer) = Request::local(tool, args);
                self.game
                    .process
                    .tools
                    .inbox
                    .push_back(Event::Request(request));
                self.waiting.push(answer);
            }
            let stepping = self.game.frame(ctx);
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
        fn step(&mut self, actions: &ActionState, dt: f32) {
            self.flip_held.push(actions.held("flip"));
            self.game.step(actions, dt);
        }
        fn draw(&mut self, frame: &mut Frame, alpha: f32) {
            self.game.draw(frame, alpha);
        }
    }

    const LAMP_GAME: &[(&str, &str)] = &[
        (
            "game.ron",
            r#"(start_scene: "room", tick_rate: 10, actions: (flip: ["Space"]))"#,
        ),
        (
            "lamp.component.ron",
            "(fields: (on: (type: Bool), name: (type: Str)))",
        ),
        ("room.prefab.ron", r#"(children: [(behaviours: ["lamp"])])"#),
        ("lamp.behaviour.nybl", LAMP),
    ];

    const LAMP: &str = "components(\"lamp\")\n\npub fn on_action_pressed(me, event) {\n    if event.action == \"flip\" {\n        me.lamp.on = !me.lamp.on\n        me.lamp.name = \"flipped\"\n    }\n    return me\n}\n";

    fn driven(game: Game) -> (Driven, Headless) {
        let client = Headless::without_gpu(&game.config);
        let driven = Driven {
            game,
            changes: Vec::new(),
            calls: Vec::new(),
            waiting: Vec::new(),
            answers: Vec::new(),
            flip_held: Vec::new(),
        };
        (driven, client)
    }

    /// A lamp that toggles on the `flip` action.
    fn lamp_game() -> (Driven, Headless) {
        driven(game(LAMP_GAME))
    }

    /// Make a call and run frames until it is answered.
    fn call(app: &mut Driven, client: &mut Headless, tool: &'static str, args: Json) {
        let answered = app.answers.len();
        app.calls.push((tool, args));
        for _ in 0..10_000 {
            client.advance(app, Duration::from_secs(1));
            if app.answers.len() > answered {
                let answer = app.answers.last().unwrap();
                assert!(
                    matches!(answer, ToolOutcome::Ok { .. }),
                    "{tool}: {answer:?}"
                );
                return;
            }
        }
        panic!("{tool} was not answered");
    }

    fn lamp_on(app: &Driven) -> bool {
        let world = &app.game.process.world;
        let lamp = world.entities_with(&["lamp"]).next().unwrap();
        world.field(lamp, "lamp", "on") == Some(&Value::Bool(true))
    }

    fn answer_text(app: &Driven) -> String {
        match app.answers.last() {
            Some(ToolOutcome::Ok { content }) => match &content[0] {
                Content::Text { text } => text.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    fn answer_json(app: &Driven) -> Json {
        serde_json::from_str(&answer_text(app)).unwrap()
    }

    #[test]
    fn a_paused_game_steps_exactly_as_asked_and_stays_paused() {
        let (mut app, mut client) = lamp_game();
        client.advance(&mut app, Duration::from_secs(1));
        call(&mut app, &mut client, "pause", json!({}));
        let paused_at = app.game.process.world.tick();
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.process.world.tick(), paused_at, "paused");

        call(&mut app, &mut client, "step", json!({ "ticks": 7 }));
        assert_eq!(app.game.process.world.tick(), paused_at + 7);
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.process.world.tick(), paused_at + 7, "still paused");

        call(&mut app, &mut client, "resume", json!({}));
        client.advance(&mut app, client.tick());
        assert!(
            app.game.process.world.tick() > paused_at + 7,
            "running again"
        );
    }

    /// Steps slow enough that a frame's budget cannot hold thousands.
    const BUSY: &str = "components(\"lamp\")\n\npub fn on_tick(me, event) {\n    let n = 0\n    for i in range(0, 200) {\n        n += i\n    }\n    me.lamp.on = n > 0\n    return me\n}\n";

    #[test]
    fn a_large_step_is_spread_over_frames_and_answered_when_done() {
        let mut files = LAMP_GAME.to_vec();
        files.push(("busy.behaviour.nybl", BUSY));
        files[2] = (
            "room.prefab.ron",
            r#"(children: [(behaviours: ["lamp"]), (components: (lamp: ()), behaviours: ["busy"])])"#,
        );
        let (mut app, mut client) = driven(game(&files));
        call(&mut app, &mut client, "pause", json!({}));
        let from = app.game.process.world.tick();
        let answered = app.answers.len();
        app.calls.push(("step", json!({ "ticks": 3000 })));
        app.calls.push(("scene_info", json!({})));
        let mut frames = 0;
        while app.answers.len() == answered {
            client.advance(&mut app, Duration::ZERO);
            frames += 1;
            assert!(frames < 100_000, "never answered");
        }
        let reports = app.game.process.collected.as_ref().unwrap();
        assert!(reports.is_empty(), "{reports:?}");
        assert!(frames > 2, "drawn {frames} times while stepping");
        assert_eq!(
            app.game.process.world.tick(),
            from + 3000,
            "answered when done"
        );
        let ToolOutcome::Ok { content } = &app.answers[answered] else {
            panic!("{:?}", app.answers[answered]);
        };
        assert!(
            matches!(&content[0], Content::Text { text } if text.contains(&format!("to tick {}", from + 3000))),
            "{content:?}"
        );
        // The call made meanwhile waited for the steps.
        client.advance(&mut app, Duration::ZERO);
        assert_eq!(answer_json(&app)["tick"], json!(from + 3000));
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.process.world.tick(), from + 3000, "left paused");
    }

    #[test]
    fn an_injected_tap_while_paused_reaches_the_next_step_once() {
        let (mut app, mut client) = lamp_game();
        call(&mut app, &mut client, "pause", json!({}));
        call(
            &mut app,
            &mut client,
            "inject_input",
            json!({ "action": "flip", "state": "tap" }),
        );
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert!(!lamp_on(&app), "no step has run");

        let steps_before = app.flip_held.len();
        call(&mut app, &mut client, "step", json!({ "ticks": 4 }));
        assert!(lamp_on(&app), "the tap was one press, not several");
        assert_eq!(
            app.flip_held[steps_before..],
            [true, false, false, false],
            "held for exactly one step"
        );

        // The trace says the press was injected, and shows the change from
        // an empty string.
        call(
            &mut app,
            &mut client,
            "read_trace",
            json!({ "event": "action_pressed" }),
        );
        let trace = answer_json(&app);
        let event = &trace["events"][0];
        assert_eq!(event["input"], json!("injected"), "{trace}");
        let changes = &event["handlers"][0]["changes"];
        let name = changes
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["field"] == json!("name"))
            .unwrap();
        assert_eq!(name["old"], json!(""), "{trace}");
        assert_eq!(name["new"], json!("flipped"), "{trace}");

        app.calls
            .push(("inject_input", json!({ "action": "jump" })));
        client.advance(&mut app, Duration::ZERO);
        assert!(
            matches!(app.answers.last(), Some(ToolOutcome::Error { .. })),
            "an undeclared action is refused"
        );
    }

    /// Changes its lamp every step.
    const BLINKER: &str = "components(\"lamp\")\n\npub fn on_tick(me, event) {\n    me.lamp.on = !me.lamp.on\n    return me\n}\n";

    /// In a game with a handler that changes something every step, the
    /// recent events are all `tick`. `exclude` leaves them out, so that
    /// what else happened is what `read_trace` returns.
    #[test]
    fn read_trace_leaves_out_the_events_it_is_asked_to() {
        let mut files = LAMP_GAME.to_vec();
        files.push(("blinker.behaviour.nybl", BLINKER));
        files[2] = (
            "room.prefab.ron",
            r#"(children: [(behaviours: ["lamp"]), (behaviours: ["blinker"])])"#,
        );
        let (mut app, mut client) = driven(game(&files));
        call(&mut app, &mut client, "pause", json!({}));
        let flip = json!({ "action": "flip", "state": "tap" });
        call(&mut app, &mut client, "inject_input", flip);
        let pressed_at = app.game.process.world.tick() + 1;
        call(&mut app, &mut client, "step", json!({ "ticks": 50 }));

        let exclude = json!({ "exclude": ["tick"] });
        call(&mut app, &mut client, "read_trace", exclude);
        let trace = answer_json(&app);
        let events: Vec<(&str, u64)> = trace["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| {
                (
                    event["event"].as_str().unwrap(),
                    event["tick"].as_u64().unwrap(),
                )
            })
            .collect();
        assert!(events.iter().all(|(name, _)| *name != "tick"), "{trace}");
        assert!(events.contains(&("action_pressed", pressed_at)), "{trace}");
        assert_eq!(trace["matching"], json!(events.len()), "{trace}");
    }

    #[test]
    fn real_input_stays_blocked_until_given_back_or_resumed() {
        let (mut app, mut client) = lamp_game();
        call(&mut app, &mut client, "block_real_input", json!({}));
        assert!(client.input().real_blocked());
        call(&mut app, &mut client, "pause", json!({}));
        call(&mut app, &mut client, "step", json!({ "ticks": 3 }));
        assert!(client.input().real_blocked(), "stepping keeps it blocked");
        call(&mut app, &mut client, "resume", json!({}));
        assert!(!client.input().real_blocked(), "resume gives it back");

        call(&mut app, &mut client, "block_real_input", json!({}));
        call(
            &mut app,
            &mut client,
            "block_real_input",
            json!({ "blocked": false }),
        );
        assert!(!client.input().real_blocked());
    }

    #[test]
    fn query_entities_lists_behaviours() {
        let (mut app, mut client) = lamp_game();
        call(
            &mut app,
            &mut client,
            "query_entities",
            json!({ "component": "lamp" }),
        );
        let found = answer_json(&app);
        assert_eq!(
            found["entities"][0]["behaviours"],
            json!(["lamp"]),
            "{found}"
        );
        assert_eq!(found["entities"][0]["visible"], json!(true), "{found}");
        assert_eq!(found["entities"][0]["enabled"], json!(true), "{found}");
        assert_eq!(found["entities"][0]["persistent"], json!(false), "{found}");
    }

    #[test]
    fn query_entities_filters_by_name_and_reports_scene_graph_fields() {
        let mut files = LAMP_GAME.to_vec();
        files[2] = (
            "room.prefab.ron",
            r#"(
                name: "main_room",
                children: [
                    (name: "desk_lamp", visible: false, enabled: true, behaviours: ["lamp"]),
                    (name: "campaign_state", persistent: true),
                ],
            )"#,
        );
        let (mut app, mut client) = driven(game(&files));
        call(
            &mut app,
            &mut client,
            "query_entities",
            json!({ "name": "desk" }),
        );
        let found = answer_json(&app);
        assert_eq!(found["total"], json!(1), "{found}");
        assert_eq!(found["entities"][0]["name"], json!("desk_lamp"), "{found}");
        assert_eq!(found["entities"][0]["visible"], json!(false), "{found}");
        assert_eq!(found["entities"][0]["enabled"], json!(true), "{found}");
        assert_eq!(found["entities"][0]["persistent"], json!(false), "{found}");

        call(
            &mut app,
            &mut client,
            "query_entities",
            json!({ "name": "campaign" }),
        );
        let found = answer_json(&app);
        assert_eq!(found["total"], json!(1), "{found}");
        assert_eq!(
            found["entities"][0]["name"],
            json!("campaign_state"),
            "{found}"
        );
        assert_eq!(found["entities"][0]["persistent"], json!(true), "{found}");
    }

    #[test]
    fn scene_info_names_the_role_of_the_process() {
        let (mut app, mut client) = lamp_game();
        call(&mut app, &mut client, "scene_info", json!({}));
        let info = answer_json(&app);
        assert_eq!(info["role"], json!("standalone"), "{info}");
    }

    #[test]
    fn the_status_line_shows_in_the_window_but_not_in_screenshots() {
        let mut files = LAMP_GAME.to_vec();
        files[0] = (
            "game.ron",
            r##"(start_scene: "room", tick_rate: 10, background: "#ffffff", actions: (flip: ["Space"]))"##,
        );
        let mut app = driven(game(&files)).0;
        let mut client = match Headless::new(&app.game.config) {
            Ok(client) => client,
            Err(e) => {
                eprintln!("skipped, no GPU: {e}");
                return;
            }
        };
        // Bottom left, where the status line goes.
        let spot = (6, 540 - 6);
        client.advance(&mut app, Duration::ZERO);
        let running = client.capture().unwrap();
        assert_near(
            &running,
            spot,
            [255, 255, 255],
            "nothing drawn while running",
        );

        call(&mut app, &mut client, "pause", json!({}));
        client.advance(&mut app, Duration::ZERO);
        let window = client.capture().unwrap();
        let shaded = window.pixel(spot.0, spot.1).unwrap();
        assert!(
            shaded[0] < 200,
            "the status line shows while paused: {shaded:?}"
        );

        app.calls.push(("screenshot", json!({})));
        let answered = app.answers.len();
        while app.answers.len() == answered {
            client.advance(&mut app, Duration::ZERO);
        }
        let Some(ToolOutcome::Ok { content }) = app.answers.last() else {
            panic!("{:?}", app.answers.last());
        };
        let Content::Image { data, .. } = &content[0] else {
            panic!("{content:?}");
        };
        let png = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        let shot = image::load_from_memory(&png).unwrap().to_rgba8();
        let pixel = shot.get_pixel(spot.0, spot.1).0;
        assert!(
            pixel[..3].iter().all(|c| *c > 250),
            "the screenshot shows the game alone: {pixel:?}"
        );
        client.advance(&mut app, Duration::ZERO);
        let again = client.capture().unwrap();
        assert!(
            again.pixel(spot.0, spot.1).unwrap()[0] < 200,
            "back after the screenshot"
        );
    }

    #[test]
    fn a_reload_applies_game_ron_live_and_keeps_the_last_good_script() {
        let dir =
            std::env::temp_dir().join(format!("mycelium-engine-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).unwrap();
        for (path, text) in LAMP_GAME {
            write(path, text);
        }
        let mut game = Game::new(Arc::new(DiskSource::new(&dir)), "game/".into(), 7, None);
        game.process.collected = Some(Vec::new());
        let (mut app, mut client) = driven(game);
        call(&mut app, &mut client, "pause", json!({}));

        // Rebound to F with no script change, and a binding name that does
        // not exist; a new background; a canvas the window cannot take live
        // and a tick rate the running world does not take.
        write(
            "game.ron",
            r##"(start_scene: "room", tick_rate: 20, background: "#203040", canvas: (320, 200),
                actions: (flip: ["KeyF", "KeyNope"]))"##,
        );
        // A script that does not parse: the lamp keeps the version that did.
        write(
            "lamp.behaviour.nybl",
            "components(\"lamp\")\n\npub fn on_action_pressed(me, event) {\n    me.lamp.on = \n",
        );
        app.changes.push(vec![
            "game/game.ron".into(),
            "game/lamp.behaviour.nybl".into(),
        ]);
        call(&mut app, &mut client, "reload_status", json!({}));
        let status = answer_json(&app);

        let flip = &client.input().bindings().actions["flip"];
        assert_eq!(flip, &[Binding::Key(KeyCode::KeyF)], "rebound live");
        let reports = app.game.process.collected.as_ref().unwrap();
        assert!(
            reports
                .iter()
                .any(|r| r.file == "game.ron" && r.message.contains("KeyNope")),
            "the unknown binding is reported: {reports:?}"
        );
        let last = &status["last_reload"];
        assert_eq!(
            last["settings_applied"],
            json!(["actions", "background"]),
            "{status}"
        );
        assert_eq!(
            last["settings_need_restart"],
            json!(["canvas", "tick_rate"]),
            "{status}"
        );
        assert_eq!(app.game.process.world.dt(), 0.1, "the world keeps its rate");
        let failing = status["failing"].as_array().unwrap();
        assert!(
            failing.len() == 1
                && failing[0]
                    .as_str()
                    .unwrap()
                    .starts_with("game/lamp.behaviour.nybl:"),
            "the broken script is failing, with file and line: {status}"
        );
        let mentions_lamp = |status: &Json| {
            status["recent_reports"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|report| report.as_str().unwrap().contains("lamp.behaviour.nybl"))
        };
        assert!(mentions_lamp(&status), "the failure is reported: {status}");

        call(
            &mut app,
            &mut client,
            "inject_input",
            json!({ "action": "flip", "state": "tap" }),
        );
        call(&mut app, &mut client, "step", json!({}));
        assert!(lamp_on(&app), "the last good script still runs");

        // Fixed: the report of the broken version goes.
        write("lamp.behaviour.nybl", LAMP);
        app.changes.push(vec!["game/lamp.behaviour.nybl".into()]);
        call(&mut app, &mut client, "reload_status", json!({}));
        let status = answer_json(&app);
        assert_eq!(status["failing"], json!([]), "{status}");
        assert!(
            !mentions_lamp(&status),
            "a fixed file's reports are dropped: {status}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #47: deleting a prefab and its tick behaviour while an entity
    /// lives retains them with a failure citing that entity; once `load_scene`
    /// removes the entity, `reload_status` and the window failing count clear
    /// without saving another file, while `recent_reports` preserves the
    /// earlier diagnostic.
    #[test]
    fn pending_deletions_resolve_after_load_scene_without_another_save() {
        let dir = std::env::temp_dir().join(format!(
            "mycelium-engine-pending-del-scene-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).unwrap();
        for (path, text) in LAMP_GAME {
            write(path, text);
        }
        let mut game = Game::new(Arc::new(DiskSource::new(&dir)), "game/".into(), 7, None);
        game.process.collected = Some(Vec::new());
        let (mut app, mut client) = driven(game);
        call(&mut app, &mut client, "pause", json!({}));

        // 1. Add a prefab with a tick behaviour, spawn it under the active scene, and step.
        write(
            "lantern.behaviour.nybl",
            "components(\"lamp\")\n\npub fn on_tick(me, event) {\n    me.lamp.on = !me.lamp.on\n    return me\n}\n",
        );
        write("lantern.prefab.ron", r#"(behaviours: ["lantern"])"#);
        app.changes.push(vec![
            "game/lantern.behaviour.nybl".into(),
            "game/lantern.prefab.ron".into(),
        ]);
        call(
            &mut app,
            &mut client,
            "spawn_prefab",
            json!({ "prefab": "lantern" }),
        );
        let spawned_text = answer_text(&app);
        let lantern_id = app
            .game
            .process
            .world
            .entities()
            .find(|id| {
                app.game
                    .process
                    .world
                    .entity_info(*id)
                    .is_some_and(|info| info.prefab.as_deref() == Some("lantern"))
            })
            .expect("lantern entity spawned");
        assert!(
            spawned_text.contains(&format!("entity {lantern_id}")),
            "{spawned_text}"
        );
        call(&mut app, &mut client, "step", json!({ "ticks": 3 }));

        // 2. Delete both source files while the entity exists.
        std::fs::remove_file(dir.join("lantern.prefab.ron")).unwrap();
        std::fs::remove_file(dir.join("lantern.behaviour.nybl")).unwrap();
        app.changes.push(vec![
            "game/lantern.prefab.ron".into(),
            "game/lantern.behaviour.nybl".into(),
        ]);
        call(&mut app, &mut client, "reload_status", json!({}));
        let failed_status = answer_json(&app);
        let entity_tag = format!("entity {lantern_id}");
        let failing = failed_status["failing"].as_array().unwrap();
        assert_eq!(failing.len(), 2, "{failed_status}");
        assert!(
            failing
                .iter()
                .any(|item| item.as_str().unwrap().contains(&entity_tag)),
            "failing should cite live entity {lantern_id}: {failed_status}"
        );
        assert_eq!(app.game.process.tools.failing_count(), 2);

        // 3. Reload the original scene so the lantern entity disappears.
        call(&mut app, &mut client, "load_scene", json!({ "scene": "room" }));
        call(
            &mut app,
            &mut client,
            "query_entities",
            json!({ "prefab": "lantern" }),
        );
        assert_eq!(answer_json(&app)["total"], json!(0));

        // 4. Without saving any source file, reload_status and window status
        // reflect the resolved deletion, while recent_reports keeps the history.
        call(&mut app, &mut client, "reload_status", json!({}));
        let resolved = answer_json(&app);
        assert_eq!(resolved["failing"], json!([]), "{resolved}");
        assert_eq!(app.game.process.tools.failing_count(), 0);
        assert_eq!(resolved["last_reload"]["changed"], json!([]), "{resolved}");
        let reloaded_list: Vec<&str> = resolved["last_reload"]["reloaded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            reloaded_list.contains(&"prefab `lantern` (removed)")
                && reloaded_list.contains(&"behaviour `lantern` (removed)"),
            "{resolved}"
        );
        let recent = resolved["recent_reports"].as_array().unwrap();
        assert!(
            recent
                .iter()
                .any(|entry| entry.as_str().unwrap().contains(&entity_tag)),
            "earlier diagnostic should remain in recent_reports: {resolved}"
        );
        let defs = app.game.process.world.definitions();
        assert!(!defs.prefabs.contains_key("lantern"));
        assert!(!defs.behaviours.contains_key("lantern"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #47: pending deletions also resolve automatically after `eval`,
    /// `restore_world`, and script-driven removal during `step`.
    #[test]
    fn pending_deletions_resolve_after_eval_restore_and_step() {
        let dir = std::env::temp_dir().join(format!(
            "mycelium-engine-pending-del-ops-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write = |path: &str, text: &str| std::fs::write(dir.join(path), text).unwrap();
        for (path, text) in LAMP_GAME {
            write(path, text);
        }
        write(
            "ephemeral.behaviour.nybl",
            "pub fn on_tick(me, event) {\n    remove(me.id)\n    return me\n}\n",
        );
        write("ephemeral.prefab.ron", r#"(behaviours: ["ephemeral"])"#);

        let mut game = Game::new(Arc::new(DiskSource::new(&dir)), "game/".into(), 7, None);
        game.process.collected = Some(Vec::new());
        let (mut app, mut client) = driven(game);
        call(&mut app, &mut client, "pause", json!({}));
        call(
            &mut app,
            &mut client,
            "snapshot_world",
            json!({ "name": "clean" }),
        );

        // Case A: resolved via `eval` calling `remove(id)`.
        call(
            &mut app,
            &mut client,
            "spawn_prefab",
            json!({ "prefab": "ephemeral" }),
        );
        let id = app
            .game
            .process
            .world
            .entities()
            .find(|id| {
                app.game
                    .process
                    .world
                    .entity_info(*id)
                    .is_some_and(|info| info.prefab.as_deref() == Some("ephemeral"))
            })
            .unwrap();
        std::fs::remove_file(dir.join("ephemeral.prefab.ron")).unwrap();
        app.changes.push(vec!["game/ephemeral.prefab.ron".into()]);
        call(&mut app, &mut client, "reload_status", json!({}));
        assert_eq!(app.game.process.tools.failing_count(), 1);
        call(
            &mut app,
            &mut client,
            "eval",
            json!({ "code": format!("remove({id})") }),
        );
        assert_eq!(app.game.process.tools.failing_count(), 0);
        assert!(
            !app.game
                .process
                .world
                .definitions()
                .prefabs
                .contains_key("ephemeral")
        );

        // Bring the prefab back for Case B (`restore_world`).
        write("ephemeral.prefab.ron", r#"(behaviours: ["ephemeral"])"#);
        app.changes.push(vec!["game/ephemeral.prefab.ron".into()]);
        call(
            &mut app,
            &mut client,
            "spawn_prefab",
            json!({ "prefab": "ephemeral" }),
        );
        std::fs::remove_file(dir.join("ephemeral.prefab.ron")).unwrap();
        app.changes.push(vec!["game/ephemeral.prefab.ron".into()]);
        call(&mut app, &mut client, "reload_status", json!({}));
        assert_eq!(app.game.process.tools.failing_count(), 1);
        call(
            &mut app,
            &mut client,
            "restore_world",
            json!({ "snapshot": "clean" }),
        );
        assert_eq!(app.game.process.tools.failing_count(), 0);

        // Bring the prefab back for Case C (script removes itself during `step`).
        write("ephemeral.prefab.ron", r#"(behaviours: ["ephemeral"])"#);
        app.changes.push(vec!["game/ephemeral.prefab.ron".into()]);
        call(
            &mut app,
            &mut client,
            "spawn_prefab",
            json!({ "prefab": "ephemeral" }),
        );
        std::fs::remove_file(dir.join("ephemeral.prefab.ron")).unwrap();
        std::fs::remove_file(dir.join("ephemeral.behaviour.nybl")).unwrap();
        app.changes.push(vec![
            "game/ephemeral.prefab.ron".into(),
            "game/ephemeral.behaviour.nybl".into(),
        ]);
        call(&mut app, &mut client, "reload_status", json!({}));
        assert_eq!(app.game.process.tools.failing_count(), 2);
        call(&mut app, &mut client, "step", json!({ "ticks": 1 }));
        assert_eq!(app.game.process.tools.failing_count(), 0);
        call(&mut app, &mut client, "reload_status", json!({}));
        let status = answer_json(&app);
        assert_eq!(status["failing"], json!([]), "{status}");
        let defs = app.game.process.world.definitions();
        assert!(!defs.prefabs.contains_key("ephemeral"));
        assert!(!defs.behaviours.contains_key("ephemeral"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn play_script_drives_live_game_across_frames_ignores_real_input_and_leaves_paused() {
        let mut files = LAMP_GAME.to_vec();
        files.push(("busy.behaviour.nybl", BUSY));
        files[2] = (
            "room.prefab.ron",
            r#"(children: [(behaviours: ["lamp"]), (components: (lamp: ()), behaviours: ["busy"])])"#,
        );
        let (mut app, mut client) = driven(game(&files));
        // Hold the real Space key (`flip`): `play_script` must not let real input
        // clobber what the script sets.
        client.input().key(KeyCode::Space, true);
        call(&mut app, &mut client, "pause", json!({}));
        let from = app.game.process.world.tick();
        let answered = app.answers.len();

        // Toggle `flip` on step 0, release on step 1, then run until tick budget spreads frames.
        app.calls.push((
            "play_script",
            json!({
                "code": r#"
if step == 0 {
    set_action("flip", true)
} else if step == 1 {
    set_action("flip", false)
}
if step == 2500 {
    print("reached", step)
    stop({"lamp": get(find("lamp")[0], "lamp").on, "step": step})
}
"#,
                "ticks": 3000,
            }),
        ));
        app.calls.push(("scene_info", json!({})));

        let mut frames = 0;
        while app.answers.len() == answered {
            client.advance(&mut app, Duration::ZERO);
            frames += 1;
            assert!(frames < 100_000, "play_script was never answered");
        }
        assert!(frames > 2, "drawn {frames} times while playing script");
        let ToolOutcome::Ok { content } = &app.answers[answered] else {
            panic!("{:?}", app.answers[answered]);
        };
        let Content::Text { text } = &content[0] else {
            panic!("{content:?}");
        };
        let result: Json = serde_json::from_str(text).unwrap();
        assert_eq!(result["from_tick"], json!(from), "{result}");
        assert_eq!(result["to_tick"], json!(from + 2500), "{result}");
        assert_eq!(result["ticks_run"], json!(2500), "{result}");
        assert_eq!(result["stopped"], json!(true), "{result}");
        assert_eq!(
            result["result"],
            json!({ "lamp": true, "step": 2500 }),
            "{result}"
        );
        assert_eq!(result["output"], json!(["reached 2500"]), "{result}");
        assert!(result["seconds"].as_f64().is_some(), "{result}");

        // The queued `scene_info` ran right after `play_script` and sees the final tick, paused.
        client.advance(&mut app, Duration::ZERO);
        let info = answer_json(&app);
        assert_eq!(info["tick"], json!(from + 2500), "{info}");
        assert_eq!(info["paused"], json!(true), "{info}");

        // Game stays paused after `play_script`.
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.process.world.tick(), from + 2500, "left paused");
        assert!(lamp_on(&app), "script flipped the lamp once without real input clobbering");
    }

    #[test]
    fn play_script_reports_compile_and_runtime_errors_and_releases_actions() {
        let (mut app, mut client) = lamp_game();

        // Compile error: fails before stepping, leaves paused.
        let answered = app.answers.len();
        app.calls.push((
            "play_script",
            json!({ "code": "let x = (\n", "ticks": 10 }),
        ));
        while app.answers.len() == answered {
            client.advance(&mut app, Duration::ZERO);
        }
        match &app.answers[answered] {
            ToolOutcome::Error { message } => {
                assert!(message.contains("compile"), "{message}");
                assert!(message.contains("tick 0"), "{message}");
            }
            other => panic!("expected compile error, got {other:?}"),
        }
        assert_eq!(app.game.process.world.tick(), 0);
        assert!(app.game.process.tools.paused);

        // Runtime error mid-run: includes tick, line, message, and prints; releases held action.
        let answered = app.answers.len();
        app.calls.push((
            "play_script",
            json!({
                "code": "print(\"s\", step)\nset_action(\"flip\", true)\nif step == 2 {\n    let x = [1][5]\n}\n",
                "ticks": 10,
            }),
        ));
        while app.answers.len() == answered {
            client.advance(&mut app, Duration::ZERO);
        }
        match &app.answers[answered] {
            ToolOutcome::Error { message } => {
                assert!(message.contains("tick 2"), "{message}");
                assert!(message.contains("line 4"), "{message}");
                assert!(message.contains("printed: s 0"), "{message}");
            }
            other => panic!("expected runtime error, got {other:?}"),
        }
        assert_eq!(app.game.process.world.tick(), 2);
        assert!(app.game.process.tools.paused);
        assert_eq!(
            app.game
                .process
                .world
                .eval(r#"action_held("flip")"#)
                .unwrap()
                .value,
            json!(false)
        );

        // `describe_game` includes `play_script_api`.
        call(&mut app, &mut client, "describe_game", json!({}));
        let described = answer_json(&app);
        let api = described["play_script_api"].as_array().unwrap();
        assert!(api.iter().any(|f| f.as_str().unwrap().starts_with("set_action(")));
        assert!(api.iter().any(|f| f.as_str().unwrap().starts_with("stop(")));
    }
}

#[test]
fn a_key_tapped_between_two_steps_is_pressed_then_released_in_the_world() {
    let mut game = game(&[
        (
            "game.ron",
            r#"(start_scene: "main", actions: (jump: ["Space"]))"#,
        ),
        (
            "counter.component.ron",
            "(fields: (presses: (type: Int), releases: (type: Int)))",
        ),
        (
            "main.prefab.ron",
            r#"(components: (counter: ()), behaviours: ["counter"])"#,
        ),
        (
            "counter.behaviour.nybl",
            r#"components("counter")

pub fn on_action_pressed(me, event) {
    me.counter.presses = me.counter.presses + 1
    return me
}

pub fn on_action_released(me, event) {
    me.counter.releases = me.counter.releases + 1
    return me
}
"#,
        ),
    ]);
    let mut client = Headless::without_gpu(&game.config);
    client.advance(&mut game, Duration::ZERO);
    let tick = client.tick();
    // Down and up again before the next step runs.
    client.input().key(mycelium_client::KeyCode::Space, true);
    client.input().key(mycelium_client::KeyCode::Space, false);
    client.advance(&mut game, tick);
    client.advance(&mut game, tick);
    client.advance(&mut game, tick);

    let world = &game.process.world;
    let counter = world.entities_with(&["counter"]).next().unwrap();
    let count = |field| world.field(counter, "counter", field).cloned();
    assert_eq!(count("presses"), Some(mycelium_core::Value::Int(1)));
    assert_eq!(count("releases"), Some(mycelium_core::Value::Int(1)));
    assert_eq!(
        game.process.collected.as_deref(),
        Some(&[][..]),
        "no reports"
    );
}

/// A release with neither a bundle nor a content directory says which of
/// the two it looked for, and where.
#[test]
fn a_release_without_its_game_names_the_bundle_and_the_directory() {
    let Err(problem) = crate::process::release_content("no/such/content") else {
        panic!("expected a content error");
    };
    assert!(problem.contains(mycelium_core::BUNDLE_FILE), "{problem}");
    assert!(problem.contains("no/such/content"), "{problem}");
}

#[test]
fn hiding_a_parent_skips_descendant_2d_drawables() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "room", canvas: (200, 120), background: "#101418")"##,
        ),
        (
            "room.prefab.ron",
            r##"(
                children: [
                    (
                        name: "group",
                        components: (transform: (position: (60.0, 60.0))),
                        children: [
                            (name: "box", components: (transform: (), rect: (size: (30.0, 30.0), color: "#ff0000"))),
                        ],
                    ),
                    (name: "solo", components: (transform: (position: (140.0, 60.0)), circle: (radius: 15.0, color: "#00ff00"))),
                ],
            )"##,
        ),
    ]);
    let mut client = match Headless::new(&game.config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped, no GPU: {e}");
            return;
        }
    };
    const BG: [u8; 3] = [0x10, 0x14, 0x18];
    let group = game.process.world.singleton("group").unwrap();

    client.advance(&mut game, Duration::ZERO);
    let initial = client.capture().unwrap();
    assert_near(&initial, (60, 60), [255, 0, 0], "child red rect drawn initially");
    assert_near(&initial, (140, 60), [0, 255, 0], "solo green circle drawn initially");

    game.process.world.set_visible(group, false).unwrap();
    client.advance(&mut game, Duration::ZERO);
    let hidden = client.capture().unwrap();
    assert_near(&hidden, (60, 60), BG, "hiding parent hides descendant rect");
    assert_near(&hidden, (140, 60), [0, 255, 0], "solo circle stays visible");

    game.process.world.set_visible(group, true).unwrap();
    game.process.world.set_enabled(group, false).unwrap();
    client.advance(&mut game, Duration::ZERO);
    let disabled = client.capture().unwrap();
    assert_near(&disabled, (60, 60), BG, "disabling parent hides descendant rect");
    assert_near(&disabled, (140, 60), [0, 255, 0], "solo circle stays visible");

    game.process.world.set_enabled(group, true).unwrap();
    client.advance(&mut game, Duration::ZERO);
    let restored = client.capture().unwrap();
    assert_near(&restored, (60, 60), [255, 0, 0], "re-enabling parent restores child rect");
}

#[test]
fn component_visible_false_omits_2d_rect_circle_sprite_and_text() {
    use mycelium_core::Value;

    let mut png = Vec::new();
    {
        use image::ImageEncoder;
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([0, 200, 255, 255]));
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&img, 8, 8, image::ExtendedColorType::Rgba8)
            .unwrap();
    }
    let source = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene: "room", canvas: (240, 120), background: "#101418")"##,
        )
        .with("art/icon.png", png)
        .with(
            "room.prefab.ron",
            r##"(
                children: [
                    (name: "r", components: (
                        transform: (position: (30.0, 60.0)),
                        rect: (size: (24.0, 24.0), color: "#ff0000", visible: false),
                    )),
                    (name: "c", components: (
                        transform: (position: (90.0, 60.0)),
                        circle: (radius: 12.0, color: "#00ff00", visible: false),
                    )),
                    (name: "s", components: (
                        transform: (position: (150.0, 60.0)),
                        sprite: (texture: "art/icon.png", size: (24.0, 24.0), visible: false),
                    )),
                    (name: "t", components: (
                        transform: (position: (205.0, 60.0)),
                        text: (text: "HI", size: 24.0, color: "#ffffff", visible: false),
                    )),
                ],
            )"##,
        );
    let mut game = Game::new(Arc::new(source), "game/".to_string(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client = match Headless::new(&game.config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped, no GPU: {e}");
            return;
        }
    };
    const BG: [u8; 3] = [0x10, 0x14, 0x18];

    // All four drawables start with component `visible: false` — canvas is pure background.
    client.advance(&mut game, Duration::ZERO);
    let hidden = client.capture().unwrap();
    for pos in [(30, 60), (90, 60), (150, 60)] {
        assert_near(&hidden, pos, BG, "hidden 2D drawable must not render");
    }
    let text_lit = |capture: &Capture| {
        (185..225)
            .flat_map(|x| (40..80).map(move |y| capture.pixel(x, y).unwrap()))
            .any(|p| p[0] > 100 && p[1] > 100 && p[2] > 100)
    };
    assert!(!text_lit(&hidden), "hidden text must not render");

    // Flip `visible: true` on each component and verify all four appear.
    for (name, comp) in [("r", "rect"), ("c", "circle"), ("s", "sprite"), ("t", "text")] {
        let id = game.process.world.singleton(name).unwrap();
        game.process
            .world
            .set_field(id, comp, "visible", Value::Bool(true))
            .unwrap();
    }
    client.advance(&mut game, Duration::ZERO);
    let shown = client.capture().unwrap();
    assert_near(&shown, (30, 60), [255, 0, 0], "rect visible after toggle");
    assert_near(&shown, (90, 60), [0, 255, 0], "circle visible after toggle");
    assert_near(&shown, (150, 60), [0, 200, 255], "sprite visible after toggle");
    assert!(text_lit(&shown), "text visible after toggle");
}

#[test]
fn tile_strip_renders_uncapped_and_capped_strips_with_clean_clipping_and_live_resize() {
    use mycelium_core::Value;

    const BG: [u8; 3] = [0x10, 0x14, 0x18];
    const LEFT_EDGE: [u8; 3] = [255, 0, 0];
    const LEFT_BODY: [u8; 3] = [255, 160, 0];
    const MID_A: [u8; 3] = [0, 220, 0];
    const MID_B: [u8; 3] = [0, 180, 255];
    const MID_C: [u8; 3] = [240, 0, 240];
    const RIGHT_BODY: [u8; 3] = [240, 240, 0];
    const RIGHT_EDGE: [u8; 3] = [0, 80, 255];

    let make_tile = |bands: &[(u32, [u8; 3])]| -> Vec<u8> {
        let mut rgba = Vec::with_capacity(18 * 18 * 4);
        for _y in 0..18 {
            for x in 0..18u32 {
                let rgb = bands
                    .iter()
                    .find(|(end, _)| x < *end)
                    .map(|(_, c)| *c)
                    .unwrap();
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        Capture {
            width: 18,
            height: 18,
            rgba,
        }
        .to_png()
        .unwrap()
    };

    let left_png = make_tile(&[(4, LEFT_EDGE), (18, LEFT_BODY)]);
    let center_png = make_tile(&[(4, MID_A), (14, MID_B), (18, MID_C)]);
    let right_png = make_tile(&[(14, RIGHT_BODY), (18, RIGHT_EDGE)]);

    let source = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene: "room", canvas: (320, 160), background: "#101418")"##,
        )
        .with("tiles/left.png", left_png)
        .with("tiles/center.png", center_png)
        .with("tiles/right.png", right_png)
        .with(
            "room.prefab.ron",
            r##"(
                children: [
                    // 140-unit ledge centred at (160, 40) -> spans x = 90..230, y = 31..49.
                    (name: "ledge_140", components: (
                        transform: (position: (160.0, 40.0)),
                        tile_strip: (
                            left: "tiles/left.png",
                            center: "tiles/center.png",
                            right: "tiles/right.png",
                            size: (140.0, 18.0),
                        ),
                    )),
                    // 178-unit ledge centred at (160, 90) -> spans x = 71..249, y = 81..99.
                    (name: "ledge_178", components: (
                        transform: (position: (160.0, 90.0)),
                        tile_strip: (
                            left: "tiles/left.png",
                            center: "tiles/center.png",
                            right: "tiles/right.png",
                            size: (178.0, 18.0),
                        ),
                    )),
                    // Ordinary sprite keeps its stretch behaviour intact: 18px tile stretched to 72px (4x).
                    // Centred at (160, 130) -> spans x = 124..196; left 4px band stretches to 16px (124..140).
                    (name: "stretched", components: (
                        transform: (position: (160.0, 130.0)),
                        sprite: (texture: "tiles/left.png", size: (72.0, 18.0)),
                    )),
                ],
            )"##,
        );

    let mut game = Game::new(Arc::new(source), "game/".to_string(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client = match Headless::new(&game.config) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("skipped, no GPU: {e}");
            return;
        }
    };

    client.advance(&mut game, Duration::ZERO);
    let cap = client.capture().unwrap();

    // --- 140-unit ledge: x = 90..230 at y = 40 ---
    // Left cap: 90..108 (90..94 LEFT_EDGE, 94..108 LEFT_BODY)
    assert_near(&cap, (89, 40), BG, "140: outside left");
    assert_near(&cap, (90, 40), LEFT_EDGE, "140: left cap outer edge");
    assert_near(&cap, (93, 40), LEFT_EDGE, "140: left cap edge end");
    assert_near(&cap, (94, 40), LEFT_BODY, "140: left cap body start (unstretched)");
    assert_near(&cap, (107, 40), LEFT_BODY, "140: left cap body end");
    // Full center tile 0: 108..126 (108..112 MID_A, 112..122 MID_B, 122..126 MID_C)
    assert_near(&cap, (109, 40), MID_A, "140: center[0] band A");
    assert_near(&cap, (116, 40), MID_B, "140: center[0] band B");
    assert_near(&cap, (124, 40), MID_C, "140: center[0] band C");
    // Partial final center tile: 198..212 (14 px = 4 MID_A + 10 MID_B; MID_C clipped away!)
    assert_near(&cap, (199, 40), MID_A, "140: partial center band A");
    assert_near(&cap, (203, 40), MID_B, "140: partial center band B");
    assert_near(&cap, (211, 40), MID_B, "140: partial center clipped before band C");
    // Right cap: 212..230 (212..226 RIGHT_BODY, 226..230 RIGHT_EDGE)
    assert_near(&cap, (212, 40), RIGHT_BODY, "140: right cap body start");
    assert_near(&cap, (225, 40), RIGHT_BODY, "140: right cap body end");
    assert_near(&cap, (226, 40), RIGHT_EDGE, "140: right cap outer edge start");
    assert_near(&cap, (229, 40), RIGHT_EDGE, "140: right cap outer edge end");
    assert_near(&cap, (230, 40), BG, "140: outside right");

    // --- 178-unit ledge: x = 71..249 at y = 90 ---
    // Left cap: 71..89
    assert_near(&cap, (70, 90), BG, "178: outside left");
    assert_near(&cap, (71, 90), LEFT_EDGE, "178: left cap outer edge");
    assert_near(&cap, (75, 90), LEFT_BODY, "178: left cap body (unstretched)");
    // 7 full center tiles: 89..215; partial final tile: 215..231 (16 px = 4 MID_A + 10 MID_B + 2 MID_C)
    assert_near(&cap, (216, 90), MID_A, "178: partial center band A");
    assert_near(&cap, (220, 90), MID_B, "178: partial center band B");
    assert_near(&cap, (229, 90), MID_C, "178: partial center retains 2px of band C");
    assert_near(&cap, (230, 90), MID_C, "178: partial center end");
    // Right cap: 231..249 (231..245 RIGHT_BODY, 245..249 RIGHT_EDGE)
    assert_near(&cap, (231, 90), RIGHT_BODY, "178: right cap body start");
    assert_near(&cap, (245, 90), RIGHT_EDGE, "178: right cap outer edge");
    assert_near(&cap, (248, 90), RIGHT_EDGE, "178: right cap outer edge end");
    assert_near(&cap, (249, 90), BG, "178: outside right");

    // --- Ordinary sprite still stretches ---
    assert_near(&cap, (135, 130), LEFT_EDGE, "sprite 4px band stretched to 16px");
    assert_near(&cap, (145, 130), LEFT_BODY, "sprite body starts after stretched band");

    // --- Live resize updates the strip immediately on the next frame ---
    let ledge = game.process.world.singleton("ledge_140").unwrap();
    game.process
        .world
        .set_field(ledge, "tile_strip", "size", Value::Vec2(90.0, 18.0))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let resized = client.capture().unwrap();
    // 90-unit strip centred at 160 -> spans x = 115..205:
    // left cap 115..133, 3 full centers 133..187, right cap 187..205.
    assert_near(&resized, (95, 40), BG, "resized: old left edge cleared");
    assert_near(&resized, (114, 40), BG, "resized: outside new left");
    assert_near(&resized, (115, 40), LEFT_EDGE, "resized: new left cap edge");
    assert_near(&resized, (119, 40), LEFT_BODY, "resized: new left cap body");
    assert_near(&resized, (186, 40), MID_C, "resized: 3rd full center end");
    assert_near(&resized, (187, 40), RIGHT_BODY, "resized: new right cap body");
    assert_near(&resized, (201, 40), RIGHT_EDGE, "resized: new right cap edge");
    assert_near(&resized, (205, 40), BG, "resized: outside new right");
    assert_near(&resized, (225, 40), BG, "resized: old right edge cleared");

    // --- Hiding via `visible: false` hides the strip ---
    game.process
        .world
        .set_field(ledge, "tile_strip", "visible", Value::Bool(false))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let hidden = client.capture().unwrap();
    assert_near(&hidden, (160, 40), BG, "hidden tile_strip is not drawn");
}

#[test]
fn audio_player_headless_spatialization_panning_attenuation_and_rotation() {
    use std::f64::consts::FRAC_PI_2;

    use mycelium_core::{SoundCue, Value, World};
    use sgl_audio::SpatialMix;

    use crate::audio::AudioPlayer;

    let assert_close = |actual: f32, expected: f32, eps: f32, what: &str| {
        assert!(
            (actual - expected).abs() <= eps,
            "{what}: got {actual}, expected {expected} (diff = {})",
            (actual - expected).abs()
        );
    };

    let source = MemorySource::new()
        .with("game.ron", r#"(start_scene: "stage")"#)
        .with(
            "stage.prefab.ron",
            r#"(
                children: [
                    (
                        name: "camera",
                        components: (
                            transform3d: (position: (0.0, 0.0, 0.0)),
                            camera3d: (),
                            audio_listener: (active: true, volume: 1.0, muted: false, paused: false),
                        ),
                    ),
                    (
                        name: "torch",
                        components: (
                            transform3d: (position: (5.0, 0.0, 0.0)),
                            audio_source3d: (clip: "audio/torch.wav", volume: 1.0, range: 10.0, looping: true, playing: true),
                        ),
                    ),
                    (
                        name: "bed",
                        components: (
                            transform3d: (position: (99.0, 0.0, 0.0)),
                            audio_source3d: (clip: "audio/bed.wav", volume: 0.6, range: 0.0, looping: true, playing: true),
                        ),
                    ),
                ],
            )"#,
        )
        .with("audio/torch.wav", "fake-wav-bytes-v1")
        .with("audio/bed.wav", "fake-bed-bytes")
        .with("audio/step.wav", "fake-step-bytes");

    let mut world = World::new(1);
    assert!(world.load_project(&source));
    assert_eq!(world.drain_diagnostics(), []);

    let cam = world.singleton("camera").unwrap();
    let torch = world.singleton("torch").unwrap();
    let bed = world.singleton("bed").unwrap();

    let mut audio = AudioPlayer::headless();
    assert!(audio.engine().is_headless());

    // Initial sync: torch at (+5, 0, 0) with range 10 -> d = 5, t = 0.5, gain = 0.25, hard right (+1).
    audio.sync(&mut world, &source);
    assert!(audio.engine().has_clip("audio/torch.wav"));
    assert!(audio.engine().has_clip("audio/bed.wav"));

    let right_mix = audio.emitter_mix(torch).expect("torch tracked");
    assert_close(right_mix.gain, 0.25, 1e-5, "half-range quadratic attenuation");
    assert_close(right_mix.pan, 1.0, 1e-5, "hard right pan");
    assert_close(right_mix.left_gain, 0.0, 1e-5, "hard right left_gain");
    assert_close(right_mix.right_gain, 0.25, 1e-5, "hard right right_gain");

    // 2D ambient bed (range <= 0) ignores distance and stays centered.
    let bed_mix = audio.emitter_mix(bed).expect("bed tracked");
    assert_close(bed_mix.gain, 0.6, 1e-5, "2D ambient gain");
    assert_close(bed_mix.pan, 0.0, 1e-5, "2D ambient center pan");

    // Move torch to (-5, 0, 0) -> hard left (-1).
    world
        .set_field(torch, "transform3d", "position", Value::Vec3(-5.0, 0.0, 0.0))
        .unwrap();
    audio.sync(&mut world, &source);
    let left_mix = audio.emitter_mix(torch).expect("torch tracked");
    assert_close(left_mix.gain, 0.25, 1e-5, "left half-range attenuation");
    assert_close(left_mix.pan, -1.0, 1e-5, "hard left pan");
    assert_close(left_mix.left_gain, 0.25, 1e-5, "hard left left_gain");
    assert_close(left_mix.right_gain, 0.0, 1e-5, "hard left right_gain");

    // Move torch beyond range -> silent.
    world
        .set_field(torch, "transform3d", "position", Value::Vec3(12.0, 0.0, 0.0))
        .unwrap();
    audio.sync(&mut world, &source);
    assert_eq!(audio.emitter_mix(torch), Some(SpatialMix::SILENT));

    // Rotate listener -90 deg around Y (now facing +X, up +Y -> right is +Z).
    // Place torch at (0, 0, +5) -> hard right; then (0, 0, -5) -> hard left.
    world
        .set_field(
            cam,
            "transform3d",
            "rotation",
            Value::Vec3(0.0, -FRAC_PI_2, 0.0),
        )
        .unwrap();
    world
        .set_field(torch, "transform3d", "position", Value::Vec3(0.0, 0.0, 5.0))
        .unwrap();
    audio.sync(&mut world, &source);
    let rot_right = audio.emitter_mix(torch).expect("torch tracked");
    assert_close(rot_right.gain, 0.25, 1e-5, "rotated right gain");
    assert_close(rot_right.pan, 1.0, 1e-5, "rotated listener pans +Z right");

    world
        .set_field(torch, "transform3d", "position", Value::Vec3(0.0, 0.0, -5.0))
        .unwrap();
    audio.sync(&mut world, &source);
    let rot_left = audio.emitter_mix(torch).expect("torch tracked");
    assert_close(rot_left.gain, 0.25, 1e-5, "rotated left gain");
    assert_close(rot_left.pan, -1.0, 1e-5, "rotated listener pans -Z left");

    // Master volume clamping (0..=2), mute, and pause on audio_listener.
    world
        .set_field(cam, "audio_listener", "volume", Value::Float(5.0))
        .unwrap();
    audio.sync(&mut world, &source);
    assert_close(
        audio.emitter_mix(torch).unwrap().gain,
        0.5,
        1e-5,
        "master volume clamped to 2.0",
    );

    world
        .set_field(cam, "audio_listener", "muted", Value::Bool(true))
        .unwrap();
    audio.sync(&mut world, &source);
    assert_eq!(audio.emitter_mix(torch), Some(SpatialMix::SILENT));

    world
        .set_field(cam, "audio_listener", "muted", Value::Bool(false))
        .unwrap();
    world
        .set_field(cam, "audio_listener", "paused", Value::Bool(true))
        .unwrap();
    audio.sync(&mut world, &source);
    assert_eq!(audio.emitter_mix(torch), Some(SpatialMix::SILENT));

    world
        .set_field(cam, "audio_listener", "paused", Value::Bool(false))
        .unwrap();
    world
        .set_field(cam, "audio_listener", "volume", Value::Float(1.0))
        .unwrap();

    // Disabling an emitter entity removes it cleanly via retain_emitters.
    world.set_enabled(torch, false).unwrap();
    audio.sync(&mut world, &source);
    assert_eq!(audio.emitter_mix(torch), None);
    assert!(audio.emitter_mix(bed).is_some());

    // One-shot cue drains from world and lazily loads its clip.
    world.push_sound_cue(SoundCue {
        clip: "audio/step.wav".to_string(),
        position: Some((0.0, 0.0, 2.0)),
        range: 8.0,
        volume: 0.9,
    });
    assert!(!audio.engine().has_clip("audio/step.wav"));
    audio.sync(&mut world, &source);
    assert!(audio.engine().has_clip("audio/step.wav"));
    assert!(world.drain_sound_cues().is_empty());

    // Hot-reload updates changed clip bytes and drops deleted clips.
    let updated = source.with("audio/torch.wav", "fake-wav-bytes-v2");
    audio.reload_clips(&["audio/torch.wav".to_string()], &updated);
    assert!(audio.engine().has_clip("audio/torch.wav"));

    let deleted = MemorySource::new();
    audio.reload_clips(&["audio/torch.wav".to_string()], &deleted);
    assert!(!audio.engine().has_clip("audio/torch.wav"));
}

#[test]
fn game_step_drives_headless_audio_player_without_touching_hardware() {
    use mycelium_client::{ActionState, App};

    let mut game = game(&[
        ("game.ron", r#"(start_scene: "stage")"#),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (name: "cam", components: (transform3d: (), camera3d: ())),
                    (
                        name: "emitter",
                        components: (
                            transform3d: (position: (4.0, 0.0, 0.0)),
                            audio_source3d: (clip: "audio/hum.wav", range: 8.0, volume: 1.0),
                        ),
                        behaviours: ["ping"],
                    ),
                ],
            )"#,
        ),
        (
            "ping.behaviour.nybl",
            r#"
pub fn on_tick(me, event) {
    play_sound_at("audio/ping.wav", vec3(0.0, 0.0, -2.0), 10.0, 0.8)
    return me
}
"#,
        ),
        ("audio/hum.wav", "hum-bytes"),
        ("audio/ping.wav", "ping-bytes"),
    ]);

    let emitter = game.process.world.singleton("emitter").unwrap();
    game.step(&ActionState::default(), 1.0 / 60.0);

    assert!(game.audio.engine().is_headless());
    assert!(game.audio.engine().has_clip("audio/hum.wav"));
    assert!(game.audio.engine().has_clip("audio/ping.wav"));
    assert!(game.process.world.drain_sound_cues().is_empty());

    // Camera3d fallback listener at origin facing -Z; emitter at (+4, 0, 0) with range 8 -> gain 0.25, pan +1.0.
    let mix = game.audio.emitter_mix(emitter).expect("emitter synced");
    assert!((mix.gain - 0.25).abs() < 1e-5, "got {}", mix.gain);
    assert!((mix.pan - 1.0).abs() < 1e-5, "got {}", mix.pan);
}

#[cfg(all(feature = "editor", not(target_arch = "wasm32")))]
#[test]
fn dev_data_dir_reads_mycelium_data_dir_and_ignores_empty() {
    assert_eq!(crate::parse_dev_data_dir(None), None);
    assert_eq!(crate::parse_dev_data_dir(Some("".into())), None);
    assert_eq!(
        crate::parse_dev_data_dir(Some("/tmp/slot-a".into())),
        Some(std::path::PathBuf::from("/tmp/slot-a"))
    );

    const CHILD_MODE: &str = "MYCELIUM_DEV_DATA_DIR_TEST_CHILD";
    if let Ok(mode) = std::env::var(CHILD_MODE) {
        match mode.as_str() {
            "set" => assert_eq!(
                crate::dev_data_dir(),
                Some(std::path::PathBuf::from("/tmp/mycelium-slot-a"))
            ),
            "empty" | "unset" => assert_eq!(crate::dev_data_dir(), None),
            other => panic!("unexpected child mode: {other}"),
        }
        return;
    }

    let exe = std::env::current_exe().unwrap();
    let test_name = "tests::dev_data_dir_reads_mycelium_data_dir_and_ignores_empty";
    for (mode, value) in [
        ("set", Some("/tmp/mycelium-slot-a")),
        ("empty", Some("")),
        ("unset", None),
    ] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["--exact", test_name]).env(CHILD_MODE, mode);
        match value {
            Some(v) => cmd.env(mycelium_editor::ENV_DATA_DIR, v),
            None => cmd.env_remove(mycelium_editor::ENV_DATA_DIR),
        };
        let output = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child mode `{mode}` failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}
