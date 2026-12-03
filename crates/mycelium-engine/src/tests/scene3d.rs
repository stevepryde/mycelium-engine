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

/// A two-bone column, one metre per bone, rising from the origin. `bend`
/// turns the upper bone a quarter turn towards +X over one second.
fn bending_column() -> Vec<u8> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut joints: Vec<[u16; 4]> = Vec::new();
    let mut indices: Vec<u16> = Vec::new();
    let faces: [([f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1., 0., 0.], [0., 1., 0.], [0., 0., 1.]),
        ([-1., 0., 0.], [0., 0., 1.], [0., 1., 0.]),
        ([0., 1., 0.], [0., 0., 1.], [1., 0., 0.]),
        ([0., -1., 0.], [1., 0., 0.], [0., 0., 1.]),
        ([0., 0., 1.], [1., 0., 0.], [0., 1., 0.]),
        ([0., 0., -1.], [0., 1., 0.], [1., 0., 0.]),
    ];
    for (joint, base) in [(0u16, 0f32), (1, 1.)] {
        for (normal, u, v) in faces {
            let first = positions.len() as u16;
            for (a, b) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
                let p: [f32; 3] = std::array::from_fn(|i| 0.25 * (normal[i] + a * u[i] + b * v[i]));
                positions.push([p[0], base + 0.5 + 2. * p[1], p[2]]);
                normals.push(normal);
                joints.push([joint, 0, 0, 0]);
            }
            indices.extend([0, 1, 2, 0, 2, 3].map(|i| first + i));
        }
    }
    let weights = vec![[1f32, 0., 0., 0.]; positions.len()];
    let identity = [
        1f32, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let mut tip = identity;
    tip[13] = -1.;
    let half = std::f32::consts::FRAC_1_SQRT_2;

    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut view = |bytes: &[u8]| {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": bytes.len()}));
        bin.extend_from_slice(bytes);
        views.len() - 1
    };
    let floats = |values: &[f32]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let flat = |rows: &[[f32; 3]]| floats(&rows.concat());
    let position = view(&flat(&positions));
    let normal = view(&flat(&normals));
    let joint = view(
        &joints
            .concat()
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let weight = view(&floats(&weights.concat()));
    let index = view(
        &indices
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    );
    let bind = view(&floats(&[identity, tip].concat()));
    let times = view(&floats(&[0., 1.]));
    let turns = view(&floats(&[0., 0., 0., 1., 0., 0., -half, half]));
    let count = positions.len();
    let document = json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0, 1]}],
        "nodes": [
            {"name": "Root", "children": [2]},
            {"name": "Column", "mesh": 0, "skin": 0},
            {"name": "Tip", "translation": [0., 1., 0.]},
        ],
        "skins": [{"joints": [0, 2], "inverseBindMatrices": 5}],
        "meshes": [{"primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1, "JOINTS_0": 2, "WEIGHTS_0": 3},
            "indices": 4,
            "material": 0,
        }]}],
        "materials": [{"pbrMetallicRoughness": {
            "baseColorFactor": [1., 1., 1., 1.], "metallicFactor": 0., "roughnessFactor": 1.,
        }}],
        "animations": [{
            "name": "bend",
            "channels": [{"sampler": 0, "target": {"node": 2, "path": "rotation"}}],
            "samplers": [{"input": 6, "output": 7, "interpolation": "LINEAR"}],
        }],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": views,
        "accessors": [
            {"bufferView": position, "componentType": 5126, "count": count, "type": "VEC3",
             "min": [-0.25, 0., -0.25], "max": [0.25, 2., 0.25]},
            {"bufferView": normal, "componentType": 5126, "count": count, "type": "VEC3"},
            {"bufferView": joint, "componentType": 5123, "count": count, "type": "VEC4"},
            {"bufferView": weight, "componentType": 5126, "count": count, "type": "VEC4"},
            {"bufferView": index, "componentType": 5123, "count": indices.len(), "type": "SCALAR"},
            {"bufferView": bind, "componentType": 5126, "count": 2, "type": "MAT4"},
            {"bufferView": times, "componentType": 5126, "count": 2, "type": "SCALAR",
             "min": [0.], "max": [1.]},
            {"bufferView": turns, "componentType": 5126, "count": 2, "type": "VEC4"},
        ],
    });
    container(&document, bin)
}

