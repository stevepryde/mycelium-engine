//! Packaging a game for the browser.

use std::path::{Path, PathBuf};

/// Build the cargo package `package` of the game workspace at `project` for
/// the browser and write a statically hostable directory to `out_dir`: the
/// page, the wasm and its glue, and `bundle` as the game bundle. Returns the
/// files written.
pub fn export_web(
    project: &Path,
    package: &str,
    bundle: &[u8],
    out_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let _ = (project, package, bundle, out_dir);
    Err("the browser export is not built yet".to_string())
}
