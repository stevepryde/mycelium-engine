//! `myce check`, `myce test`, and `myce audit` implementation (`PROJ-2`, `ARCH-2`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_dev::{AssetCompiler, AssetIngestSummary, validate_wgsl_shaders_dir};
use mycelium_protocol::{EngineConfig, ReplayTape, Severity};

const FORBIDDEN_LOGIC_CRATES: &[&str] = &[
    "wgpu",
    "naga",
    "sgl-3d",
    "sgl-post-fx",
    "sgl-2d",
    "winit",
    "rodio",
    "symphonia",
    "rmcp",
    "tokio",
];
pub const ENV_AUDIT_REGION: &str = "MYCELIUM_AUDIT_REGION";
pub const ENV_AUDIT_CHUNKS: &str = "MYCELIUM_AUDIT_CHUNKS";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditOptions {
    pub region: Option<String>,
    pub chunks: Option<String>,
}

/// Run `myce check`: native + wasm32 check, RON manifest validation, asset ingestion, and `ARCH-2` crate guard.
pub fn run_check(project_root: &Path) -> Result<(), String> {
    let cargo = cargo_bin();

    // 1. Validate engine.ron, world/**/*.ron, and tapes/**/*.tape.ron
    validate_project_ron(project_root)?;

    // 2. Validate & ingest assets/ (`PROJ-3`..`PROJ-5`)
    validate_project_assets(project_root)?;

    // 2b. Validate shaders/**/*.wgsl syntax & loop budgets (`PROJ-2`, `REN-9`)
    let shader_count = validate_wgsl_shaders_dir(project_root)?;
    if shader_count > 0 {
        println!("ok: shaders ({shader_count} .wgsl validated)");
    }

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

/// Run `myce test [filter]`: workspace Rust unit/probe tests + headless `tapes/*.tape.ron` digest replays (`PROJ-2`, `AGT-12`).
pub fn run_test(project_root: &Path, filter: Option<&str>) -> Result<(), String> {
    validate_ron_dir(&project_root.join("tapes"), true)?;
    let cargo = cargo_bin();
    let mut cmd = Command::new(&cargo);
    cmd.current_dir(project_root).args(["test", "--workspace"]);
    if let Some(f) = filter {
        cmd.args(["--", f]);
    }
    run_status(&mut cmd, "cargo test --workspace")?;

    let tapes_dir = project_root.join("tapes");
    if tapes_dir.is_dir() && project_root.join("shells/client/Cargo.toml").is_file() {
        let mut tape_files = Vec::new();
        collect_ron_files(&tapes_dir, &mut tape_files)?;
        let matching_tapes: usize = tape_files
            .iter()
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.ends_with(".tape.ron") && filter.is_none_or(|f| name.contains(f))
            })
            .count();
        if matching_tapes > 0 {
            let mut replay_cmd = Command::new(&cargo);
            replay_cmd
                .current_dir(project_root)
                .env("MYCELIUM_HEADLESS", "1")
                .args(["run", "-p", "client", "--features", "dev", "--", "--replay-tapes"]);
            if let Some(f) = filter {
                replay_cmd.arg(f);
            }
            run_status(&mut replay_cmd, "myce test (tapes/*.tape.ron replay)")?;
        }
    }
    Ok(())
}

/// Parse `--region <slug>` and `--chunks <x0,y0,z0..x1,y1,z1>` flags for `myce audit`.
pub fn parse_audit_args(args: &[String]) -> Result<AuditOptions, String> {
    let mut opts = AuditOptions::default();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(val) = arg.strip_prefix("--region=") {
            if val.trim().is_empty() {
                return Err("`--region` requires a non-empty region slug".to_string());
            }
            opts.region = Some(val.to_string());
            i += 1;
        } else if arg == "--region" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| "`--region` requires a region slug".to_string())?;
            if val.trim().is_empty() {
                return Err("`--region` requires a non-empty region slug".to_string());
            }
            opts.region = Some(val.clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--chunks=") {
            validate_chunk_bounds(val)?;
            opts.chunks = Some(val.to_string());
            i += 1;
        } else if arg == "--chunks" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| "`--chunks` requires bounds `<x0,y0,z0..x1,y1,z1>`".to_string())?;
            validate_chunk_bounds(val)?;
            opts.chunks = Some(val.clone());
            i += 2;
        } else {
            return Err(format!(
                "unexpected argument `{arg}` for `myce audit`; usage: myce audit [--region <slug>] [--chunks <x0,y0,z0..x1,y1,z1>]"
            ));
        }
    }
    Ok(opts)
}