/// A GLB holding `document` and its binary buffer.
fn container(document: &Json, mut bin: Vec<u8>) -> Vec<u8> {
    let mut text = serde_json::to_vec(document).unwrap();
    while !text.len().is_multiple_of(4) {
        text.push(b' ');
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&((12 + 8 + text.len() + 8 + bin.len()) as u32).to_le_bytes());
    glb.extend_from_slice(&(text.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&text);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    glb
}

#[test]
fn a_clip_bends_a_skinned_model_and_carries_a_bone_attachment() {
    // Camera one metre up, five back: 27.7 pixels per metre at the column.
    let files = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene:"room", canvas:(160,160), background:"#000000")"##,
        )
        .with(
            "room.prefab.ron",
            r##"(children:[
            (components:(camera3d:(), transform3d:(position:(0,1,5)))),
            (components:(directional_light3d:(illuminance:6.0))),
            (components:(mesh3d:(model:"art/column.glb"), transform3d:()), children:[
                (components:(animation3d:(clip:"bend", normalized:true, loop:false, speed:0.0))),
                (components:(bone3d:(bone:"Tip"), mesh3d:(shape:"sphere", color:"#00ff00"),
                    transform3d:(position:(0,1.3,0), scale:(0.3,0.3,0.3)))),
            ]),
        ])"##,
        )
        .with("art/column.glb", bending_column());
    let mut game = Game::new(Arc::new(files), "game/".into(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    let lit = |image: &Capture, x, y| {
        let [r, g, b, _] = image.pixel(x, y).unwrap();
        u32::from(r) + u32::from(g) + u32::from(b) > 60
    };
    let green = |image: &Capture, x, y| {
        let [r, g, b, _] = image.pixel(x, y).unwrap();
        g > 60 && r < g / 2 && b < g / 2
    };

    client.advance(&mut game, Duration::ZERO);
    let upright = client.capture().unwrap();
    assert!(lit(&upright, 80, 66), "the upper bone stands at rest");
    assert!(!lit(&upright, 96, 80), "nothing beside the joint at rest");
    assert!(green(&upright, 80, 44), "the sphere rides above the tip");

    let clip = game
        .process
        .world
        .entities_with(&["animation3d"])
        .next()
        .unwrap();
    let world = &mut game.process.world;
    world
        .set_field(clip, "animation3d", "time", Value::Float(1.0))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let bent = client.capture().unwrap();
    assert!(!lit(&bent, 80, 66), "the upper bone left its rest place");
    assert!(lit(&bent, 96, 80), "the upper bone lies along +X");
    assert!(green(&bent, 116, 80), "the sphere followed the tip bone");

    let world = &mut game.process.world;
    world
        .set_field(
            clip,
            "animation3d",
            "exclude",
            Value::List(vec![Value::Str("Tip".into())]),
        )
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let excluded = client.capture().unwrap();
    assert!(
        lit(&excluded, 80, 66),
        "an excluded bone keeps its rest pose"
    );
    assert!(!lit(&excluded, 96, 80), "an excluded bone does not bend");

    // A fading base clip still shows its whole pose, never part bind pose.
    let world = &mut game.process.world;
    world
        .set_field(clip, "animation3d", "exclude", Value::List(Vec::new()))
        .unwrap();
    world
        .set_field(clip, "animation3d", "weight", Value::Float(0.3))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let faded = client.capture().unwrap();
    assert!(
        !lit(&faded, 80, 66) && lit(&faded, 96, 80),
        "the lowest layer shows in full"
    );
    let reports = game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}

/// A half-metre white quad facing +Z, instanced at x = -1 and x = +1, and a
/// red point light a metre in front of the origin: the model's only light.
fn instanced_quads_with_a_light() -> Vec<u8> {
    let floats = |values: &[f32]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let mut bin = Vec::new();
    let mut views = Vec::new();
    for bytes in [
        floats(&[
            -0.25, -0.25, 0., 0.25, -0.25, 0., 0.25, 0.25, 0., -0.25, 0.25, 0.,
        ]),
        floats(&[0., 0., 1., 0., 0., 1., 0., 0., 1., 0., 0., 1.]),
        [0u16, 1, 2, 0, 2, 3]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect(),
        floats(&[-1., 0., 0., 1., 0., 0.]),
    ] {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        views.push(json!({"buffer": 0, "byteOffset": bin.len(), "byteLength": bytes.len()}));
        bin.extend_from_slice(&bytes);
    }
    let document = json!({
        "asset": {"version": "2.0"},
        "extensionsUsed": ["EXT_mesh_gpu_instancing", "KHR_lights_punctual"],
        "extensions": {"KHR_lights_punctual": {"lights": [
            {"type": "point", "color": [1., 0., 0.], "intensity": 3., "range": 6.},
        ]}},
        "scene": 0,
        "scenes": [{"nodes": [0, 1]}],
        "nodes": [
            {"mesh": 0, "extensions": {"EXT_mesh_gpu_instancing": {"attributes": {"TRANSLATION": 3}}}},
            {"translation": [0., 0., 1.], "extensions": {"KHR_lights_punctual": {"light": 0}}},
        ],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}, "indices": 2, "material": 0}]}],
        "materials": [{"pbrMetallicRoughness": {
            "baseColorFactor": [1., 1., 1., 1.], "metallicFactor": 0., "roughnessFactor": 1.,
        }}],
        "buffers": [{"byteLength": bin.len()}],
        "bufferViews": views,
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
             "min": [-0.25, -0.25, 0.], "max": [0.25, 0.25, 0.]},
            {"bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5123, "count": 6, "type": "SCALAR"},
            {"bufferView": 3, "componentType": 5126, "count": 2, "type": "VEC3"},
        ],
    });
    container(&document, bin)
}

#[test]
fn a_model_places_its_instanced_meshes_and_lights_with_its_entity() {
    // 27.7 pixels per metre at the quads; the entity sits half a metre up.
    let files = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene:"room", canvas:(160,160), background:"#000000")"##,
        )
        .with(
            "room.prefab.ron",
            r##"(children:[
            (components:(camera3d:(), transform3d:(position:(0,0,5)))),
            (components:(environment3d:(ambient:0.0))),
            (components:(mesh3d:(model:"art/pair.glb"), transform3d:(position:(0,0.5,0)))),
        ])"##,
        )
        .with("art/pair.glb", instanced_quads_with_a_light());
    let mut game = Game::new(Arc::new(files), "game/".into(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    client.advance(&mut game, Duration::ZERO);
    let image = client.capture().unwrap();
    for (x, y) in [(52, 66), (108, 66)] {
        let [r, g, b, _] = image.pixel(x, y).unwrap();
        assert!(
            r > 40 && g < r / 3 && b < r / 3,
            "no red-lit instance at ({x},{y}): {r},{g},{b}"
        );
    }
    assert_eq!(
        image.pixel(80, 66),
        image.pixel(4, 4),
        "nothing between the instances"
    );
    let reports = game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}

#[test]
fn hiding_a_parent_hides_descendant_3d_meshes_and_lights() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "room", canvas: (160, 100), background: "#000000")"##,
        ),
        (
            "room.prefab.ron",
            r##"(
                children: [
                    (components: (camera3d: (), transform3d: (position: (0, 0, 5)))),
                    (components: (environment3d: (ambient: 0))),
                    (
                        name: "mesh_group",
                        components: (transform3d: ()),
                        children: [
                            (name: "cube", components: (mesh3d: (color: "#ffffff"), transform3d: ())),
                        ],
                    ),
                    (
                        name: "light_group",
                        components: (transform3d: ()),
                        children: [
                            (name: "lamp", components: (light3d: (color: "#ff0000", intensity: 40, range: 5), transform3d: (position: (0, 0, 2)))),
                        ],
                    ),
                ],
            )"##,
        ),
    ]);
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    let mesh_group = game.process.world.singleton("mesh_group").unwrap();
    let light_group = game.process.world.singleton("light_group").unwrap();

    client.advance(&mut game, Duration::ZERO);
    let lit = client.capture().unwrap();
    let [r, g, b, _] = lit.pixel(80, 50).unwrap();
    assert!(
        r > 100 && r.saturating_sub(g) > 60 && r.saturating_sub(b) > 60,
        "visible mesh + light should be bright red: {r},{g},{b}"
    );
    let bg = lit.pixel(4, 4).unwrap();

    // Hiding the light parent turns off descendant light3d.
    game.process.world.set_visible(light_group, false).unwrap();
    client.advance(&mut game, Duration::ZERO);
    let dark = client.capture().unwrap();
    let [r, _, _, _] = dark.pixel(80, 50).unwrap();
    assert!(r < 20, "hidden light parent must turn off child light: {r}");

    // Restoring light and hiding mesh parent removes the descendant mesh3d.
    game.process.world.set_visible(light_group, true).unwrap();
    game.process.world.set_visible(mesh_group, false).unwrap();
    client.advance(&mut game, Duration::ZERO);
    let no_mesh = client.capture().unwrap();
    assert_eq!(
        no_mesh.pixel(80, 50).unwrap(),
        bg,
        "hidden mesh parent must hide descendant mesh"
    );
}

