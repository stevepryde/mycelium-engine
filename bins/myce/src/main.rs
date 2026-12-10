//! `myce` CLI entry point (`PROJ-1`, `PROJ-2`).

mod check;
mod scaffold;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use mycelium_dev::{ExportTarget, export_target, load_engine_config, run_dev_host};
use scaffold::{ScaffoldOptions, scaffold_project};

const ENV_IN_DEV_SHELL: &str = "MYCE_IN_DEV_SHELL";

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
        [] => cmd_dev(&[]),
        ["--help"] | ["-h"] | ["help"] => {
            print_help();
            Ok(())
        }
        ["dev", rest @ ..] => cmd_dev(rest),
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

fn cmd_dev(args: &[&str]) -> Result<(), String> {
    let mut port_override: Option<u16> = None;
    let mut headless = false;
    let mut no_open = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--port" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "`--port` requires a u16 port number".to_string())?;
                port_override = Some(
                    raw.parse::<u16>()
                        .map_err(|_| format!("invalid port `{raw}`"))?,
                );
                i += 2;
            }
            "--headless" => {
                headless = true;
                i += 1;
            }
            "--no-open" => {
                no_open = true;
                i += 1;
            }
            other => return Err(format!("unexpected argument `{other}` for `myce dev`")),
        }
    }

    let root = find_project_root()?;
    let dev_shell_manifest = root.join("shells/dev/Cargo.toml");
    if dev_shell_manifest.is_file() && std::env::var_os(ENV_IN_DEV_SHELL).is_none() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let mut cmd = Command::new(cargo);
        cmd.current_dir(&root)
            .env(ENV_IN_DEV_SHELL, "1")
            .args(["run", "-p", "dev"]);
        if headless {
            cmd.env("MYCELIUM_HEADLESS", "1");
        }
        if no_open {
            cmd.env("MYCELIUM_NO_OPEN", "1");
        }
        if let Some(port) = port_override {
            cmd.args(["--", "--port", &port.to_string()]);
        }
        let status = cmd
            .status()
            .map_err(|e| format!("failed to launch shells/dev: {e}"))?;
        if !status.success() {
            return Err(format!("shells/dev exited with {status}"));
        }
        return Ok(());
    }

    run_dev_host(root, port_override)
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

    scaffold_project(&ScaffoldOptions {
        dir: &dir,
        engine_path: engine_path.as_deref(),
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
    let mut cur: &Path = &cwd;
    loop {
        if cur.join("engine.ron").is_file() || cur.join("Cargo.toml").is_file() {
            return Ok(cur.to_path_buf());
        }
        match cur.parent() {
            Some(p) => cur = p,
            None => return Ok(cwd),
        }
    }
}

fn print_help() {
    println!(
        "myce — Mycelium Engine CLI\n\n\
        USAGE:\n  \
        myce new <dir> [--engine <path>] [--port <n>] [--2d]\n  \
        myce [dev] [--port <n>] [--headless] [--no-open]\n  \
        myce check\n  \
        myce test [filter]\n  \
        myce audit [--region <slug>] [--chunks <min..max>]\n  \
        myce export <native|macos-app|web|server>"
    );
}
