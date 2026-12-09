//! Fixed-step authoritative simulation runner, kinematic 3D/2D `sgl-physics` movers,
//! `NavAgent3d` crowd steering, and render-pose interpolation (`mycelium-sim`).

pub mod interpolation;
pub mod movers;
pub mod nav_steering;
pub mod runner;
pub mod tactical;

pub use interpolation::{
    DEFAULT_TELEPORT_THRESHOLD_3D, PrevPose2d, PrevPose3d, PrevTransformCache,
};
pub use movers::{ActorRow2d, ActorRow3d, MoverScratch, step_movers_2d, step_movers_3d};
pub use nav_steering::{NavSlotState, NavSteeringCache, step_nav_agents_3d};
pub use runner::{FrameStepOutcome, SimRunner};
pub use tactical::*;