#[test]
fn component_visible_false_hides_mesh3d_light3d_and_directional_light3d() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "room", canvas: (160, 100), background: "#000000")"##,
        ),
        (
            "room.prefab.ron",
            r##"(
                children: [
                    (components: (camera3d: (), transform3d: (position: (0, 0, 5)))),
                    (components: (environment3d: (ambient: 0))),
                    (name: "cube", components: (mesh3d: (color: "#ffffff", visible: false), transform3d: ())),
                    (name: "lamp", components: (
                        light3d: (color: "#ff0000", intensity: 40, range: 6, visible: false),
                        transform3d: (position: (0, 0, 2)),
                    )),
                    (name: "sun", components: (
                        directional_light3d: (color: "#0000ff", illuminance: 6.0, visible: false),
                        transform3d: (),
                    )),
                ],
            )"##,
        ),
    ]);
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    let cube = game.process.world.singleton("cube").unwrap();
    let lamp = game.process.world.singleton("lamp").unwrap();
    let sun = game.process.world.singleton("sun").unwrap();

    // Hidden mesh renders pure background.
    client.advance(&mut game, Duration::ZERO);
    let frame0 = client.capture().unwrap();
    let bg = frame0.pixel(4, 4).unwrap();
    assert_eq!(
        frame0.pixel(80, 50).unwrap(),
        bg,
        "mesh3d.visible=false must hide mesh"
    );

    // Show mesh, keep both lights hidden -> dark unlit silhouette.
    game.process
        .world
        .set_field(cube, "mesh3d", "visible", Value::Bool(true))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let [r, g, b, _] = client.capture().unwrap().pixel(80, 50).unwrap();
    assert!(
        r < 20 && g < 20 && b < 20,
        "hidden lights must not illuminate: {r},{g},{b}"
    );

    // Show point light -> bright red.
    game.process
        .world
        .set_field(lamp, "light3d", "visible", Value::Bool(true))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let [r, g, b, _] = client.capture().unwrap().pixel(80, 50).unwrap();
    assert!(
        r > 100 && r.saturating_sub(g) > 60 && r.saturating_sub(b) > 60,
        "light3d.visible=true must illuminate red: {r},{g},{b}"
    );

    // Hide point light and show directional light -> bright blue.
    game.process
        .world
        .set_field(lamp, "light3d", "visible", Value::Bool(false))
        .unwrap();
    game.process
        .world
        .set_field(sun, "directional_light3d", "visible", Value::Bool(true))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let [r, g, b, _] = client.capture().unwrap().pixel(80, 50).unwrap();
    assert!(
        b > 100 && b.saturating_sub(r) > 60 && b.saturating_sub(g) > 60,
        "directional_light3d.visible=true must illuminate blue: {r},{g},{b}"
    );
}

