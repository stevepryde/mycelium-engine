//! Native evidence at the canvas and MCP boundaries.

use super::*;
use mycelium_core::{Value, pack_bundle, unpack_bundle};
use mycelium_editor::{Content, Event, GameMessage, Request, ToolOutcome};
use serde_json::{Value as Json, json};

fn call(game: &mut Game, client: &mut Headless, name: &str, args: Json) -> Json {
    let (request, receiver) = Request::local(name, args);
    game.process.tools.inbox.push_back(Event::Request(request));
    client.advance(game, Duration::ZERO);
    let GameMessage::Response {
        outcome: ToolOutcome::Ok { content },
        ..
    } = receiver.try_recv().unwrap()
    else {
        panic!("{name} failed")
    };
    let Content::Text { text } = &content[0] else {
        panic!("{name} returned no text")
    };
    serde_json::from_str(text).unwrap()
}

#[test]
fn a_child_follows_the_short_rotation_arc_of_its_interpolated_parent() {
    const ROOM: &str = r##"(children:[
            (components:(camera3d:(fov_y:90.0),transform3d:(position:(0,0,5)))),
            (components:(camera3d:(), transform3d:(position:(100,0,5)))),
            (components:(transform3d:(rotation:(0,0,2.0943951))),children:[
                (components:(mesh3d:(color:"#ff0000"), transform3d:(position:(3,0,0),scale:(0.4,0.4,0.4)))),
            ]),
        ])"##;
    let mut game = game(&[
        (
            "game.ron",
            r#"(start_scene:"room", canvas:(240,240), tick_rate:10)"#,
        ),
        ("room.prefab.ron", ROOM),
    ]);
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    let scene = call(&mut game, &mut client, "scene_info", json!({}));
    let cameras = call(
        &mut game,
        &mut client,
        "query_entities",
        json!({"component":"camera3d"}),
    );
    assert_eq!(scene["active_camera3d"], cameras["entities"][0]["id"]);
    let world = &game.process.world;
    let child = world.entities_with(&["mesh3d"]).next().unwrap();
    let parent = world.parent(child).unwrap();
    game.set_observer(Some(Box::new(move |world| {
        world
            .set_field(
                parent,
                "transform3d",
                "rotation",
                Value::Vec3(0., 0., -2.0943951),
            )
            .unwrap();
    })));
    client.advance(&mut game, Duration::from_millis(150));
    let capture = client.capture().unwrap();
    // Halfway from +120° to −120°, the short arc passes through 180°.
    // The child is three metres left of centre; a chord cuts that in half.
    let [r, g, b, _] = capture.pixel(48, 120).unwrap();
    assert!(
        r > 30 && g < r / 2 && b < r / 2,
        "no red child at (-3,0): {r},{g},{b}"
    );
    let entity = call(
        &mut game,
        &mut client,
        "inspect_entity",
        json!({"entity": child}),
    );
    let y = entity["world_transform3d"]["position"]["y"]
        .as_f64()
        .unwrap();
    assert!(
        (y + 2.598).abs() < 0.001,
        "inspector must report authoritative placement: {entity}"
    );
    let moved = ROOM.replace("position:(0,0,5)", "position:(-2,0,5)");
    game.process.source = Arc::new(MemorySource::new().with("room.prefab.ron", moved));
    game.process
        .tools
        .inbox
        .push_back(Event::FilesChanged(vec!["game/room.prefab.ron".into()]));
    client.advance(&mut game, Duration::ZERO);
    // At the new camera the live child projects to (132,182). No tick passed.
    let [r, g, b, _] = client.capture().unwrap().pixel(132, 182).unwrap();
    assert!(
        r > 30 && g < r / 2 && b < r / 2,
        "camera edit missed the next frame: {r},{g},{b}"
    );
}

