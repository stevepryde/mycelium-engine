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

use crate::config::RoleConfig;

/// The page, with `{{title}}` where the game's title goes. It names the
/// glue as `./game.js`.
const PAGE: &str = include_str!("../web/index.html");

/// The glue is `game.js`, the module `game_bg.wasm`.
const STEM: &str = "game";

const TARGET: &str = "wasm32-unknown-unknown";

/// The browser build's release settings, as cargo `--config` values (see
/// `export::NATIVE_PROFILE`). Symbols are not stripped: that drops the
/// `target_features` section the glue generator reads. LTO at `opt-level`
/// "s" makes Breakout's module 27% smaller than the default release
/// settings (1.85 MB against 2.52 MB) at no measurable cost per frame.
const PROFILE: &[&str] = &[
    "profile.release.strip=\"debuginfo\"",
    "profile.release.lto=true",
    "profile.release.opt-level=\"s\"",
];

/// Build `role`'s shell in the game workspace at `project` for the browser
/// and write a statically hostable directory to `out_dir`: the page, the
/// wasm and its glue, and `bundle` as the game bundle.
pub(crate) fn export_web(
    project: &Path,
    role: &RoleConfig,
    bundle: &[u8],
    out_dir: &Path,
) -> Result<(), String> {
    let title = title(bundle)?;
    let wasm = build(project, role)?;

    let mut output = Bindgen::new()
        .input_path(&wasm)
        .web(true)
        .map_err(glue)?
        .typescript(false)
        // What native's stripped symbols are: function names for stack
        // traces, a quarter of the module.
        .remove_name_section(true)
        // The glue finds the module beside itself, wherever it is hosted.
        .omit_default_module_path(false)
        .out_name(STEM)
        .generate_output()
        .map_err(glue)?;
    // JS that crates embed in the wasm is written beside the glue, in `snippets/`.
    output.emit(out_dir).map_err(glue)?;

    let write = |name: &str, bytes: &[u8]| {
        let path = out_dir.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
    };
    write(
        "index.html",
        PAGE.replace("{{title}}", &escape(&title)).as_bytes(),
    )?;
    write(BUNDLE_FILE, bundle)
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

/// Build `role`'s binary for the browser in release mode, without the
/// `editor` feature, and return the wasm module.
fn build(project: &Path, role: &RoleConfig) -> Result<PathBuf, String> {
    let package = &role.package;
    let mut cargo = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo
        .current_dir(project)
        .args(["build", "--release", "--target", TARGET, "-p", package])
        .args(PROFILE.iter().flat_map(|value| ["--config", value]))
        .arg("--message-format=json-render-diagnostics");
    if let Some(bin) = &role.bin {
        cargo.args(["--bin", bin]);
    }
    let output = cargo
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
        _ => Err(format!(
            "package `{package}` has several binaries; set `bin` in myce.ron"
        )),
    }
}