#[test]
fn material_override_tints_glows_and_blends_one_instance_without_affecting_its_sibling() {
    let glb = include_bytes!("../../../../examples/switch-room/game/props/crate.glb");
    let files = MemorySource::new()
        .with(
            "game.ron",
            r##"(start_scene: "room", canvas: (240, 160), background: "#0066ff")"##,
        )
        .with(
            "room.prefab.ron",
            r##"(
                children: [
                    (components: (camera3d: (fov_y: 90.0), transform3d: (position: (0, 0.4, 4)))),
                    (name: "env", components: (environment3d: (ambient: 0.6))),
                    (name: "sun", components: (directional_light3d: (illuminance: 4.0))),
                    (name: "left", components: (
                        mesh3d: (model: "art/crate.glb"),
                        transform3d: (position: (-1.1, 0, 0)),
                    )),
                    (name: "right", components: (
                        mesh3d: (model: "art/crate.glb"),
                        material_override: (),
                        transform3d: (position: (1.1, 0, 0)),
                    )),
                ],
            )"##,
        )
        .with("art/crate.glb", glb.to_vec());
    let mut game = Game::new(Arc::new(files), "game/".into(), 7, None);
    game.process.collected = Some(Vec::new());
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");

    let left = game.process.world.singleton("left").unwrap();
    let right = game.process.world.singleton("right").unwrap();
    let env = game.process.world.singleton("env").unwrap();
    let sun = game.process.world.singleton("sun").unwrap();

    // Baseline: identity material_override matches untouched sibling.
    client.advance(&mut game, Duration::ZERO);
    let baseline = client.capture().unwrap();
    let sample_left = |img: &Capture| img.pixel(98, 84).unwrap();
    let sample_right = |img: &Capture| img.pixel(142, 84).unwrap();
    let base_left = sample_left(&baseline);
    let base_right = sample_right(&baseline);
    let bg = baseline.pixel(6, 6).unwrap();
    assert_ne!(base_left, bg, "left crate should be visible");
    assert_ne!(base_right, bg, "right crate should be visible");

    // 1. Albedo tint on right instance turns it red while sibling stays identical.
    game.process
        .world
        .set_field(
            right,
            "material_override",
            "tint",
            Value::Str("#ff0000".into()),
        )
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let tinted = client.capture().unwrap();
    assert_eq!(
        sample_left(&tinted),
        base_left,
        "sibling must remain untouched by tint"
    );
    let [r, g, b, _] = sample_right(&tinted);
    assert!(
        r > 40 && r > g.saturating_add(25) && r > b.saturating_add(25),
        "tinted instance should shift strongly red: {r},{g},{b} (was {base_right:?})"
    );

    // 2. Alpha translucency blends right instance over the blue backdrop while sibling stays opaque.
    game.process
        .world
        .set_field(
            right,
            "material_override",
            "tint",
            Value::Str("#ffffff".into()),
        )
        .unwrap();
    game.process
        .world
        .set_field(right, "material_override", "alpha", Value::Float(0.4))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let translucent = client.capture().unwrap();
    assert_eq!(
        sample_left(&translucent),
        base_left,
        "sibling must remain untouched by alpha"
    );
    let [_, _, b_base, _] = base_right;
    let [_, _, b_trans, _] = sample_right(&translucent);
    assert!(
        b_trans > b_base.saturating_add(30),
        "alpha 0.4 should blend blue backdrop through crate: base={base_right:?} trans={:?} bg={bg:?}",
        sample_right(&translucent)
    );

    // 3. Emissive glow in a completely dark scene lights up right instance only.
    game.process
        .world
        .set_field(env, "environment3d", "ambient", Value::Float(0.0))
        .unwrap();
    game.process
        .world
        .set_field(sun, "directional_light3d", "visible", Value::Bool(false))
        .unwrap();
    game.process
        .world
        .set_field(right, "material_override", "alpha", Value::Float(1.0))
        .unwrap();
    game.process
        .world
        .set_field(
            right,
            "material_override",
            "emissive",
            Value::Str("#00ff00".into()),
        )
        .unwrap();
    game.process
        .world
        .set_field(
            right,
            "material_override",
            "emissive_strength",
            Value::Float(3.0),
        )
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let glowing = client.capture().unwrap();
    let [lr, lg, lb, _] = sample_left(&glowing);
    let [rr, rg, rb, _] = sample_right(&glowing);
    assert!(
        lr < 20 && lg < 20 && lb < 20,
        "unlit sibling must stay dark: {lr},{lg},{lb}"
    );
    assert!(
        rg > 120 && rg > rr.saturating_add(60) && rg > rb.saturating_add(60),
        "emissive override must glow bright green: {rr},{rg},{rb}"
    );

    // 4. `enabled: false` disables override without removing component, and inspect_entity sees 3D transform.
    game.process
        .world
        .set_field(right, "material_override", "enabled", Value::Bool(false))
        .unwrap();
    client.advance(&mut game, Duration::ZERO);
    let disabled = client.capture().unwrap();
    let [dr, dg, db, _] = sample_right(&disabled);
    assert!(
        dr < 20 && dg < 20 && db < 20,
        "enabled=false must clear emissive override: {dr},{dg},{db}"
    );

    // Also verify `inspect_entity` includes `world_transform3d` for entities with `material_override` or `particles3d`.
    let info = call(
        &mut game,
        &mut client,
        "inspect_entity",
        json!({ "entity": left }),
    );
    assert!(info["world_transform3d"].is_object());
    let reports = game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}

#[test]
fn particles3d_emits_visible_glowing_and_blended_particles_and_respects_visibility() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "room", canvas: (160, 120), background: "#000000", tick_rate: 60)"##,
        ),
        (
            "room.prefab.ron",
            r##"(
                children: [
                    (components: (camera3d: (fov_y: 60.0), transform3d: (position: (0, 0, 4)))),
                    (components: (environment3d: (ambient: 0.2, bloom: 0.3))),
                    (name: "sparks", components: (
                        transform3d: (position: (0, 0, 0)),
                        particles3d: (
                            rate: 60.0,
                            burst: 24,
                            lifetime: 0.5,
                            speed: 0.5,
                            spread: 25.0,
                            gravity: (0.0, 0.0, 0.0),
                            size_start: 0.5,
                            size_end: 0.1,
                            color_start: "#ffaa22",
                            color_end: "#ff2200",
                            emissive: 2.5,
                            active: true,
                            visible: true,
                        ),
                    )),
                    (name: "smoke", components: (
                        transform3d: (position: (1.2, 0, 0)),
                        particles3d: (
                            rate: 0.0,
                            burst: 12,
                            lifetime: 0.5,
                            speed: 0.2,
                            spread: 15.0,
                            gravity: (0.0, 0.0, 0.0),
                            size_start: 0.45,
                            size_end: 0.45,
                            color_start: "#aaccff",
                            color_end: "#88aadd",
                            emissive: 0.5,
                            active: true,
                            visible: true,
                        ),
                    )),
                ],
            )"##,
        ),
    ]);
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");
    let sparks = game.process.world.singleton("sparks").unwrap();
    let smoke = game.process.world.singleton("smoke").unwrap();

    // `inspect_entity` reports world_transform3d for particles3d entities.
    let inspected = call(
        &mut game,
        &mut client,
        "inspect_entity",
        json!({ "entity": sparks }),
    );
    assert!(inspected["world_transform3d"].is_object());

    let bright_pixels =
        |img: &Capture, x_range: std::ops::Range<u32>, y_range: std::ops::Range<u32>| {
            x_range
                .flat_map(|x| y_range.clone().map(move |y| img.pixel(x, y).unwrap()))
                .filter(|&[r, g, b, _]| u32::from(r) + u32::from(g) + u32::from(b) > 80)
                .count()
        };

    // Advance several frames: both additive sparks (center) and blended smoke (right) render brightly.
    for _ in 0..4 {
        client.advance(&mut game, Duration::from_millis(50));
    }
    let active_img = client.capture().unwrap();
    let spark_count = bright_pixels(&active_img, 55..105, 35..85);
    let smoke_count = bright_pixels(&active_img, 105..155, 35..85);
    assert!(
        spark_count > 30,
        "expected glowing additive particles near center, got {spark_count} bright pixels"
    );
    assert!(
        smoke_count > 15,
        "expected blended smoke particles on right, got {smoke_count} bright pixels"
    );

    // Setting `particles3d.visible = false` hides particles immediately.
    game.process
        .world
        .set_field(sparks, "particles3d", "visible", Value::Bool(false))
        .unwrap();
    game.process
        .world
        .set_field(smoke, "particles3d", "visible", Value::Bool(false))
        .unwrap();
    client.advance(&mut game, Duration::from_millis(16));
    let hidden_img = client.capture().unwrap();
    assert_eq!(
        bright_pixels(&hidden_img, 40..155, 20..100),
        0,
        "hidden particles3d emitters must draw nothing"
    );

    // Re-show sparks, disable continuous emission (`active = false`), and let particles expire.
    game.process
        .world
        .set_field(sparks, "particles3d", "visible", Value::Bool(true))
        .unwrap();
    game.process
        .world
        .set_field(sparks, "particles3d", "active", Value::Bool(false))
        .unwrap();
    for _ in 0..12 {
        client.advance(&mut game, Duration::from_millis(60));
    }
    let expired_img = client.capture().unwrap();
    assert_eq!(
        bright_pixels(&expired_img, 40..120, 20..100),
        0,
        "inactive emitter particles must expire cleanly after lifetime"
    );

    // Flipping `active: false -> true` re-triggers `burst` immediately.
    game.process
        .world
        .set_field(sparks, "particles3d", "active", Value::Bool(true))
        .unwrap();
    client.advance(&mut game, Duration::from_millis(16));
    let reburst_img = client.capture().unwrap();
    assert!(
        bright_pixels(&reburst_img, 55..105, 35..85) > 20,
        "flipping active false->true must re-trigger burst"
    );

    let reports = game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}

