//! Zero-copy 64-byte-aligned `game.bundle` (`MYCEBNDL`) archive reader (`PROJ-6`).
//!
//! Re-exported from [`mycelium_schema::bundle`] so `mycelium-world`, `mycelium-render`,
//! `mycelium-engine`, and `mycelium-dev` share one `Arc<[u8]>`-backed reader.

pub use mycelium_schema::bundle::{
    BUNDLE_ALIGNMENT, BUNDLE_FILENAME, BUNDLE_MAGIC, BUNDLE_VERSION, BundleEntry, BundleReader,
};
