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
                ("casts_shadow", FieldType::Bool, Value::Bool(true)),
                ("mobility", FieldType::Str, Value::Str("moving".into())),
                ("outlined", FieldType::Bool, Value::Bool(false)),
            ],
        ),
        RecordDef::builtin(
            "camera3d",
            "Perspective or orthographic camera looking along local -Z. The camera with the lowest entity id is active.",
            vec![
                ("fov_y", FieldType::Float, Value::Float(60.0)),
                ("near", FieldType::Float, Value::Float(0.1)),
                ("far", FieldType::Float, Value::Float(1000.0)),
                (
                    "projection",
                    FieldType::Str,
                    Value::Str("perspective".into()),
                ),
                ("ortho_height", FieldType::Float, Value::Float(10.0)),
                ("cut", FieldType::Bool, Value::Bool(false)),
                ("visibility_mask", FieldType::Int, Value::Int(0)),
                ("dof_focus_distance", FieldType::Float, Value::Float(10.0)),
                ("dof_f_number", FieldType::Float, Value::Float(1.0)),
                ("dof_sensor_height", FieldType::Float, Value::Float(0.01866)),
                ("motion_blur_shutter", FieldType::Float, Value::Float(0.5)),
            ],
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
                ("shadow_cascades", FieldType::Int, Value::Int(2)),
                ("shadow_opacity", FieldType::Float, Value::Float(1.0)),
                ("fog_energy", FieldType::Float, Value::Float(1.0)),
                ("angular_diameter", FieldType::Float, Value::Float(0.53)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "light3d",
            "A point, spot or rectangle light. Spot and rectangle lights shine along local -Z (width along local +X).",
            vec![
                ("shape", FieldType::Str, Value::Str("point".into())),
                ("color", FieldType::Str, white()),
                ("intensity", FieldType::Float, Value::Float(25.0)),
                ("range", FieldType::Float, Value::Float(7.0)),
                ("radius", FieldType::Float, Value::Float(0.025)),
                ("inner_angle", FieldType::Float, Value::Float(20.0)),
                ("outer_angle", FieldType::Float, Value::Float(35.0)),
                ("width", FieldType::Float, Value::Float(1.0)),
                ("height", FieldType::Float, Value::Float(1.0)),
                ("casts_shadow", FieldType::Bool, Value::Bool(false)),
                ("shadow_opacity", FieldType::Float, Value::Float(1.0)),
                ("specular", FieldType::Float, Value::Float(1.0)),
                ("fog_energy", FieldType::Float, Value::Float(0.0)),
                ("baked", FieldType::Bool, Value::Bool(false)),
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
            "Hemisphere fill, procedural sky, fog, mist, exposure, color grading, bloom and outlines. The environment with the lowest entity id is used.",
            vec![
                ("sky_color", FieldType::Str, white()),
                ("ground_color", FieldType::Str, Value::Str("#b3b3b3".into())),
                ("ambient", FieldType::Float, Value::Float(0.45)),
                ("fog_color", FieldType::Str, white()),
                ("fog_density", FieldType::Float, Value::Float(0.0)),
                ("fog_anisotropy", FieldType::Float, Value::Float(0.2)),
                ("fog_ambient", FieldType::Float, Value::Float(0.3)),
                ("fog_height", FieldType::Float, Value::Float(0.0)),
                ("fog_height_falloff", FieldType::Float, Value::Float(0.0)),
                ("fog_length", FieldType::Float, Value::Float(64.0)),
                ("fog_start", FieldType::Float, Value::Float(0.0)),
                ("fog_sky_affect", FieldType::Float, Value::Float(1.0)),
                ("atmosphere", FieldType::Bool, Value::Bool(false)),
                ("bloom", FieldType::Float, Value::Float(0.0)),
                ("sky_mode", FieldType::Str, Value::Str("color".into())),
                ("sky_ground_height", FieldType::Float, Value::Float(0.0)),
                ("sky_rayleigh", FieldType::Float, Value::Float(1.0)),
                ("sky_mie", FieldType::Float, Value::Float(1.0)),
                ("sky_ozone", FieldType::Float, Value::Float(1.0)),
                (
                    "sky_ground_albedo",
                    FieldType::Str,
                    Value::Str("#959595".into()),
                ),
                ("sky_sun_disc", FieldType::Float, Value::Float(1.0)),
                (
                    "sky_aerial_perspective",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("backdrop_mode", FieldType::Str, Value::Str(String::new())),
                ("backdrop_color", FieldType::Str, Value::Str(String::new())),
                ("backdrop_yaw", FieldType::Float, Value::Float(0.0)),
                ("backdrop_brightness", FieldType::Float, Value::Float(1.0)),
                ("diffuse_env_yaw", FieldType::Float, Value::Float(0.0)),
                ("diffuse_env_intensity", FieldType::Float, Value::Float(1.0)),
                ("reflection_env_yaw", FieldType::Float, Value::Float(0.0)),
                (
                    "reflection_env_intensity",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("baked_lighting", FieldType::Bool, Value::Bool(true)),
                (
                    "mist_thin_color",
                    FieldType::Str,
                    Value::Str("#000000".into()),
                ),
                (
                    "mist_dense_color",
                    FieldType::Str,
                    Value::Str("#000000".into()),
                ),
                ("mist_opacity", FieldType::Float, Value::Float(0.0)),
                ("mist_width", FieldType::Float, Value::Float(1.0)),
                ("mist_height", FieldType::Float, Value::Float(1.0)),
                (
                    "mist_drift",
                    FieldType::Vec2,
                    Value::Vec2(-0.025 / 7.0, 0.035 / 3.0),
                ),
                ("exposure_stops", FieldType::Float, Value::Float(0.0)),
                ("auto_exposure", FieldType::Bool, Value::Bool(false)),
                (
                    "auto_exposure_speed_brighten",
                    FieldType::Float,
                    Value::Float(3.0),
                ),
                (
                    "auto_exposure_speed_darken",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("auto_exposure_min", FieldType::Float, Value::Float(-32.0)),
                ("auto_exposure_max", FieldType::Float, Value::Float(32.0)),
                (
                    "local_exposure_highlights",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                (
                    "local_exposure_shadows",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("ao_radius", FieldType::Float, Value::Float(0.5)),
                ("ssgi_radius", FieldType::Float, Value::Float(5.0)),
                ("shadow_softness", FieldType::Float, Value::Float(1.0)),
                ("agx_look", FieldType::Str, Value::Str("none".into())),
                ("grade_temperature", FieldType::Float, Value::Float(0.0)),
                ("grade_tint", FieldType::Float, Value::Float(0.0)),
                ("grade_hue", FieldType::Float, Value::Float(0.0)),
                ("grade_post_saturation", FieldType::Float, Value::Float(1.0)),
                ("grade_midtones_start", FieldType::Float, Value::Float(0.2)),
                ("grade_midtones_end", FieldType::Float, Value::Float(0.7)),
                (
                    "grade_shadows_saturation",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                (
                    "grade_shadows_contrast",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("grade_shadows_gamma", FieldType::Float, Value::Float(1.0)),
                ("grade_shadows_gain", FieldType::Float, Value::Float(1.0)),
                ("grade_shadows_lift", FieldType::Float, Value::Float(0.0)),
                (
                    "grade_midtones_saturation",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                (
                    "grade_midtones_contrast",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("grade_midtones_gamma", FieldType::Float, Value::Float(1.0)),
                ("grade_midtones_gain", FieldType::Float, Value::Float(1.0)),
                ("grade_midtones_lift", FieldType::Float, Value::Float(0.0)),
                (
                    "grade_highlights_saturation",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                (
                    "grade_highlights_contrast",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                (
                    "grade_highlights_gamma",
                    FieldType::Float,
                    Value::Float(1.0),
                ),
                ("grade_highlights_gain", FieldType::Float, Value::Float(1.0)),
                ("grade_highlights_lift", FieldType::Float, Value::Float(0.0)),
                ("outline_width", FieldType::Float, Value::Float(0.0)),
                (
                    "outline_visible_color",
                    FieldType::Str,
                    Value::Str("#ffffffff".into()),
                ),
                (
                    "outline_hidden_color",
                    FieldType::Str,
                    Value::Str("#ffffff66".into()),
                ),
            ],
        ),
        RecordDef::builtin(
            "dynamic_gi_volume3d",
            "Dynamic diffuse GI probe lattice (DDGI). The lowest visible entity id is used.",
            vec![
                ("spacing", FieldType::Vec3, Value::Vec3(2.0, 2.0, 2.0)),
                ("probes_x", FieldType::Int, Value::Int(8)),
                ("probes_y", FieldType::Int, Value::Int(4)),
                ("probes_z", FieldType::Int, Value::Int(8)),
                ("centered", FieldType::Bool, Value::Bool(true)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "fog_volume3d",
            "Localized volumetric fog box placed by transform3d.",
            vec![
                ("size", FieldType::Vec3, Value::Vec3(2.0, 2.0, 2.0)),
                ("density", FieldType::Float, Value::Float(1.0)),
                ("color", FieldType::Str, white()),
                ("edge_fade", FieldType::Float, Value::Float(0.1)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "mist3d",
            "Animated ground mist billboard placed at transform3d position, styled by environment3d.mist_*.",
            vec![("visible", FieldType::Bool, Value::Bool(true))],
        ),
        RecordDef::builtin(
            "planar_reflector3d",
            "Planar mirror or water reflector bound to this entity's opaque/masked mesh3d materials.",
            vec![
                ("normal", FieldType::Vec3, Value::Vec3(0.0, 1.0, 0.0)),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
        RecordDef::builtin(
            "reflection_probe3d",
            "Live GPU-captured specular reflection probe placed by transform3d.",
            vec![
                ("size", FieldType::Vec3, Value::Vec3(10.0, 10.0, 10.0)),
                ("blend", FieldType::Vec3, Value::Vec3(0.5, 0.5, 0.5)),
                ("box_projection", FieldType::Bool, Value::Bool(true)),
                ("proxy_size", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("face_size", FieldType::Int, Value::Int(128)),
                ("hidden_groups", FieldType::Int, Value::Int(0)),
                ("refresh", FieldType::Str, Value::Str("once".into())),
                ("visible", FieldType::Bool, Value::Bool(true)),
            ],
        ),
    ];
    // Graphics preferences belong to the local client, including in a networked game.
    world
        .declare_component(RecordDef::builtin(
            "graphics3d",
            "Local 3D rendering settings (full SGL3D Settings + FrameRate). The lowest entity id wins.",
            vec![
                ("preset", FieldType::Str, Value::Str("low".into())),
                ("resolution", FieldType::Str, Value::Str("canvas".into())),
                ("upscaling", FieldType::Str, Value::Str("off".into())),
                ("antialiasing", FieldType::Str, Value::Str(String::new())),
                ("smaa", FieldType::Str, Value::Str("off".into())),
                ("smaa_quality", FieldType::Str, Value::Str(String::new())),
                ("fsr_quality", FieldType::Str, Value::Str("quality".into())),
                ("sharpening", FieldType::Str, Value::Str("preset".into())),
                ("sharpness", FieldType::Float, Value::Float(0.8)),
                (
                    "anisotropic_filtering",
                    FieldType::Str,
                    Value::Str("8x".into()),
                ),
                ("bloom", FieldType::Str, Value::Str("preset".into())),
                (
                    "tone_mapping",
                    FieldType::Str,
                    Value::Str("khronos_pbr_neutral".into()),
                ),
                ("shadow_quality", FieldType::Str, Value::Str("high".into())),
                ("soft_shadows", FieldType::Str, Value::Str("preset".into())),
                (
                    "ambient_occlusion",
                    FieldType::Str,
                    Value::Str("off".into()),
                ),
                (
                    "screen_space_indirect",
                    FieldType::Str,
                    Value::Str("off".into()),
                ),
                (
                    "screen_space_reflections",
                    FieldType::Str,
                    Value::Str("off".into()),
                ),
                (
                    "reflection_method",
                    FieldType::Str,
                    Value::Str("crystal".into()),
                ),
                (
                    "world_space_reflections",
                    FieldType::Str,
                    Value::Str("off".into()),
                ),
                (
                    "planar_reflections",
                    FieldType::Str,
                    Value::Str("half".into()),
                ),
                ("hardware_ray_tracing", FieldType::Bool, Value::Bool(false)),
                ("ray_traced_shadows", FieldType::Bool, Value::Bool(false)),
                (
                    "ray_traced_shadow_quality",
                    FieldType::Str,
                    Value::Str("preset".into()),
                ),
                ("contact_shadows", FieldType::Str, Value::Str("off".into())),
                ("occlusion_culling", FieldType::Bool, Value::Bool(false)),
                ("atmosphere", FieldType::Bool, Value::Bool(true)),
                ("fog_quality", FieldType::Str, Value::Str("high".into())),
                ("dynamic_gi", FieldType::Str, Value::Str("high".into())),
                ("fog_filter", FieldType::Bool, Value::Bool(true)),
                ("volume_paths", FieldType::Bool, Value::Bool(true)),
                ("heat_distortion", FieldType::Bool, Value::Bool(false)),
                ("depth_of_field", FieldType::Str, Value::Str("off".into())),
                ("motion_blur", FieldType::Str, Value::Str("off".into())),
                ("frame_rate", FieldType::Str, Value::Str("display".into())),
            ],
        ))
        .expect("built-in graphics settings are valid and declared once");
    for def in defs {
        world
            .declare_component(def.with_replicated(true))
            .expect("built-in drawing components are valid and declared once");
    }
}
