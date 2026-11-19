//! Components, events and systems the engine provides to every game.

mod drawing;

use crate::World;

/// Declares the built-in components and events and adds the built-in
/// systems. Called once by [`World::new`].
pub(crate) fn install(world: &mut World) {
    drawing::declare(world);
}
