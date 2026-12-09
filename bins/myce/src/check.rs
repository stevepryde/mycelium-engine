//! `myce check`, `myce test`, and `myce audit` implementation (`PROJ-2`, `ARCH-2`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_protocol::{EngineConfig, ReplayTape};

const FORBIDDEN_LOGIC_CRATES: &[&str] = &["wgpu", "sgl-3d", "sgl-2d", "winit", "rodio", "tokio"];

/// Run `myce check`: native + wasm32 check, RON manifest validation, and `ARCH-2` crate guard.
pub fn run_check(project_root: &Path) -> Result<(), String> {
    let cargo = cargo_bin();

    // 1. Validate engine.ron
    let manifest = project_root.join("engine.ron");
    if manifest.is_file() {
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("reading {}: {e}", manifest.display()))?;
        EngineConfig::from_ron_str(&text)?;
        println!("ok: engine.ron");
    }

    // 2. Validate world/**/*.ron and tapes/**/*.tape.ron
    validate_ron_dir(&project_root.join("world"), false)?;
    validate_ron_dir(&project_root.join("tapes"), true)?;

    // 3. Verify game-logic dependency boundary (`ARCH-2`)
    if project_root.join("crates/game-logic/Cargo.toml").is_file() {
        check_forbidden_deps(&cargo, project_root)?;
    }

    // 4. Native cargo check
    run_status(
        Command::new(&cargo)
            .current_dir(project_root)
            .args(["check", "--workspace"]),
        "cargo check --workspace",
    )?;

    // 5. Optional wasm32 check when target is installed
    if has_wasm32_target() {
        if project_root.join("crates/game-logic/Cargo.toml").is_file() {
            run_status(
                Command::new(&cargo).current_dir(project_root).args([
                    "check",
                    "-p",
                    "game-logic",
                    "--target",
                    "wasm32-unknown-unknown",
                ]),
                "cargo check -p game-logic --target wasm32-unknown-unknown",
            )?;
        }
        if project_root.join("shells/client/Cargo.toml").is_file() {
            run_status(
                Command::new(&cargo).current_dir(project_root).args([
                    "check",
                    "-p",
                    "client",
                    "--target",
                    "wasm32-unknown-unknown",
                    "--no-default-features",
                    "--features",
                    "client,render-3d",
                ]),
                "cargo check -p client --target wasm32-unknown-unknown",
            )?;
        }
    } else {
        println!("note: wasm32-unknown-unknown target not installed; skipping wasm32 check");
    }

    println!("myce check passed");
    Ok(())
}

/// Verify `cargo tree -p game-logic` contains zero forbidden host/GPU crates (`ARCH-2`).
pub fn check_forbidden_deps(cargo: &str, project_root: &Path) -> Result<(), String> {
    let output = Command::new(cargo)
        .current_dir(project_root)
        .args(["tree", "-p", "game-logic"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("running cargo tree -p game-logic: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo tree -p game-logic failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let tree = String::from_utf8_lossy(&output.stdout);
    if let Some(hit) = find_forbidden_crate_in_tree(&tree) {
        return Err(format!(
            "ARCH-2 violation: `game-logic` transitively depends on forbidden crate `{hit}`"
        ));
    }
    println!("ok: game-logic dependency boundary (ARCH-2)");
    Ok(())
}

/// Inspect `cargo tree` text output for any crate in [`FORBIDDEN_LOGIC_CRATES`].
#[must_use]
pub fn find_forbidden_crate_in_tree(tree_output: &str) -> Option<&'static str> {
    for line in tree_output.lines() {
        for &forbidden in FORBIDDEN_LOGIC_CRATES {
            let needle = format!("{forbidden} v");
            if let Some(pos) = line.find(&needle) {
                let before_ok = pos == 0 || matches!(line.as_bytes()[pos - 1], b' ' | b'\t' | b'-');
                if before_ok {
                    return Some(forbidden);
                }
            }
        }
    }
    None
}

/// Run `myce test [filter]`.
pub fn run_test(project_root: &Path, filter: Option<&str>) -> Result<(), String> {
    let cargo = cargo_bin();
    let mut cmd = Command::new(cargo);
    cmd.current_dir(project_root).args(["test", "--workspace"]);
    if let Some(f) = filter {
        cmd.args(["--", f]);
    }
    run_status(&mut cmd, "cargo test --workspace")
}

/// Run `myce audit` (Phase 3 headless `audit_region` hook / workspace probe test runner).
pub fn run_audit(project_root: &Path, args: &[String]) -> Result<(), String> {
    println!(
        "myce audit: Phase 3 headless `audit_region` hook (args: {:?}) — running workspace tests",
        args
    );
    if project_root.join("Cargo.toml").is_file() {
        run_test(project_root, None)?;
    }
    Ok(())
}

fn validate_ron_dir(dir: &Path, is_tapes: bool) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut files = Vec::new();
    collect_ron_files(dir, &mut files)?;
    for file in files {
        let text = std::fs::read_to_string(&file)
            .map_err(|e| format!("reading {}: {e}", file.display()))?;
        if is_tapes {
            if file
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".tape.ron"))
            {
                ReplayTape::from_ron_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
            }
        } else {
            ron::from_str::<ron::Value>(&text)
                .map_err(|e| format!("invalid RON in {}: {e}", file.display()))?;
        }
    }
    Ok(())
}

fn collect_ron_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_ron_files(&path, out)?;
        } else if path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ron"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn has_wasm32_target() -> bool {
    let rustup = std::env::var("RUSTUP").unwrap_or_else(|_| "rustup".to_string());
    let Ok(out) = Command::new(rustup)
        .args(["target", "list", "--installed"])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success()
        && String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l.trim() == "wasm32-unknown-unknown")
}

fn run_status(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd
        .status()
        .map_err(|e| format!("failed to run `{label}`: {e}"))?;
    if !status.success() {
        return Err(format!("`{label}` exited with {status}"));
    }
    Ok(())
}

fn cargo_bin() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}
