//! Components, events and systems the engine provides to every game.
//! `README.md` beside this file is their reference.

mod drawing;
mod motion;
mod shapes;
mod timer;

use crate::World;

/// Declares the built-in components and events and adds the built-in
/// systems. Called once by [`World::new`]. Systems run in this order:
/// movement and collision, then timers.
pub(crate) fn install(world: &mut World) {
    drawing::declare(world);
    motion::install(world);
    timer::install(world);
}
