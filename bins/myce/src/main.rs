//! `myce` CLI entry point (`PROJ-1`, `PROJ-2`).

mod check;
mod scaffold;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::process::ExitCode;

use mycelium_dev::{ExportTarget, export_target, load_engine_config, run_cli_session};
use scaffold::{ScaffoldOptions, scaffold_project};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("myce: {err}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(args: &[String]) -> Result<(), String> {
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    match strs.as_slice() {
        []
        | [
            "dev" | "status" | "stop" | "--serve-session" | "--web" | "--host-only" | "--headless"
            | "--port" | "--no-open",
            ..,
        ] => run_cli_session(&find_project_root()?, args),
        ["--help"] | ["-h"] | ["help"] => {
            print_help();
            Ok(())
        }
        ["new", rest @ ..] => cmd_new(rest),
        ["check"] => {
            let root = find_project_root()?;
            check::run_check(&root)
        }
        ["test"] => {
            let root = find_project_root()?;
            check::run_test(&root, None)
        }
        ["test", filter] => {
            let root = find_project_root()?;
            check::run_test(&root, Some(filter))
        }
        ["audit", rest @ ..] => {
            let root = find_project_root()?;
            let owned: Vec<String> = rest.iter().map(|s| (*s).to_string()).collect();
            check::run_audit(&root, &owned)
        }
        ["export", target] => cmd_export(target),
        _ => Err(format!(
            "unknown or malformed command: `{}`\nrun `myce --help` for usage",
            args.join(" ")
        )),
    }
}

fn cmd_new(args: &[&str]) -> Result<(), String> {
    if args.is_empty() {
        return Err("usage: myce new <dir> [--engine <path>] [--port <n>] [--2d]".to_string());
    }
    let dir = PathBuf::from(args[0]);
    let mut engine_path: Option<PathBuf> = None;
    let mut port: u16 = 7801;
    let mut mode_2d = false;

    let mut i = 1;
    while i < args.len() {
        match args[i] {
            "--engine" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "`--engine` requires a path".to_string())?;
                engine_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--port" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "`--port` requires a u16 port number".to_string())?;
                port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port `{raw}`"))?;
                i += 2;
            }
            "--2d" => {
                mode_2d = true;
                i += 1;
            }
            other => return Err(format!("unexpected argument `{other}` for `myce new`")),
        }
    }

    // A CLI installed from a checkout should use that local engine while
    // it is available, including revisions not yet published to Git.
    let local = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let engine = engine_path.as_deref().or_else(|| {
        local
            .join("crates/mycelium-engine/Cargo.toml")
            .is_file()
            .then_some(local.as_path())
    });
    scaffold_project(&ScaffoldOptions {
        dir: &dir,
        engine_path: engine,
        port,
        mode_2d,
    })?;
    println!("Created Mycelium project at {}", dir.display());
    Ok(())
}

fn cmd_export(target_raw: &str) -> Result<(), String> {
    let root = find_project_root()?;
    let target = ExportTarget::parse(target_raw)?;
    let config = load_engine_config(&root)?;
    let report = export_target(&root, &config, target)?;
    println!("{}", report.dir.display());
    for (path, bytes) in &report.files {
        println!("  {path}  {bytes} bytes");
    }
    Ok(())
}

fn find_project_root() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("current_dir: {e}"))?;
    cwd.ancestors()
        .find(|dir| dir.join("engine.ron").is_file())
        .map(std::path::Path::to_owned)
        .ok_or_else(|| "No engine.ron found. Run myce inside a Mycelium game.".to_owned())
}

fn print_help() {
    println!(
        "myce — Mycelium Engine CLI\n\n\
        USAGE:\n  \
        myce new <dir> [--engine <path>] [--port <n>] [--2d]\n  \
        myce [dev] [--web | --host-only] [--port <n>] [--no-open]\n  \
        myce status\n  \
        myce stop\n  \
        myce check\n  \
        myce test [filter]\n  \
        myce audit [--region <slug>] [--chunks <min..max>]\n  \
        myce export <native|macos-app|web|server>"
    );
}
