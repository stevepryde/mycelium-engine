//! Components that describe how an entity is drawn. They are data only: the
//! client draws them, and a headless process ignores them.
//!
//! Every drawable is placed by its entity's 2D or 3D world transform. `color` is
//! `#rrggbb` or `#rrggbbaa`. In 2D, higher `z` draws on top. `screen: true` places
//! the entity in canvas coordinates, unaffected by the camera.

use crate::{FieldType, RecordDef, Value, World};

pub(crate) fn declare(world: &mut World) {
    let white = || Value::Str("#ffffff".to_string());
    let common = || {
        vec![
            ("color", FieldType::Str, white()),
            ("z", FieldType::Float, Value::Float(0.0)),
            ("screen", FieldType::Bool, Value::Bool(false)),
            ("visible", FieldType::Bool, Value::Bool(true)),
        ]
    };
    let with = |mut first: Vec<(&'static str, FieldType, Value)>| {
        first.extend(common());
        first
    };
    let defs = [
        RecordDef::builtin(
            "rect",
            "A filled rectangle centred on the entity.",
            with(vec![("size", FieldType::Vec2, Value::Vec2(16.0, 16.0))]),
        ),
        RecordDef::builtin(
            "circle",
            "A filled circle centred on the entity.",
            with(vec![("radius", FieldType::Float, Value::Float(8.0))]),
        ),
        RecordDef::builtin(
            "sprite",
            "An image centred on the entity. `texture` is a path in the content directory. A `size` of (0, 0) uses the image's own size. `color` tints it.",
            with(vec![
                ("texture", FieldType::Str, Value::Str(String::new())),
                ("size", FieldType::Vec2, Value::Vec2(0.0, 0.0)),
            ]),
        ),
        RecordDef::builtin(
            "tile_strip",
            "A horizontal tiled strip centred on the entity, with optional fixed left/right end caps and a repeating center tile. A partially filled final center tile is clipped cleanly instead of stretched. `size` is the total `(width, height)` in world/canvas units (`0` uses native tile size). `tile_size` optionally overrides the drawn `(width, height)` of one tile; `(0, 0)` scales tiles uniformly to match strip height.",
            with(vec![
                ("left", FieldType::Str, Value::Str(String::new())),
                ("center", FieldType::Str, Value::Str(String::new())),
                ("right", FieldType::Str, Value::Str(String::new())),
                ("size", FieldType::Vec2, Value::Vec2(0.0, 0.0)),
                ("tile_size", FieldType::Vec2, Value::Vec2(0.0, 0.0)),
            ]),
        ),
        RecordDef::builtin(
            "text",
            "A line of text. `size` is its height in canvas units. `align` is `left`, `center` or `right` of the entity's position.",
            with(vec![
                ("text", FieldType::Str, Value::Str(String::new())),
                ("size", FieldType::Float, Value::Float(16.0)),
                ("align", FieldType::Str, Value::Str("center".to_string())),
            ]),
        ),
        RecordDef::builtin(
            "camera",
            "The view is centred on this entity. With several cameras, the lowest entity id is used. With none, world (0, 0) is the canvas's top-left corner and one world unit is one canvas pixel, so the canvas shows the world from (0, 0) to its (width, height).",
            vec![("zoom", FieldType::Float, Value::Float(1.0))],
        ),
        RecordDef::builtin(
            "mesh3d",
            "Draw a 3D shape or a model. A nonempty model path overrides the shape.",
            vec![
                ("shape", FieldType::Str, Value::Str("box".into())),
                ("model", FieldType::Str, Value::Str(String::new())),
                ("color", FieldType::Str, white()),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "camera3d",
            "Perspective camera looking along local -Z. The camera with the lowest entity id is active.",
            vec![("fov_y", FieldType::Float, Value::Float(60.0))],
        ),
        RecordDef::builtin(
            "directional_light3d",
            "A directional light shining along local -Z.",
            vec![
                ("color", FieldType::Str, white()),
                (
                    "illuminance",
                    FieldType::Float,
                    Value::Float(std::f64::consts::PI),
                ),
                ("shadow_distance", FieldType::Float, Value::Float(0.0)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "light3d",
            "A point or spot light. Spotlights shine along local -Z.",
            vec![
                ("shape", FieldType::Str, Value::Str("point".into())),
                ("color", FieldType::Str, white()),
                ("intensity", FieldType::Float, Value::Float(25.0)),
                ("range", FieldType::Float, Value::Float(7.0)),
                ("radius", FieldType::Float, Value::Float(0.025)),
                ("inner_angle", FieldType::Float, Value::Float(20.0)),
                ("outer_angle", FieldType::Float, Value::Float(35.0)),
                ("casts_shadow", FieldType::Bool, Value::Bool(false)),
                ("fog_energy", FieldType::Float, Value::Float(0.0)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "material_override",
            "Per-instance albedo tint, alpha and emissive override for a mesh3d entity.",
            vec![
                ("tint", FieldType::Str, white()),
                ("alpha", FieldType::Float, Value::Float(1.0)),
                ("emissive", FieldType::Str, Value::Str("#000000".into())),
                ("emissive_strength", FieldType::Float, Value::Float(0.0)),
                ("enabled", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "particles3d",
            "Lightweight 3D billboard particle emitter launching along local +Y.",
            vec![
                ("rate", FieldType::Float, Value::Float(12.0)),
                ("burst", FieldType::Int, Value::Int(0)),
                ("lifetime", FieldType::Float, Value::Float(1.0)),
                ("speed", FieldType::Float, Value::Float(2.0)),
                ("spread", FieldType::Float, Value::Float(30.0)),
                ("gravity", FieldType::Vec3, Value::Vec3(0.0, -4.0, 0.0)),
                ("size_start", FieldType::Float, Value::Float(0.15)),
                ("size_end", FieldType::Float, Value::Float(0.02)),
                ("color_start", FieldType::Str, Value::Str("#ffaa44".into())),
                ("color_end", FieldType::Str, Value::Str("#ff3300".into())),
                ("emissive", FieldType::Float, Value::Float(1.5)),
                ("active", FieldType::Bool, Value::Bool(true)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "environment3d",
            "Hemisphere fill, fog and bloom. The environment with the lowest entity id is used.",
            vec![
                ("sky_color", FieldType::Str, white()),
                ("ground_color", FieldType::Str, Value::Str("#b3b3b3".into())),
                ("ambient", FieldType::Float, Value::Float(0.45)),
                ("fog_color", FieldType::Str, white()),
                ("fog_density", FieldType::Float, Value::Float(0.0)),
                ("bloom", FieldType::Float, Value::Float(0.0)),
            ],
        ),
    ];
    // Graphics preferences belong to the local client, including in a networked game.
    world
        .declare_component(RecordDef::builtin(
            "graphics3d",
            "Local 3D rendering settings. The lowest entity id wins.",
            vec![
                ("resolution", FieldType::Str, Value::Str("canvas".into())),
                ("smaa", FieldType::Str, Value::Str("off".into())),
            ],
        ))
        .expect("built-in graphics settings are valid and declared once");
    for def in defs {
        world
            .declare_component(def.with_replicated(true))
            .expect("built-in drawing components are valid and declared once");
    }
}