#[test]
fn graphics3d_parses_every_sgl_setting_and_preserves_legacy_defaults() {
    use mycelium_client::{
        AmbientOcclusionQuality, AnisotropicFiltering, Antialiasing, Bloom, ContactShadows,
        DepthOfField, DynamicGiQuality, FogQuality, Frame, FrameRate, FsrQuality, MotionBlur,
        PlanarReflections, RayTracedShadowQuality, ReflectionMethod, RenderPreset, Resolution3d,
        ScreenSpaceIndirect, ScreenSpaceReflections, ShadowQuality, Sharpening, SmaaQuality,
        SoftShadows, ToneMapping, Upscaling, WorldSpaceReflections,
    };

    let mut game = game(&[
        ("game.ron", r#"(start_scene: "room", canvas: (160, 90))"#),
        (
            "room.prefab.ron",
            r#"(children: [
                (name: "cam", components: (camera3d: (), transform3d: (position: (0, 0, 5)))),
                (name: "gfx", components: (graphics3d: ())),
            ])"#,
        ),
    ]);
    let gfx = game.process.world.singleton("gfx").unwrap();

    // Helper to extract a fresh Frame from the world via Drawing.
    let draw_frame = |game: &mut Game| -> (Frame, Vec<mycelium_core::Diagnostic>) {
        let mut frame = Frame::new((160, 90));
        let mut reports = Vec::new();
        game.drawing
            .draw(&game.process.world, &mut frame, 1.0, &mut reports);
        (frame, reports)
    };

    // 1. Default `graphics3d: ()` preserves legacy defaults (Low preset, Canvas, AA Off).
    let (frame, reports) = draw_frame(&mut game);
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
    assert_eq!(frame.scene3d.resolution, Resolution3d::Canvas);
    assert_eq!(frame.scene3d.settings.preset, RenderPreset::Low);
    assert_eq!(frame.scene3d.settings.antialiasing, Antialiasing::Off);
    assert_eq!(frame.scene3d.settings.smaa_quality, SmaaQuality::Medium);
    assert_eq!(frame.scene3d.settings.bloom, Bloom::Preset);
    assert_eq!(frame.scene3d.frame_rate, FrameRate::Display);

    // 2. Legacy `smaa: "high"` with unset `antialiasing` selects SMAA + High quality.
    game.process
        .world
        .set_field(gfx, "graphics3d", "smaa", Value::Str("high".into()))
        .unwrap();
    let (frame, reports) = draw_frame(&mut game);
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
    assert_eq!(frame.scene3d.settings.antialiasing, Antialiasing::Smaa);
    assert_eq!(frame.scene3d.settings.smaa_quality, SmaaQuality::High);

    // 3. Explicit `antialiasing` overrides legacy `smaa`, and every SGL 0.13.0 field parses.
    let overrides: &[(&str, Value)] = &[
        ("preset", Value::Str("high".into())),
        ("resolution", Value::Str("three_quarter".into())),
        ("upscaling", Value::Str("on".into())),
        ("antialiasing", Value::Str("fsr3".into())),
        ("smaa_quality", Value::Str("ultra".into())),
        ("fsr_quality", Value::Str("balanced".into())),
        ("sharpening", Value::Str("on".into())),
        ("sharpness", Value::Float(1.5)), // clamped to 1.0
        ("anisotropic_filtering", Value::Str("16x".into())),
        ("bloom", Value::Str("on".into())),
        ("tone_mapping", Value::Str("agx".into())),
        ("shadow_quality", Value::Str("low".into())),
        ("soft_shadows", Value::Str("on".into())),
        ("ambient_occlusion", Value::Str("ultra".into())),
        ("screen_space_indirect", Value::Str("high".into())),
        ("screen_space_reflections", Value::Str("full".into())),
        ("reflection_method", Value::Str("velvet".into())),
        ("world_space_reflections", Value::Str("all".into())),
        ("planar_reflections", Value::Str("quarter".into())),
        ("hardware_ray_tracing", Value::Bool(true)),
        ("ray_traced_shadows", Value::Bool(true)),
        ("ray_traced_shadow_quality", Value::Str("low".into())),
        ("contact_shadows", Value::Str("long".into())),
        ("occlusion_culling", Value::Bool(true)),
        ("atmosphere", Value::Bool(false)),
        ("fog_quality", Value::Str("low".into())),
        ("dynamic_gi", Value::Str("low".into())),
        ("fog_filter", Value::Bool(false)),
        ("volume_paths", Value::Bool(false)),
        ("heat_distortion", Value::Bool(true)),
        ("depth_of_field", Value::Str("high".into())),
        ("motion_blur", Value::Str("reduced".into())),
        ("frame_rate", Value::Str("144".into())),
    ];
    for (field, val) in overrides {
        game.process
            .world
            .set_field(gfx, "graphics3d", field, val.clone())
            .unwrap();
    }
    let (frame, reports) = draw_frame(&mut game);
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
    let s = frame.scene3d.settings;
    assert_eq!(s.preset, RenderPreset::High);
    assert_eq!(frame.scene3d.resolution, Resolution3d::ThreeQuarter);
    assert_eq!(s.upscaling, Upscaling::On);
    assert_eq!(s.antialiasing, Antialiasing::Fsr3);
    assert_eq!(s.smaa_quality, SmaaQuality::Ultra);
    assert_eq!(s.fsr_quality, FsrQuality::Balanced);
    assert_eq!(s.sharpening, Sharpening::On);
    assert_eq!(s.sharpness, 1.0);
    assert_eq!(s.anisotropic_filtering, AnisotropicFiltering::X16);
    assert_eq!(s.bloom, Bloom::On);
    assert_eq!(s.tone_mapping, ToneMapping::Agx);
    assert_eq!(s.shadow_quality, ShadowQuality::Low);
    assert_eq!(s.soft_shadows, SoftShadows::On);
    assert_eq!(s.ambient_occlusion, AmbientOcclusionQuality::Ultra);
    assert_eq!(s.screen_space_indirect, ScreenSpaceIndirect::High);
    assert_eq!(s.screen_space_reflections, ScreenSpaceReflections::Full);
    assert_eq!(s.reflection_method, ReflectionMethod::Velvet);
    assert_eq!(s.world_space_reflections, WorldSpaceReflections::All);
    assert_eq!(s.planar_reflections, PlanarReflections::Quarter);
    assert!(s.hardware_ray_tracing);
    assert!(s.ray_traced_shadows);
    assert_eq!(s.ray_traced_shadow_quality, RayTracedShadowQuality::Low);
    assert_eq!(s.contact_shadows, ContactShadows::Long);
    assert!(s.occlusion_culling);
    assert!(!s.atmosphere);
    assert_eq!(s.fog_quality, FogQuality::Low);
    assert_eq!(s.dynamic_gi, DynamicGiQuality::Low);
    assert!(!s.fog_filter);
    assert!(!s.volume_paths);
    assert!(s.heat_distortion);
    assert_eq!(s.depth_of_field, DepthOfField::High);
    assert_eq!(s.motion_blur, MotionBlur::Reduced);
    assert_eq!(frame.scene3d.frame_rate, FrameRate::Fps144);

    // 4. Verify all remaining enum variants across AA, resolution, tone mapping, frame rate.
    for (aa_str, aa_exp) in [
        ("preset", Antialiasing::Preset),
        ("off", Antialiasing::Off),
        ("smaa", Antialiasing::Smaa),
        ("taa", Antialiasing::Taa),
        ("fsr2", Antialiasing::Fsr2),
        ("fsr3", Antialiasing::Fsr3),
    ] {
        game.process
            .world
            .set_field(gfx, "graphics3d", "antialiasing", Value::Str(aa_str.into()))
            .unwrap();
        let (frame, reports) = draw_frame(&mut game);
        assert!(reports.is_empty());
        assert_eq!(frame.scene3d.settings.antialiasing, aa_exp);
    }
    for (res_str, res_exp) in [
        ("canvas", Resolution3d::Canvas),
        ("preset", Resolution3d::Preset),
        ("720p", Resolution3d::Hd),
        ("1080p", Resolution3d::FullHd),
        ("native", Resolution3d::Native),
        ("three_quarter", Resolution3d::ThreeQuarter),
        ("half", Resolution3d::Half),
    ] {
        game.process
            .world
            .set_field(gfx, "graphics3d", "resolution", Value::Str(res_str.into()))
            .unwrap();
        let (frame, reports) = draw_frame(&mut game);
        assert!(reports.is_empty());
        assert_eq!(frame.scene3d.resolution, res_exp);
    }
    for (tm_str, tm_exp) in [
        ("khronos_pbr_neutral", ToneMapping::KhronosPbrNeutral),
        ("aces_filmic", ToneMapping::AcesFilmic),
        ("agx", ToneMapping::Agx),
    ] {
        game.process
            .world
            .set_field(gfx, "graphics3d", "tone_mapping", Value::Str(tm_str.into()))
            .unwrap();
        let (frame, reports) = draw_frame(&mut game);
        assert!(reports.is_empty());
        assert_eq!(frame.scene3d.settings.tone_mapping, tm_exp);
    }
    for (fps_str, fps_exp) in [
        ("display", FrameRate::Display),
        ("60", FrameRate::Fps60),
        ("90", FrameRate::Fps90),
        ("120", FrameRate::Fps120),
        ("144", FrameRate::Fps144),
        ("240", FrameRate::Fps240),
    ] {
        game.process
            .world
            .set_field(gfx, "graphics3d", "frame_rate", Value::Str(fps_str.into()))
            .unwrap();
        let (frame, reports) = draw_frame(&mut game);
        assert!(reports.is_empty());
        assert_eq!(frame.scene3d.frame_rate, fps_exp);
    }
}

