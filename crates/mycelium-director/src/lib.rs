//! Director Mode provides a detached camera, world annotations, read-only
//! history, live tuning and an optional view of the agent camera.

pub mod deixis;
pub mod editor;
pub mod flycam;
pub mod hud;
mod hud_panels;
mod hud_toolbar;
mod hud_tuner;
pub mod rewind_ui;
pub mod timeline;
pub mod tuner;
mod tuner_rust;
mod tuner_source;

pub use deixis::{
    DeixisState, GpuPickHit, HoverTarget, PIN_NAV_SEARCH_RADIUS, SELECTION_OUTLINE_HIDDEN_COLOR,
    SELECTION_OUTLINE_VISIBLE_COLOR, ZoneDrag, compute_global_pos,
};
pub use editor::{AnnotationEditor, EditorCommand};
pub use flycam::{
    DirectorFlycam, FLYCAM_DEFAULT_SHIFT_BOOST, FLYCAM_DEFAULT_SPEED, FLYCAM_GLIDE_DURATION,
    FLYCAM_MAX_SPEED, FLYCAM_MIN_SPEED, FlycamInput,
};
pub use hud::{AGENT_PIP_HEIGHT, AGENT_PIP_WIDTH, DirectorController, StatusBarFlags};
pub use rewind_ui::RewindScrubber;
pub use sgl_2d;
pub use tuner::{TuneableFieldItem, TunerDrawer};
