//! `myce`: creates a game repository, and runs a game repository's own dev host.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage:
  myce new <dir> [--engine <path>] [--port <n>]   create a game repository; its MCP endpoint
                                                  uses port n (default 7801), its game server n+1000
  myce [dev]                                      run this game repository's dev host
  myce export <native|web|server>                 export this game repository to export/<target>/";

/// The engine's Git repository, the default engine dependency of a new game.
const ENGINE_GIT: &str = "https://github.com/stevepryde/mycelium-engine";

/// The project file that marks a game repository's root.
const PROJECT_FILE: &str = "myce.ron";

const DEFAULT_PORT: u16 = 7801;

/// How far above its MCP port a new game's server listens. Far enough that games given
/// neighbouring MCP ports do not take each other's.
const GAME_PORT_OFFSET: u16 = 1000;

/// The game template: each file's path in a new repository and its text, with
/// `{{title}}`, `{{port}}` (the MCP port), `{{game_port}}` (the game server's, 1000
/// above it) and `{{engine}}` still to fill in.
const TEMPLATE: &[(&str, &str)] = &[
    ("Cargo.toml", include_str!("../template/Cargo.toml.in")),
    ("myce.ron", include_str!("../template/myce.ron")),
    (".mcp.json", include_str!("../template/mcp.json")),
    (".gitignore", include_str!("../template/gitignore")),
    ("AGENTS.md", include_str!("../template/AGENTS.md.in")),
    ("CLAUDE.md", include_str!("../template/CLAUDE.md")),
    ("game/game.ron", include_str!("../template/game/game.ron")),
    (
        "game/main.prefab.ron",
        include_str!("../template/game/main.prefab.ron"),
    ),
    (
        "shells/client/Cargo.toml",
        include_str!("../template/shells/client/Cargo.toml.in"),
    ),
    (
        "shells/client/src/main.rs",
        include_str!("../template/shells/client/src/main.rs"),
    ),
    (
        "shells/server/Cargo.toml",
        include_str!("../template/shells/server/Cargo.toml.in"),
    ),
    (
        "shells/server/src/main.rs",
        include_str!("../template/shells/server/src/main.rs"),
    ),
    (
        "shells/dev/Cargo.toml",
        include_str!("../template/shells/dev/Cargo.toml.in"),
    ),
    (
        "shells/dev/src/main.rs",
        include_str!("../template/shells/dev/src/main.rs"),
    ),
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("new") => parse_new(&args[1..]).and_then(|options| new(&options)),
        None | Some("dev") if args.len() <= 1 => dev_shell(&[]),
        Some("export") if args.len() == 2 => dev_shell(&args),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("myce: {message}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug)]
struct NewOptions {
    dir: PathBuf,
    engine: Option<PathBuf>,
    port: u16,
}

fn parse_new(args: &[String]) -> Result<NewOptions, String> {
    let mut dir = None;
    let mut engine = None;
    let mut port = DEFAULT_PORT;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--engine" => {
                let path = args.next().ok_or("--engine needs a path")?;
                engine = Some(PathBuf::from(path));
            }
            "--port" => {
                let value = args.next().ok_or("--port needs a number")?;
                port = value
                    .parse()
                    .ok()
                    .filter(|&port| port != 0 && port <= u16::MAX - GAME_PORT_OFFSET)
                    .ok_or_else(|| {
                        format!(
                            "--port {value}: not a port number from 1 to 64535 \
                             (the game server takes the port 1000 above it)"
                        )
                    })?;
            }
            _ if arg.starts_with('-') || dir.is_some() => {
                return Err(format!("unexpected `{arg}`\n{USAGE}"));
            }
            _ => dir = Some(PathBuf::from(arg)),
        }
    }
    let dir = dir.ok_or_else(|| format!("`new` needs a directory\n{USAGE}"))?;
    Ok(NewOptions { dir, engine, port })
}

/// Create a game repository at `options.dir` and `git init` it.
fn new(options: &NewOptions) -> Result<(), String> {
    let dir = &options.dir;
    if dir.exists() {
        let mut entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if entries.next().is_some() {
            return Err(format!("{} is not empty", dir.display()));
        }
    }
    let engine = match &options.engine {
        None => format!(
            "mycelium-engine = {{ git = \"{ENGINE_GIT}\" }}\n\
             mycelium-dev = {{ git = \"{ENGINE_GIT}\" }}"
        ),
        Some(path) => {
            let root = path
                .canonicalize()
                .map_err(|e| format!("--engine {}: {e}", path.display()))?;
            let crate_path = |name: &str| toml_string(&root.join("crates").join(name));
            format!(
                "mycelium-engine = {{ path = {} }}\nmycelium-dev = {{ path = {} }}",
                crate_path("mycelium-engine"),
                crate_path("mycelium-dev"),
            )
        }
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let title = dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let port = options.port.to_string();
    let game_port = (options.port + GAME_PORT_OFFSET).to_string();
    for (path, text) in TEMPLATE {
        let text = text
            .replace("{{title}}", &escape(&title))
            .replace("{{port}}", &port)
            .replace("{{game_port}}", &game_port)
            .replace("{{engine}}", &engine);
        let path = dir.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let git = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&dir)
        .status()
        .map_err(|e| format!("git init: {e}"))?;
    if !git.success() {
        return Err(format!("git init failed in {}", dir.display()));
    }
    println!(
        "Created {}. Start it with `myce dev` there; MCP at http://127.0.0.1:{port}/mcp",
        dir.display()
    );
    Ok(())
}

/// Run the dev shell of the game repository containing the working directory, with `args`:
/// none runs its dev host, `export <target>` exports with the repository's pinned engine.
fn dev_shell(args: &[String]) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("working directory: {e}"))?;
    let root = find_root(&cwd).ok_or_else(|| {
        format!("not in a game repository: no {PROJECT_FILE} here or above\n{USAGE}")
    })?;
    let mut cargo = Command::new("cargo");
    cargo
        .args(["run", "--package", "dev", "--"])
        .args(args)
        .current_dir(root);
    #[cfg(unix)]
    {
        // Become the dev host, so that signals reach it directly.
        use std::os::unix::process::CommandExt;
        Err(format!("cargo: {}", cargo.exec()))
    }
    #[cfg(not(unix))]
    {
        let status = cargo.status().map_err(|e| format!("cargo: {e}"))?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

/// The nearest directory at or above `start` holding `myce.ron`.
fn find_root(start: &Path) -> Option<&Path> {
    start
        .ancestors()
        .find(|dir| dir.join(PROJECT_FILE).is_file())
}

/// `text` with `\` and `"` escaped, for a RON or TOML basic string.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn toml_string(path: &Path) -> String {
    format!("\"{}\"", escape(&path.to_string_lossy()))
}
