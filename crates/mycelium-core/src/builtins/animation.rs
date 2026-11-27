//! Skeletal animation as data. An `animation3d` child plays one clip of its
//! parent's model; the client samples and blends them. `bone3d` places an
//! entity on a bone and `bone_rotation3d` turns one. This system advances
//! each clip's time and fades its weight where the world has authority.

use crate::{EntityId, FieldType, RecordDef, System, Value, World};

const ANIMATION: &str = "animation3d";

pub(crate) fn declare(world: &mut World) {
    let names = || FieldType::List(Box::new(FieldType::Str));
    let defs = [
        RecordDef::builtin(
            ANIMATION,
            "Plays a clip of the parent entity's `mesh3d` model. `time` advances by `speed` each second; with `normalized` it counts clip lengths instead of seconds. A looping clip wraps; otherwise it holds its last pose (a normalized time stops at 1). `weight` is the target weight and `fade` the seconds a change of 0 to 1 takes; `blend` is the weight shown now. Layers apply in ascending `layer` order: within one layer the clips that pose a bone are mixed in proportion to their weights. The lowest layer is shown in full; each layer above overrides the ones below by its total weight, up to 1. `mask` limits the clip to these bones and everything below them, and `exclude` leaves those bones out. An `additive` clip adds its difference from its first frame instead.",
            vec![
                ("clip", FieldType::Str, Value::Str(String::new())),
                ("time", FieldType::Float, Value::Float(0.0)),
                ("speed", FieldType::Float, Value::Float(1.0)),
                ("normalized", FieldType::Bool, Value::Bool(false)),
                ("loop", FieldType::Bool, Value::Bool(true)),
                ("weight", FieldType::Float, Value::Float(1.0)),
                ("fade", FieldType::Float, Value::Float(0.0)),
                ("blend", FieldType::Float, Value::Float(0.0)),
                ("layer", FieldType::Int, Value::Int(0)),
                ("mask", names(), Value::List(Vec::new())),
                ("exclude", names(), Value::List(Vec::new())),
                ("additive", FieldType::Bool, Value::Bool(false)),
            ],
        ),
        RecordDef::builtin(
            "bone3d",
            "Places this entity relative to a bone of its parent's animated `mesh3d` model instead of the model's origin. Its `transform3d` is an offset in the bone's space.",
            vec![("bone", FieldType::Str, Value::Str(String::new()))],
        ),
        RecordDef::builtin(
            "bone_rotation3d",
            "Turns a bone of the parent entity's `mesh3d` model after its clips are applied: `rotation` (intrinsic XYZ radians, in the model's axes) about the bone's joint, scaled by `weight`. With `absolute` the bone takes that turn from its rest orientation instead, whatever the clips do, as a first-person head or an aimed arm needs.",
            vec![
                ("bone", FieldType::Str, Value::Str(String::new())),
                ("rotation", FieldType::Vec3, Value::Vec3(0.0, 0.0, 0.0)),
                ("weight", FieldType::Float, Value::Float(1.0)),
                ("absolute", FieldType::Bool, Value::Bool(false)),
            ],
        ),
    ];
    for def in defs {
        world
            .declare_component(def.with_replicated(true))
            .expect("built-in animation components are valid and declared once");
    }
}

pub(crate) fn install(world: &mut World) {
    world.add_system(Box::new(Clocks));
}

struct Clocks;

impl System for Clocks {
    fn run(&mut self, world: &mut World) {
        let dt = world.dt();
        let clips: Vec<EntityId> = world
            .entities_with(&[ANIMATION])
            .filter(|id| world.effective_enabled(*id))
            .collect();
        for id in clips {
            let number = |name| world.field(id, ANIMATION, name).and_then(Value::as_f64);
            let flag = |name| world.field(id, ANIMATION, name).and_then(Value::as_bool);
            let (
                Some(time),
                Some(speed),
                Some(normalized),
                Some(looping),
                Some(weight),
                Some(fade),
                Some(blend),
            ) = (
                number("time"),
                number("speed"),
                flag("normalized"),
                flag("loop"),
                number("weight"),
                number("fade"),
                number("blend"),
            )
            else {
                continue;
            };
            let time = advance(time, speed * dt, normalized, looping);
            let blend = if fade > 0.0 {
                blend + (weight - blend).clamp(-dt / fade, dt / fade)
            } else {
                weight
            };
            for (name, value) in [("time", time), ("blend", blend)] {
                world
                    .set_field(id, ANIMATION, name, Value::Float(value))
                    .expect("the animation clock's fields are declared");
            }
        }
    }
}

/// Seconds have no known end here: the client wraps or holds them with the
/// clip's duration. A normalized time wraps or stops at one clip length.
fn advance(time: f64, step: f64, normalized: bool, looping: bool) -> f64 {
    let time = time + step;
    match (normalized, looping) {
        (true, true) if time.is_finite() => time.rem_euclid(1.0),
        (true, false) => time.clamp(0.0, 1.0),
        _ => time,
    }
}

#[cfg(test)]
mod tests {
    use super::advance;

    #[test]
    fn normalized_time_wraps_a_loop_and_holds_a_single_play() {
        assert!((advance(0.9, 0.25, true, true) - 0.15).abs() < 1e-12);
        assert!((advance(0.1, -0.25, true, true) - 0.85).abs() < 1e-12);
        assert_eq!(advance(0.9, 0.25, true, false), 1.0);
        assert_eq!(advance(0.9, 0.25, false, true), 1.15);
    }
}