#[test]
fn a_bundled_model_keeps_both_placements_through_a_failed_reload_and_recovers() {
    const MODEL: &str = "art/crate.glb";
    let glb = include_bytes!("../../../../examples/switch-room/game/props/crate.glb");
    let mut files = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene:"room", canvas:(240,160), background:"#cc00cc")"##,
        )
        .with(
            "room.prefab.ron",
            r#"(children:[
            (components:(camera3d:(fov_y:90.0), transform3d:(position:(0,0.4,4)))),
            (components:(directional_light3d:())),
            (components:(mesh3d:(model:"art/crate.glb"), transform3d:(position:(-1,0,0)))),
            (components:(mesh3d:(model:"art/crate.glb"), transform3d:(position:(1,0,0)))),
        ])"#,
        )
        .with(MODEL, glb.to_vec());
    let packed = pack_bundle(&files).unwrap();
    let mut game = Game::new(
        Arc::new(unpack_bundle(&packed).unwrap()),
        "game/".into(),
        7,
        None,
    );
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    client.advance(&mut game, Duration::ZERO);
    let original = client.capture().unwrap();
    let centers = |image: &Capture| [image.pixel(100, 80).unwrap(), image.pixel(140, 80).unwrap()];
    for pixel in centers(&original) {
        assert!(
            Some(pixel) != original.pixel(8, 8),
            "missing textured crate: {pixel:?}"
        );
    }
    // Keep a live edit and entity identities through both file replacements.
    let id = game
        .process
        .world
        .entities_with(&["mesh3d"])
        .next()
        .unwrap();
    game.process
        .world
        .set_field(id, "mesh3d", "shape", Value::Str("sphere".into()))
        .unwrap();
    let changed = vec![format!("game/{MODEL}")];
    files.insert(MODEL, b"broken".to_vec());
    game.process.source = Arc::new(files.clone());
    game.process
        .tools
        .inbox
        .push_back(Event::FilesChanged(changed.clone()));
    let status = call(&mut game, &mut client, "reload_status", json!({}));
    assert!(
        status["failing"][0].as_str().unwrap().contains(MODEL),
        "{status}"
    );
    assert_eq!(centers(&client.capture().unwrap()), centers(&original));

    // Edit the actual material in the packaged GLB. Black base colour removes
    // the bright painted finish from both instances.
    let len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let mut gltf: Json = serde_json::from_slice(&glb[20..20 + len]).unwrap();
    gltf["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = json!([0, 0, 0, 1]);
    let mut json = serde_json::to_vec(&gltf).unwrap();
    json.resize(json.len().next_multiple_of(4), b' ');
    let mut replacement = glb[..12].to_vec();
    replacement.extend((json.len() as u32).to_le_bytes());
    replacement.extend(b"JSON");
    replacement.extend(json);
    replacement.extend(&glb[20 + len..]);
    let size = replacement.len() as u32;
    replacement[8..12].copy_from_slice(&size.to_le_bytes());
    files.insert(MODEL, replacement);
    game.process.source = Arc::new(files.clone());
    game.process
        .tools
        .inbox
        .push_back(Event::FilesChanged(changed));
    let status = call(&mut game, &mut client, "reload_status", json!({}));
    assert_eq!(status["failing"], json!([]), "{status}");
    let after = client.capture().unwrap();
    for (before, after) in centers(&original).into_iter().zip(centers(&after)) {
        assert!(
            before[..3]
                .iter()
                .zip(&after)
                .any(|(a, b)| a.saturating_sub(*b) > 15),
            "material unchanged: {before:?} → {after:?}"
        );
    }
    assert_eq!(
        game.process
            .world
            .field(id, "mesh3d", "shape")
            .and_then(Value::as_str),
        Some("sphere")
    );
    // Drop each reference to another broken save. The remaining instance
    // still uses the good model. Only the last removal clears the error.
    files.insert(MODEL, b"broken".to_vec());
    game.process.source = Arc::new(files);
    game.process
        .tools
        .inbox
        .push_back(Event::FilesChanged(vec![format!("game/{MODEL}")]));
    client.advance(&mut game, Duration::ZERO);
    let remaining = game
        .process
        .world
        .entities_with(&["mesh3d"])
        .last()
        .unwrap();
    game.process.world.remove(id);
    client.advance(&mut game, Duration::ZERO);
    let status = call(&mut game, &mut client, "reload_status", json!({}));
    assert!(status["failing"][0].as_str().unwrap().contains(MODEL));
    assert_eq!(
        client.capture().unwrap().pixel(140, 80),
        after.pixel(140, 80)
    );
    game.process.world.remove(remaining);
    client.advance(&mut game, Duration::ZERO);
    let status = call(&mut game, &mut client, "reload_status", json!({}));
    assert_eq!(status["failing"], json!([]), "{status}");
}

