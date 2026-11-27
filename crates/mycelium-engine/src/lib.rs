//! Facade that games depend on. A game's shell names its role's feature and
//! calls that role's entry point with its content directory, and the engine
//! does the rest:
//!
//! - `client`: `run` opens the window (or, built for the browser, the
//!   canvas on the page), advances the world each fixed step and draws its
//!   drawing components each frame.
//! - `server`: `serve` steps the authoritative world with no window and
//!   no GPU.
//!
//! With the `editor` feature either role also connects to the dev host and
//! answers its tools. There is no default feature. `README.md` beside this
//! crate has the details.

#[cfg(feature = "client")]
mod audio;
#[cfg(feature = "client")]
mod client;
#[cfg(all(feature = "client", feature = "editor"))]
mod client_tools;
#[cfg(feature = "client")]
mod draw;
#[cfg(any(feature = "client", feature = "server"))]
mod process;
#[cfg(feature = "client")]
mod remote;
#[cfg(feature = "server")]
mod server;
#[cfg(test)]
mod tests;
#[cfg(all(feature = "editor", any(feature = "client", feature = "server")))]
mod tools;
#[cfg(all(feature = "client", target_arch = "wasm32"))]
mod web;

#[cfg(all(feature = "client", not(target_arch = "wasm32")))]
pub use client::run;
#[cfg(feature = "client")]
pub use client::run_with_observer;
#[cfg(all(feature = "client", feature = "render-3d"))]
pub use draw::ModelRig;
#[cfg(feature = "client")]
pub use mycelium_core::{EntityId, Value, World};
#[cfg(feature = "server")]
pub use server::serve;
#[cfg(all(feature = "client", target_arch = "wasm32"))]
pub use web::run;

/// Why a game could not run.
#[derive(Debug)]
pub enum Error {
    /// The game could not be read: no bundle and no content directory, or a
    /// bundle that cannot be read or unpacked.
    Content(String),
    /// The process was started with arguments it cannot use.
    Arguments(String),
    /// A server could not listen on its port.
    Listen(String),
    /// The window, the GPU or the renderer failed.
    #[cfg(feature = "client")]
    Client(mycelium_client::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Content(problem) => write!(f, "This game could not be loaded: {problem}"),
            Self::Arguments(problem) => problem.fmt(f),
            Self::Listen(problem) => write!(f, "This server could not start: {problem}"),
            #[cfg(feature = "client")]
            Self::Client(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(feature = "client")]
impl From<mycelium_client::Error> for Error {
    fn from(error: mycelium_client::Error) -> Self {
        Self::Client(error)
    }
}
