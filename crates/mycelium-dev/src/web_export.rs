//! Packaging a game for the browser.
//!
//! The JS glue is generated in process by `wasm-bindgen-cli-support`, never
//! by an installed `wasm-bindgen` command. That crate and the `wasm-bindgen`
//! the game links each require one exact `wasm-bindgen-shared`, and a
//! lockfile holds one, so a dev host and a game resolved by the same
//! `Cargo.lock` (a game repository's dev shell and client shell) cannot
//! disagree about the version.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_core::{BUNDLE_FILE, World, unpack_bundle};
use serde_json::Value;
use wasm_bindgen_cli_support::Bindgen;

/// The page, with `{{title}}` where the game's title goes. It names the
/// glue as `./game.js`.
const PAGE: &str = include_str!("../web/index.html");

/// The glue is `game.js`, the module `game_bg.wasm`.
const STEM: &str = "game";

const TARGET: &str = "wasm32-unknown-unknown";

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
    let title = title(bundle)?;
    let wasm = build(project, package)?;

    let mut output = Bindgen::new()
        .input_path(&wasm)
        .web(true)
        .map_err(glue)?
        .typescript(false)
        // The glue finds the module beside itself, wherever it is hosted.
        .omit_default_module_path(false)
        .out_name(STEM)
        .generate_output()
        .map_err(glue)?;
    output.emit(out_dir).map_err(glue)?;

    let mut files = vec![
        out_dir.join(format!("{STEM}.js")),
        out_dir.join(format!("{STEM}_bg.wasm")),
    ];
    // JS that crates embed in the wasm is written beside the glue.
    list_files(&out_dir.join("snippets"), &mut files)?;
    let mut write = |name: &str, bytes: &[u8]| {
        let path = out_dir.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        files.push(path);
        Ok::<(), String>(())
    };
    write(
        "index.html",
        PAGE.replace("{{title}}", &escape(&title)).as_bytes(),
    )?;
    write(BUNDLE_FILE, bundle)?;
    Ok(files)
}

/// The title the game in `bundle` gives its window.
fn title(bundle: &[u8]) -> Result<String, String> {
    let source = unpack_bundle(bundle)?;
    let mut world = World::new(0);
    world.load_project(&source);
    let title = &world.definitions().settings.title;
    Ok(if title.is_empty() {
        "Mycelium".to_string()
    } else {
        title.clone()
    })
}

fn glue(error: impl std::fmt::Display) -> String {
    format!("generating the JS glue: {error:#}")
}

/// Text as HTML element content.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

/// Build `package`'s binary for the browser in release mode, without the
/// `editor` feature, and return the wasm module.
fn build(project: &Path, package: &str) -> Result<PathBuf, String> {
    let output = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .current_dir(project)
        .args(["build", "--release", "--target", TARGET, "-p", package])
        .arg("--message-format=json-render-diagnostics")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        let tail = lines[lines.len().saturating_sub(200)..].join("\n");
        return Err(format!("build of `{package}` for {TARGET} failed:\n{tail}"));
    }
    let modules: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter(|message| {
            message["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
        })
        .flat_map(|message| {
            let names = message["filenames"].as_array().cloned().unwrap_or_default();
            names
                .into_iter()
                .filter_map(|name| name.as_str().map(PathBuf::from))
                .filter(|path| path.extension().is_some_and(|ext| ext == "wasm"))
                .collect::<Vec<_>>()
        })
        .collect();
    match modules.as_slice() {
        [module] => Ok(module.clone()),
        [] => Err(format!("package `{package}` has no binary")),
        _ => Err(format!("package `{package}` has several binaries")),
    }
}

/// Every file under `dir`, which may not exist.
fn list_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            list_files(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
