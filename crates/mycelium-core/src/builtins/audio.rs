//! Built-in audio components. They are data only: the client audio driver
//! reads them and drives spatial playback, while a server or headless world
//! ignores them.

use crate::{FieldType, RecordDef, Value, World};

pub(crate) fn declare(world: &mut World) {
    let defs = [
        RecordDef::builtin(
            "audio_listener",
            "3D audio listener placed by its entity's world transform. The lowest live enabled entity with `active: true` wins; otherwise the client falls back to `camera3d`.",
            vec![
                ("active", FieldType::Bool, Value::Bool(true)),
                ("volume", FieldType::Float, Value::Float(1.0)),
                ("muted", FieldType::Bool, Value::Bool(false)),
                ("paused", FieldType::Bool, Value::Bool(false)),
            ],
        ),
        RecordDef::builtin(
            "audio_source3d",
            "A 3D spatial (or 2D ambient when `range <= 0`) audio emitter. `clip` is an asset path relative to the content directory.",
            vec![
                ("clip", FieldType::Str, Value::Str(String::new())),
                ("volume", FieldType::Float, Value::Float(1.0)),
                ("range", FieldType::Float, Value::Float(16.0)),
                ("looping", FieldType::Bool, Value::Bool(true)),
                ("playing", FieldType::Bool, Value::Bool(true)),
            ],
        ),
    ];
    for def in defs {
        world
            .declare_component(def.with_replicated(true))
            .expect("built-in audio components are valid and declared once");
    }
}