#[test]
fn rectangle_light_illuminates_mesh_and_advanced_sgl_pipeline_renders_cleanly() {
    let mut game = game(&[
        (
            "game.ron",
            r##"(start_scene: "room", canvas: (160, 100), background: "#000000")"##,
        ),
        (
            "room.prefab.ron",
            r##"(
                children: [
                    (name: "gfx", components: (graphics3d: (
                        preset: "high",
                        antialiasing: "taa",
                        tone_mapping: "agx",
                        shadow_quality: "high",
                        soft_shadows: "on",
                        ambient_occlusion: "medium",
                        screen_space_indirect: "low",
                        screen_space_reflections: "half",
                        reflection_method: "velvet",
                        world_space_reflections: "moving",
                        planar_reflections: "half",
                        contact_shadows: "short",
                        occlusion_culling: true,
                        atmosphere: true,
                        fog_quality: "low",
                        dynamic_gi: "low",
                        fog_filter: true,
                        depth_of_field: "low",
                        motion_blur: "reduced",
                    ))),
                    (name: "cam", components: (
                        camera3d: (
                            fov_y: 60.0,
                            near: 0.1,
                            dof_focus_distance: 5.0,
                            dof_f_number: 4.0,
                            motion_blur_shutter: 0.5,
                        ),
                        transform3d: (position: (0, 0.5, 5)),
                    )),
                    (name: "env", components: (environment3d: (
                        ambient: 0.0,
                        sky_mode: "sky",
                        backdrop_mode: "color",
                        backdrop_color: "#000000",
                        fog_density: 0.01,
                        fog_anisotropy: 0.3,
                        fog_length: 32.0,
                        agx_look: "punchy",
                        exposure_stops: 0.0,
                        auto_exposure: false,
                        local_exposure_highlights: 0.9,
                        local_exposure_shadows: 0.9,
                        ao_radius: 0.6,
                        ssgi_radius: 4.0,
                        grade_temperature: 0.02,
                        grade_post_saturation: 1.05,
                        mist_thin_color: "#445566",
                        mist_dense_color: "#778899",
                        mist_opacity: 0.2,
                        outline_width: 2.0,
                        outline_visible_color: "#00ff00ff",
                    ))),
                    (name: "sun", components: (
                        directional_light3d: (
                            color: "#ffffff",
                            illuminance: 0.5,
                            shadow_distance: 20.0,
                            shadow_cascades: 3,
                            shadow_opacity: 0.9,
                            fog_energy: 1.0,
                            angular_diameter: 1.0,
                        ),
                        transform3d: (rotation: (-0.6, 0.4, 0.0)),
                    )),
                    (name: "rect_light", components: (
                        light3d: (
                            shape: "rect",
                            color: "#ff2200",
                            intensity: 45.0,
                            range: 8.0,
                            width: 1.8,
                            height: 0.9,
                            casts_shadow: true,
                            shadow_opacity: 1.0,
                            specular: 1.0,
                            fog_energy: 0.5,
                        ),
                        transform3d: (position: (0, 0, 2.2)),
                    )),
                    (name: "box", components: (
                        mesh3d: (
                            shape: "box",
                            color: "#ffffff",
                            casts_shadow: true,
                            mobility: "static",
                            outlined: true,
                        ),
                        transform3d: (position: (0, 0, 0)),
                    )),
                    (name: "mirror", components: (
                        mesh3d: (shape: "box", color: "#888888", mobility: "static"),
                        planar_reflector3d: (normal: (0, 1, 0)),
                        transform3d: (position: (0, -1.2, 0), scale: (6, 0.1, 6)),
                    )),
                    (name: "gi", components: (
                        dynamic_gi_volume3d: (spacing: (2, 2, 2), probes_x: 3, probes_y: 2, probes_z: 3),
                        transform3d: (position: (0, 0, 0)),
                    )),
                    (name: "fog_box", components: (
                        fog_volume3d: (size: (4, 2, 4), density: 0.05, color: "#99aacc", edge_fade: 0.2),
                        transform3d: (position: (0, 0, -2)),
                    )),
                    (name: "mist_puff", components: (
                        mist3d: (),
                        transform3d: (position: (0, -0.8, 1.0)),
                    )),
                    (name: "probe", components: (
                        reflection_probe3d: (size: (8, 6, 8), face_size: 64, refresh: "once"),
                        transform3d: (position: (0, 0.5, 0)),
                    )),
                ],
            )"##,
        ),
    ]);
    game.process.collected = Some(Vec::new());
    let mut client =
        Headless::new(&game.config).expect("3D GPU integration needs a headless adapter");

    // Render multiple frames so temporal passes, DDGI, and live probe refresh run cleanly.
    for _ in 0..3 {
        client.advance(&mut game, Duration::from_millis(16));
    }
    let capture = client.capture().unwrap();
    let [r, g, b, _] = capture.pixel(80, 55).unwrap();
    assert!(
        r > 80 && r > g.saturating_add(30) && r > b.saturating_add(30),
        "rectangle light should strongly illuminate the box red: {r},{g},{b}"
    );

    // Switch live to FSR2, FSR3, orthographic camera, and hardware ray tracing without errors.
    let gfx = game.process.world.singleton("gfx").unwrap();
    let cam = game.process.world.singleton("cam").unwrap();
    for (aa, rt) in [("fsr2", false), ("fsr3", true)] {
        game.process
            .world
            .set_field(gfx, "graphics3d", "antialiasing", Value::Str(aa.into()))
            .unwrap();
        game.process
            .world
            .set_field(gfx, "graphics3d", "hardware_ray_tracing", Value::Bool(rt))
            .unwrap();
        game.process
            .world
            .set_field(gfx, "graphics3d", "ray_traced_shadows", Value::Bool(rt))
            .unwrap();
        client.advance(&mut game, Duration::from_millis(16));
        let img = client.capture().unwrap();
        let [r, _, _, _] = img.pixel(80, 55).unwrap();
        assert!(r > 40, "expected lit box under {aa} (rt={rt}), got r={r}");
    }

    // Switch camera3d to orthographic projection and verify clean render.
    game.process
        .world
        .set_field(
            cam,
            "camera3d",
            "projection",
            Value::Str("orthographic".into()),
        )
        .unwrap();
    game.process
        .world
        .set_field(cam, "camera3d", "ortho_height", Value::Float(4.0))
        .unwrap();
    client.advance(&mut game, Duration::from_millis(16));
    let ortho_img = client.capture().unwrap();
    let [r, _, _, _] = ortho_img.pixel(80, 55).unwrap();
    assert!(r > 40, "orthographic camera should render lit box: r={r}");

    let reports = game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}

