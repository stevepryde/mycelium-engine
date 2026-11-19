//! The three places this crate meets core API that is landing separately.
//! Each function is the only code to change when it arrives; its doc says
//! what to replace the body with.

use std::collections::BTreeMap;

use mycelium_client::ActionState;
use mycelium_core::{Settings, Target, World};

/// What the client needs from `game.ron` beyond title and tick rate.
pub(crate) struct Presentation {
    /// Logical canvas size in pixels.
    pub canvas: (u32, u32),
    /// Canvas background, `#rrggbb`.
    pub background: String,
    /// Action name to binding names (`mycelium_client::Binding::from_name`).
    pub actions: BTreeMap<String, Vec<String>>,
}

/// SEAM (settings): when `Settings` gains `canvas`, `background` and
/// `actions`, return those three fields and drop the fixed values below.
///
/// Until then: a 960×540 canvas, a dark background, and one action, `flip`,
/// which the example game under `examples/demo` uses.
pub(crate) fn presentation(_settings: &Settings) -> Presentation {
    let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect();
    Presentation {
        canvas: (960, 540),
        background: "#101418".to_string(),
        actions: BTreeMap::from([(
            "flip".to_string(),
            names(&["Space", "MouseLeft", "PadSouth"]),
        )]),
    }
}

/// SEAM (actions): called with every action's state before each
/// `World::step`. When `World::set_action` exists, replace the body with:
///
/// ```ignore
/// for (name, action) in actions.iter() {
///     world.set_action(name, action.held, f64::from(action.value));
/// }
/// ```
///
/// Until then, an action pressed this step is sent as a broadcast event of
/// the same name, when the game declares one.
pub(crate) fn feed_actions(world: &mut World, actions: &ActionState) {
    for (name, action) in actions.iter() {
        if action.pressed && world.definitions().events.contains_key(name) {
            // The event is declared, and a payload left out takes its
            // defaults, so this cannot fail.
            let _ = world.send(name, Target::Broadcast, &[]);
        }
    }
}

/// SEAM (reload): called at a step boundary with the changed files, as paths
/// in the content directory. When `World::reload` exists, replace the body
/// with `world.reload(source, changed)`. Until then, file changes are not
/// applied to the world.
#[cfg(feature = "editor")]
pub(crate) fn reload(
    world: &mut World,
    source: &dyn mycelium_core::ContentSource,
    changed: &[String],
) {
    let _ = (world, source, changed);
}
