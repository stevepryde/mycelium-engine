//! Building a game for the browser: the release export, and the dev host's page.
//!
//! The JS glue is generated in process by `wasm-bindgen-cli-support`, never
//! by an installed `wasm-bindgen` command. That crate and the `wasm-bindgen`
//! the game links each require one exact `wasm-bindgen-shared`, and a
//! lockfile holds one, so a dev host and a game resolved by the same
//! `Cargo.lock` (a game repository's dev shell and client shell) cannot
//! disagree about the version.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use mycelium_core::{BUNDLE_FILE, ContentSource, DiskSource, World, unpack_bundle};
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
    let title = title(&unpack_bundle(bundle)?);
    let wasm = build(project, role, Profile::Release)?;
    // Function names for stack traces are what native's stripped symbols
    // are: a quarter of the module.
    write_page(&wasm, &title, true, out_dir)?;
    let path = out_dir.join(BUNDLE_FILE);
    std::fs::write(&path, bundle).map_err(|e| format!("{}: {e}", path.display()))
}

/// Held while a page is written, so that two builds of one role (a
/// `rebuild` beside a `restart_process`) do not write one directory at once.
static PAGE_BUILD: Mutex<()> = Mutex::new(());

/// Build the shell of the role named `name` for the browser, as the dev host
/// runs it (with the `editor` feature, in the dev profile), and write the
/// page, the wasm and its glue to a directory for that role under cargo's
/// target directory, replacing what was there. Returns the directory. The
/// page gets the game's files on the control channel, so no bundle is
/// written.
pub(crate) fn build_page(project: &Path, name: &str, role: &RoleConfig) -> Result<PathBuf, String> {
    let wasm = build(project, role, Profile::Dev)?;
    let pages = wasm
        .parent()
        .ok_or_else(|| format!("{}: no directory", wasm.display()))?
        .join("mycelium-dev");
    let dir = pages.join(name);
    let staging = pages.join(format!("{name}.new"));
    let title = title(&DiskSource::new(project.join("game")));
    let _building = PAGE_BUILD.lock().unwrap_or_else(|e| e.into_inner());
    let io = |e: std::io::Error| format!("{}: {e}", staging.display());
    remove_dir(&staging).map_err(io)?;
    std::fs::create_dir_all(&staging).map_err(io)?;
    // Names kept, so a page's stack traces have them.
    write_page(&wasm, &title, false, &staging)?;
    // Replaced in one step, so a page loading meanwhile gets one build or the other.
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    remove_dir(&dir).map_err(io)?;
    std::fs::rename(&staging, &dir).map_err(io)?;
    Ok(dir)
}

/// Write the glue for `wasm`, the module and the page titled `title` to `out_dir`.
fn write_page(wasm: &Path, title: &str, remove_names: bool, out_dir: &Path) -> Result<(), String> {
    let mut output = Bindgen::new()
        .input_path(wasm)
        .web(true)
        .map_err(glue)?
        .typescript(false)
        .remove_name_section(remove_names)
        // The glue finds the module beside itself, wherever it is hosted.
        .omit_default_module_path(false)
        .out_name(STEM)
        .generate_output()
        .map_err(glue)?;
    // JS that crates embed in the wasm is written beside the glue, in `snippets/`.
    output.emit(out_dir).map_err(glue)?;
    let path = out_dir.join("index.html");
    std::fs::write(&path, PAGE.replace("{{title}}", &escape(title)))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Remove `dir` and everything in it, if it exists.
fn remove_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The title the game in `source` gives its window.
fn title(source: &dyn ContentSource) -> String {
    let mut world = World::new(0);
    world.load_project(source);
    let title = &world.definitions().settings.title;
    if title.is_empty() {
        "Mycelium".to_string()
    } else {
        title.clone()
    }
}

fn glue(error: impl std::fmt::Display) -> String {
    format!("generating the JS glue: {error:#}")
}

/// Text as HTML element content.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;")
}

/// How the shell is built for the browser.
#[derive(Clone, Copy)]
enum Profile {
    /// Release, without features, with [`PROFILE`]: what export ships.
    Release,
    /// The dev profile with the `editor` feature: what the dev host serves.
    Dev,
}

/// Build `role`'s binary for the browser and return the wasm module.
fn build(project: &Path, role: &RoleConfig, profile: Profile) -> Result<PathBuf, String> {
    let package = &role.package;
    let mut cargo = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo
        .current_dir(project)
        .args(["build", "--target", TARGET, "-p", package]);
    match profile {
        Profile::Release => cargo
            .arg("--release")
            .args(PROFILE.iter().flat_map(|value| ["--config", value])),
        Profile::Dev => cargo.args(["--features", "editor"]),
    };
    cargo.arg("--message-format=json-render-diagnostics");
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
