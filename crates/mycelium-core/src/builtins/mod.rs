//! Components, events and systems the engine provides to every game.
//! `README.md` beside this file is their reference.

mod animation;
mod audio;
mod drawing;
pub(crate) mod motion;
mod shapes;
pub(crate) mod spatial3d;
mod timer;

use crate::{FieldType, RecordDef, Value, World};

/// Declares the built-in components and events and adds the built-in
/// systems. Called once by [`World::new`]. Systems run in this order:
/// movement and collision, timers, then animation clocks.
pub(crate) fn install(world: &mut World) {
    drawing::declare(world);
    audio::declare(world);
    animation::declare(world);
    spatial3d::declare(world);
    world
        .declare_component(RecordDef::builtin(
            "pointer",
            "Local cursor in logical canvas pixels, and its world ray through the drawn 3D camera.",
            vec![
                ("position", FieldType::Vec2, Value::Vec2(0., 0.)),
                ("inside", FieldType::Bool, Value::Bool(false)),
                ("focused", FieldType::Bool, Value::Bool(true)),
                ("capture", FieldType::Bool, Value::Bool(false)),
                ("captured", FieldType::Bool, Value::Bool(false)),
                ("motion", FieldType::Vec2, Value::Vec2(0., 0.)),
                ("press_position", FieldType::Vec2, Value::Vec2(0., 0.)),
                ("press_inside", FieldType::Bool, Value::Bool(false)),
                ("ray_origin", FieldType::Vec3, Value::Vec3(0., 0., 0.)),
                ("ray_direction", FieldType::Vec3, Value::Vec3(0., 0., 0.)),
            ],
        ))
        .expect("built-in pointer is valid and declared once");
    motion::install(world);
    timer::install(world);
    animation::install(world);
}
