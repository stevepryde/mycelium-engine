//! A known world run through the real client, headless.

use std::sync::Arc;
use std::time::Duration;

use mycelium_client::{Capture, Headless};
use mycelium_core::MemorySource;

use crate::Game;

/// A game built from in-memory content, collecting its reports.
fn game(files: &[(&str, &str)]) -> Game {
    let source = files
        .iter()
        .fold(MemorySource::new(), |source, (path, text)| {
            source.with(path, *text)
        });
    let mut game = Game::new(Arc::new(source), "game/".to_string(), 7);
    game.collected = Some(Vec::new());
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
    assert_eq!(game.world.tick(), 1);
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
    let reports = game.collected.as_ref().unwrap();
    let bad: Vec<_> = reports
        .iter()
        .filter(|r| r.message.contains("nope"))
        .collect();
    assert_eq!(bad.len(), 1, "a bad colour is reported once: {reports:?}");
}

#[cfg(feature = "editor")]
mod editor {
    use mycelium_client::{ActionState, App, Binding, Ctx, Frame, KeyCode, Stepping};
    use mycelium_core::{DiskSource, Value};
    use mycelium_editor::ToolOutcome;
    use serde_json::{Value as Json, json};

    use super::*;

    /// The game with tool calls made from inside its frame, as the dev host's
    /// requests are.
    struct Driven {
        game: Game,
        /// File change notices, as the dev host sends them.
        changes: Vec<Vec<String>>,
        calls: Vec<(&'static str, Json)>,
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
                self.game.files_changed(&paths, ctx);
            }
            for (tool, args) in std::mem::take(&mut self.calls) {
                let answer = self.game.handle(tool, &args, ctx).expect("implemented");
                self.answers.push(answer);
            }
            self.game.frame(ctx)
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
        ("lamp.component.ron", "(fields: (on: (type: Bool)))"),
        ("room.prefab.ron", r#"(children: [(behaviours: ["lamp"])])"#),
        ("lamp.behaviour.nybl", LAMP),
    ];

    const LAMP: &str = "components(\"lamp\")\n\npub fn on_action_pressed(me, event) {\n    if event.action == \"flip\" {\n        me.lamp.on = !me.lamp.on\n    }\n    return me\n}\n";

    fn driven(game: Game) -> (Driven, Headless) {
        let client = Headless::without_gpu(&game.config);
        let driven = Driven {
            game,
            changes: Vec::new(),
            calls: Vec::new(),
            answers: Vec::new(),
            flip_held: Vec::new(),
        };
        (driven, client)
    }

    /// A lamp that toggles on the `flip` action.
    fn lamp_game() -> (Driven, Headless) {
        driven(game(LAMP_GAME))
    }

    fn call(app: &mut Driven, client: &mut Headless, tool: &'static str, args: Json) {
        app.calls.push((tool, args));
        client.advance(app, Duration::from_secs(1));
        let answer = app.answers.last().unwrap();
        assert!(
            matches!(answer, ToolOutcome::Ok { .. }),
            "{tool}: {answer:?}"
        );
    }

    fn lamp_on(app: &Driven) -> bool {
        let world = &app.game.world;
        let lamp = world.entities_with(&["lamp"]).next().unwrap();
        world.field(lamp, "lamp", "on") == Some(&Value::Bool(true))
    }

    #[test]
    fn a_paused_game_steps_exactly_as_asked_and_stays_paused() {
        let (mut app, mut client) = lamp_game();
        client.advance(&mut app, Duration::from_secs(1));
        call(&mut app, &mut client, "pause", json!({}));
        let paused_at = app.game.world.tick();
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.world.tick(), paused_at, "paused");

        call(&mut app, &mut client, "step", json!({ "ticks": 7 }));
        assert_eq!(app.game.world.tick(), paused_at + 7);
        for _ in 0..3 {
            client.advance(&mut app, Duration::from_secs(1));
        }
        assert_eq!(app.game.world.tick(), paused_at + 7, "still paused");

        call(&mut app, &mut client, "resume", json!({}));
        client.advance(&mut app, client.tick());
        assert!(app.game.world.tick() > paused_at + 7, "running again");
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
        call(&mut app, &mut client, "step", json!({}));
        assert!(lamp_on(&app), "the tap reached the step");
        call(&mut app, &mut client, "step", json!({ "ticks": 3 }));
        assert!(lamp_on(&app), "the tap was one press, not several");
        assert_eq!(
            app.flip_held[steps_before..],
            [true, false, false, false],
            "held for exactly one step"
        );

        app.calls
            .push(("inject_input", json!({ "action": "jump" })));
        client.advance(&mut app, Duration::ZERO);
        assert!(
            matches!(app.answers.last(), Some(ToolOutcome::Error { .. })),
            "an undeclared action is refused"
        );
    }

    fn answer_text(app: &Driven) -> String {
        match app.answers.last() {
            Some(ToolOutcome::Ok { content }) => match &content[0] {
                mycelium_editor::Content::Text { text } => text.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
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
        let mut game = Game::new(Arc::new(DiskSource::new(&dir)), "game/".into(), 7);
        game.collected = Some(Vec::new());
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
        let status: Json = serde_json::from_str(&answer_text(&app)).unwrap();

        let flip = &client.input().bindings().actions["flip"];
        assert_eq!(flip, &[Binding::Key(KeyCode::KeyF)], "rebound live");
        let reports = app.game.collected.as_ref().unwrap();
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
        assert_eq!(app.game.world.dt(), 0.1, "the world keeps its rate");
        let failing = status["failing"].as_array().unwrap();
        assert!(
            failing.len() == 1
                && failing[0]
                    .as_str()
                    .unwrap()
                    .starts_with("game/lamp.behaviour.nybl:"),
            "the broken script is failing, with file and line: {status}"
        );

        call(
            &mut app,
            &mut client,
            "inject_input",
            json!({ "action": "flip", "state": "tap" }),
        );
        call(&mut app, &mut client, "step", json!({}));
        assert!(lamp_on(&app), "the last good script still runs");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
