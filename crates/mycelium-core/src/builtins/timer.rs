//! Timers: a `timer` component counts simulated time and sends `timer` to
//! its own entity when its interval has passed.

use crate::{EntityId, FieldType, RecordDef, System, Target, Value, World};

const TIMER: &str = "timer";

pub(crate) fn install(world: &mut World) {
    world
        .declare_component(RecordDef::builtin(
            TIMER,
            "Sends the `timer` event to this entity once `interval` seconds of game time have passed while `running`. A one-shot timer then stops: `running` becomes false and `elapsed` 0, so setting `running` to true starts it again. With `repeat` it fires every `interval` seconds until `running` is set to false. `elapsed` counts seconds towards the next firing; the step the timer is added in counts. Fires at most once per step.",
            vec![
                ("interval", FieldType::Float, Value::Float(1.0)),
                ("repeat", FieldType::Bool, Value::Bool(false)),
                ("running", FieldType::Bool, Value::Bool(true)),
                ("elapsed", FieldType::Float, Value::Float(0.0)),
            ],
        ))
        .expect("the built-in timer component is valid and declared once");
    world
        .declare_event(RecordDef::builtin(
            TIMER,
            "This entity's `timer` component has run for its `interval`.",
            Vec::new(),
        ))
        .expect("the built-in timer event is valid and declared once");
    world.add_system(Box::new(Timers));
}

struct Timers;

impl System for Timers {
    fn run(&mut self, world: &mut World) {
        let dt = world.dt();
        let timers: Vec<EntityId> = world
            .entities_with(&[TIMER])
            .filter(|id| world.effective_enabled(*id))
            .collect();
        for id in timers {
            let field = |name| world.field(id, TIMER, name).cloned();
            let (
                Some(Value::Float(interval)),
                Some(Value::Bool(repeat)),
                Some(Value::Bool(true)),
                Some(Value::Float(elapsed)),
            ) = (
                field("interval"),
                field("repeat"),
                field("running"),
                field("elapsed"),
            )
            else {
                continue;
            };
            let mut elapsed = elapsed + dt;
            let mut running = true;
            // Summing `dt` drifts by rounding; a small fraction of a step
            // keeps a timer from firing one step late.
            if elapsed >= interval - dt * 1e-3 {
                world
                    .send(TIMER, Target::Entity(id), &[])
                    .expect("the timer event has no payload");
                if repeat {
                    elapsed -= interval;
                    if !(0.0..interval).contains(&elapsed) {
                        elapsed = 0.0;
                    }
                } else {
                    elapsed = 0.0;
                    running = false;
                }
            }
            for (name, value) in [
                ("elapsed", Value::Float(elapsed)),
                ("running", Value::Bool(running)),
            ] {
                world
                    .set_field(id, TIMER, name, value)
                    .expect("the timer's fields are declared");
            }
        }
    }
}