#[test]
fn live_graphics_settings_smooth_an_existing_mesh_silhouette() {
    let mut game = game(&[
        ("game.ron", r#"(start_scene:"room", canvas:(160,120))"#),
        (
            "room.prefab.ron",
            r##"(children:[
            (components:(graphics3d:())),
            (components:(camera3d:(), transform3d:(position:(0,0,3)))),
            (components:(mesh3d:(color:"#ffffff"), transform3d:(rotation:(0,0,0.4)))),
        ])"##,
        ),
    ]);
    let mut client = Headless::new(&game.config).expect("3D integration requires a GPU");
    client.advance(&mut game, Duration::ZERO);
    let original = client.capture().unwrap();
    let settings = game
        .process
        .world
        .entities_with(&["graphics3d"])
        .next()
        .unwrap();
    game.process
        .world
        .set_field(settings, "graphics3d", "smaa", Value::Str("high".into()))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let smooth = client.capture().unwrap();
    // Compare pixels just outside the previously hard, diagonal silhouette.
    let background = original.pixel(0, 0).unwrap()[0];
    let new_edge_pixels = original
        .rgba
        .chunks_exact(4)
        .zip(smooth.rgba.chunks_exact(4))
        .filter(|(off, on)| off[0] == background && on[0] > background.saturating_add(5))
        .count();
    assert!(
        new_edge_pixels > 12,
        "SMAA smoothed {new_edge_pixels} outside edge pixels"
    );
    game.process.world.remove(settings);
    client.advance(&mut game, Duration::ZERO);
    assert!(
        client.capture().unwrap().rgba == original.rgba,
        "removing settings should restore the original silhouette"
    );
}

#[test]
fn reloading_a_light_prefab_adds_updates_and_removes_its_light_in_the_frame() {
    const PATH: &str = "lights.prefab.ron";
    const EMPTY: &str = "()";
    const RED: &str = r##"(children:[(components:(
        transform3d:(position:(0,0,2)),
        light3d:(color:"#ff0000", intensity:40, range:5),
    ))])"##;

    let mut game = game(&[
        ("game.ron", r#"(start_scene:"room", canvas:(160,100))"#),
        (
            "room.prefab.ron",
            r#"(children:[
                (components:(camera3d:(), transform3d:(position:(0,0,5)))),
                (components:(environment3d:(ambient:0))),
                (components:(mesh3d:())),
                (prefab:"lights"),
            ])"#,
        ),
        (PATH, EMPTY),
    ]);
    let mut client = Headless::new(&game.config).expect("3D lighting needs a headless GPU");
    client.advance(&mut game, Duration::ZERO);
    let pixel = |client: &mut Headless| client.capture().unwrap().pixel(80, 50).unwrap();
    let unlit = pixel(&mut client);

    let mut reload = |content: &str| {
        game.process.source = Arc::new(MemorySource::new().with(PATH, content.as_bytes()));
        game.process
            .tools
            .inbox
            .push_back(Event::FilesChanged(vec![format!("game/{PATH}")]));
        client.advance(&mut game, Duration::ZERO);
        pixel(&mut client)
    };
    let [r, g, b, _] = reload(RED);
    assert!(
        r > 100 && r.saturating_sub(g) > 60 && r.saturating_sub(b) > 60,
        "no red illumination: {r},{g},{b}"
    );

    let [r, g, b, _] = reload(&RED.replace("#ff0000", "#0000ff"));
    assert!(
        b > 100 && b.saturating_sub(r) > 60 && b.saturating_sub(g) > 60,
        "no blue illumination: {r},{g},{b}"
    );

    assert_eq!(reload(EMPTY), unlit, "removed light still draws");
}