/// Validate `assets/` via [`AssetCompiler::ingest_all`] and fail on any `Severity::Error` diagnostic.
pub fn validate_project_assets(project_root: &Path) -> Result<AssetIngestSummary, String> {
    let summary = AssetCompiler::ingest_all(project_root)?;
    let mut errors = Vec::new();
    for diag in &summary.diagnostics {
        let file = diag.file.as_deref().unwrap_or("<assets>");
        match diag.severity {
            Severity::Warning => eprintln!("warning: {file}: {}", diag.message),
            Severity::Error => errors.push(format!("error: {file}: {}", diag.message)),
        }
    }
    if summary.has_errors() {
        if errors.is_empty() {
            return Err(format!(
                "asset ingestion failed ({} error(s))",
                summary.failed
            ));
        }
        return Err(format!(
            "asset validation failed with {} error(s):\n{}",
            errors.len(),
            errors.join("\n")
        ));
    }
    if summary.total_assets > 0 {
        println!(
            "ok: assets ({} total, {} rebuilt, {} cached)",
            summary.total_assets, summary.rebuilt, summary.cached_hits
        );
    }
    Ok(summary)
}

fn validate_project_ron(project_root: &Path) -> Result<(), String> {
    let manifest = project_root.join("engine.ron");
    if manifest.is_file() {
        let text = std::fs::read_to_string(&manifest)
            .map_err(|e| format!("reading {}: {e}", manifest.display()))?;
        EngineConfig::from_ron_str(&text)?;
        println!("ok: engine.ron");
    }
    validate_ron_dir(&project_root.join("world"), false)?;
    validate_ron_dir(&project_root.join("tapes"), true)?;
    Ok(())
}

fn validate_chunk_bounds(raw: &str) -> Result<(), String> {
    let Some((min_str, max_str)) = raw.split_once("..") else {
        return Err(format!(
            "invalid `--chunks` bounds `{raw}`; expected `<x0,y0,z0..x1,y1,z1>`"
        ));
    };
    let min = parse_chunk_triple(min_str, raw)?;
    let max = parse_chunk_triple(max_str, raw)?;
    if min[0] > max[0] || min[1] > max[1] || min[2] > max[2] {
        return Err(format!(
            "invalid `--chunks` bounds `{raw}`: min coordinates must be <= max coordinates"
        ));
    }
    Ok(())
}

fn parse_chunk_triple(part: &str, full: &str) -> Result<[i32; 3], String> {
    let nums: Vec<&str> = part.split(',').collect();
    if nums.len() != 3 {
        return Err(format!(
            "invalid `--chunks` bounds `{full}`; expected 3 comma-separated integers per bound"
        ));
    }
    let mut out = [0i32; 3];
    for (idx, s) in nums.iter().enumerate() {
        out[idx] = s
            .trim()
            .parse::<i32>()
            .map_err(|_| format!("invalid integer `{s}` in `--chunks` bounds `{full}`"))?;
    }
    Ok(out)
}

/// Run `myce audit` (`PROJ-2`): validate assets + RON schemas, then boot the game's headless
/// offscreen runtime to execute `audit_region` QA lints (exiting non-zero on failure).
pub fn run_audit(project_root: &Path, args: &[String]) -> Result<(), String> {
    let opts = parse_audit_args(args)?;
    validate_project_ron(project_root)?;
    validate_project_assets(project_root)?;

    println!(
        "myce audit: running headless spatial/NavMesh/visual audit (region={:?}, chunks={:?})",
        opts.region, opts.chunks
    );
    if project_root.join("shells/client/Cargo.toml").is_file() {
        let cargo = cargo_bin();
        let mut cmd = Command::new(cargo);
        cmd.current_dir(project_root)
            .env("MYCELIUM_HEADLESS", "1")
            .args(["run", "-p", "client", "--features", "dev", "--", "--audit"]);
        if let Some(region) = &opts.region {
            cmd.env(ENV_AUDIT_REGION, region);
            cmd.args(["--region", region]);
        }
        if let Some(chunks) = &opts.chunks {
            cmd.env(ENV_AUDIT_CHUNKS, chunks);
            cmd.args(["--chunks", chunks]);
        }
        run_status(&mut cmd, "myce audit (client --audit)")?;
    } else if project_root.join("Cargo.toml").is_file() {
        let cargo = cargo_bin();
        let mut cmd = Command::new(cargo);
        cmd.current_dir(project_root).args(["test", "--workspace"]);
        if let Some(region) = &opts.region {
            cmd.env(ENV_AUDIT_REGION, region);
        }
        if let Some(chunks) = &opts.chunks {
            cmd.env(ENV_AUDIT_CHUNKS, chunks);
        }
        run_status(&mut cmd, "cargo test --workspace (audit)")?;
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