/// The drawn camera's yaw and the column's tip bend, in radians.
fn yaw_and_bend(frame: &mycelium_client::Frame) -> (f32, f32) {
    let camera = frame.scene3d.camera.expect("a camera is drawn");
    let forward = camera.world.transform_vector3(mycelium_client::Vec3::NEG_Z);
    let yaw = (-forward.x).atan2(-forward.z);
    let column = frame
        .scene3d
        .meshes
        .iter()
        .find_map(|mesh| mesh.deformation.as_ref())
        .expect("the column is posed");
    let (_, tip, _) = column.joints[1].to_scale_rotation_translation();
    let tip = if tip.w < 0.0 { -tip } else { tip };
    (yaw, 2.0 * tip.z.atan2(tip.w))
}

/// The shortest signed turn from `a` to `b`.
fn turn(a: f32, b: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (b - a + PI).rem_euclid(TAU) - PI
}

#[test]
fn a_120hz_display_shows_each_60hz_step_in_even_halves_for_transforms_and_skinned_poses() {
    use mycelium_client::{ActionState, App, Ctx, Frame, Stepping};

    /// The game, keeping what each drawn frame showed.
    struct Recorder {
        game: Game,
        shown: Vec<(f32, f32)>,
    }
    impl App for Recorder {
        fn init(&mut self, ctx: &mut Ctx<'_>) {
            self.game.init(ctx);
        }
        fn frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
            self.game.frame(ctx)
        }
        fn step(&mut self, actions: &ActionState, dt: f32) {
            self.game.step(actions, dt);
        }
        fn draw(&mut self, frame: &mut Frame, alpha: f32) {
            self.game.draw(frame, alpha);
            self.shown.push(yaw_and_bend(frame));
        }
    }

    let files = MemorySource::new()
        .with(
            "game.ron",
            r#"(start_scene:"room", canvas:(64,64), tick_rate:60)"#,
        )
        .with(
            "room.prefab.ron",
            r##"(children:[
            (components:(transform3d:()), children:[
                (components:(camera3d:(), transform3d:(position:(0,1,5)))),
            ]),
            (components:(directional_light3d:(illuminance:6.0))),
            (components:(mesh3d:(model:"art/column.glb"), transform3d:()), children:[
                (components:(animation3d:(clip:"bend", normalized:true, loop:false, speed:0.0))),
            ]),
        ])"##,
        )
        .with("art/column.glb", bending_column());
    let mut game = Game::new(Arc::new(files), "game/".into(), 7, None);
    game.process.collected = Some(Vec::new());
    let world = &game.process.world;
    let camera = world.entities_with(&["camera3d"]).next().unwrap();
    let orbit = world.parent(camera).unwrap();
    let clip = world.entities_with(&["animation3d"]).next().unwrap();

    // Each step, as scripts do: turn the camera rig 0.1 rad, wrapping at
    // ±π like a yaw, and set the clip's progress (its `speed` is 0).
    const YAW_STEP: f32 = 0.1;
    const PROGRESS_STEP: f64 = 0.08;
    let mut k = 0u32;
    game.set_observer(Some(Box::new(move |world| {
        k += 1;
        let yaw = (2.75 + YAW_STEP * k as f32 + std::f32::consts::PI)
            .rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        world
            .set_field(
                orbit,
                "transform3d",
                "rotation",
                Value::Vec3(0., f64::from(yaw), 0.),
            )
            .unwrap();
        world
            .set_field(
                clip,
                "animation3d",
                "time",
                Value::Float((PROGRESS_STEP * f64::from(k)).min(1.0)),
            )
            .unwrap();
    })));
    let mut app = Recorder {
        game,
        shown: Vec::new(),
    };
    let mut client =
        Headless::new(&app.game.config).expect("3D GPU integration needs a headless adapter");

    // 120 Hz frames: every other one runs a step, the rest only draw.
    let display_frame = Duration::from_nanos(8_333_333);
    client.advance(&mut app, Duration::ZERO);
    for _ in 0..16 {
        client.advance(&mut app, display_frame);
    }
    // After the first steps have given every pose a predecessor.
    let shown = &app.shown[5..];
    let bend_step = -(PROGRESS_STEP as f32) * std::f32::consts::FRAC_PI_2;
    let mut crossed = false;
    for pair in shown.windows(2) {
        let ((yaw0, bend0), (yaw1, bend1)) = (pair[0], pair[1]);
        crossed |= yaw0 > 3.0 && yaw1 < -3.0;
        let yaw_turn = turn(yaw0, yaw1);
        assert!(
            (yaw_turn - YAW_STEP / 2.0).abs() < 0.004,
            "the camera turned {yaw_turn} in one display frame: {shown:?}"
        );
        let bend_turn = bend1 - bend0;
        assert!(
            (bend_turn - bend_step / 2.0).abs() < 0.004,
            "the bone bent {bend_turn} in one display frame: {shown:?}"
        );
    }
    assert!(crossed, "the yaw wrapped from +π to −π: {shown:?}");

    // Drawn directly at chosen points through the latest step.
    let alphas = [0.0, 0.25, 0.5, 0.75, 1.0];
    let at: Vec<(f32, f32)> = alphas
        .iter()
        .map(|&alpha| {
            let mut frame = Frame::new(app.game.config.canvas);
            app.game.draw(&mut frame, alpha);
            yaw_and_bend(&frame)
        })
        .collect();
    for (i, &alpha) in alphas.iter().enumerate() {
        let yaw = turn(at[0].0, at[i].0);
        let bend = at[i].1 - at[0].1;
        assert!(
            (yaw - YAW_STEP * alpha).abs() < 0.002,
            "yaw at {alpha}: {at:?}"
        );
        assert!(
            (bend - bend_step * alpha).abs() < 0.002,
            "bend at {alpha}: {at:?}"
        );
    }
    let reports = app.game.process.collected.take().unwrap_or_default();
    assert!(reports.is_empty(), "unexpected reports: {reports:?}");
}
