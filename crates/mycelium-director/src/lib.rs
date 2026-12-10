//! In-Game Director Mode (`Tab` God-Mode flycam, `@pin` / `@zone` spatial deixis,
//! 60-second CoW rewind scrubber, `#[tune]` commit-to-source drawer, and `AgentView` PiP)
//! (`mycelium-director`, `DIR-1`..`DIR-7`).

pub mod deixis;
pub mod flycam;
pub mod hud;
mod hud_panels;
mod hud_tuner;
pub mod rewind_ui;
pub mod tuner;
mod tuner_rust;
mod tuner_source;

pub use deixis::{
    DeixisState, GpuPickHit, HoverTarget, PIN_NAV_SEARCH_RADIUS, SELECTION_OUTLINE_HIDDEN_COLOR,
    SELECTION_OUTLINE_VISIBLE_COLOR, ZoneDrag, compute_global_pos,
};
pub use flycam::{
    DirectorFlycam, FLYCAM_DEFAULT_SHIFT_BOOST, FLYCAM_DEFAULT_SPEED, FLYCAM_GLIDE_DURATION,
    FLYCAM_MAX_SPEED, FLYCAM_MIN_SPEED, FlycamInput,
};
pub use hud::{AGENT_PIP_HEIGHT, AGENT_PIP_WIDTH, DirectorController, StatusBarFlags};
pub use rewind_ui::RewindScrubber;
pub use sgl_2d;
pub use tuner::{TuneableFieldItem, TunerDrawer};
