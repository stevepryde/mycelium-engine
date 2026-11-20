//! Export: a release build of the game for one target, with its bundle beside it.

use std::path::{Path, PathBuf};

use mycelium_core::{BUNDLE_FILE, ContentSource, DiskSource, pack_bundle};

use crate::config::ProjectConfig;
use crate::host::{Build, build};

/// Where export writes, under the project root; one directory per target.
pub const EXPORT_DIR: &str = "export";

/// The native builds' release settings (client and server), as cargo `--config` values. Each
/// target's settings come from export, since cargo profiles are not per target and the browser
/// build needs others (see `web_export`); a game's manifest holds none.
const NATIVE_PROFILE: &[&str] = &["profile.release.strip=true"];

/// What export can build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The client executable for this machine.
    Native,
    /// A statically hostable browser build.
    Web,
    /// The headless server executable for this machine.
    Server,
}

impl Target {
    pub const NAMES: [&str; 3] = ["native", "web", "server"];

    pub fn parse(name: &str) -> Result<Target, String> {
        match name {
            "native" => Ok(Target::Native),
            "web" => Ok(Target::Web),
            "server" => Ok(Target::Server),
            _ => Err(format!(
                "unknown target `{name}`; targets: {}",
                Target::NAMES.join(", ")
            )),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Target::Native => "native",
            Target::Web => "web",
            Target::Server => "server",
        }
    }

    /// The role in `myce.ron` whose shell this target builds.
    fn role(self) -> &'static str {
        match self {
            Target::Native | Target::Web => "standalone",
            Target::Server => "server",
        }
    }
}

/// The result of an export.
#[derive(Debug)]
pub struct Exported {
    pub dir: PathBuf,
    /// Every file written, relative to `dir`, with its size in bytes.
    pub files: Vec<(String, u64)>,
}

/// Export the project at `root` for `target` into `export/<target>/`, replacing what was
/// there. Builds that target only. A failed export returns the compiler's errors and leaves
/// the previous export as it was: the new one is written beside it and moved into place.
pub async fn export(
    root: &Path,
    config: &ProjectConfig,
    target: Target,
) -> Result<Exported, String> {
    let role_name = target.role();
    let role = config.roles.get(role_name).ok_or_else(|| {
        format!(
            "myce.ron has no `{role_name}` role, whose shell the {} export builds",
            target.name()
        )
    })?;
    let bundle = pack_bundle(&Shipped(DiskSource::new(root.join("game"))))?;
    let dir = root.join(EXPORT_DIR).join(target.name());
    let staging = root
        .join(EXPORT_DIR)
        .join(format!(".{}.new", target.name()));
    let io = |e: std::io::Error| format!("{}: {e}", staging.display());
    let written = async {
        match target {
            Target::Native | Target::Server => {
                let exe = build(root, role, Build::Release(NATIVE_PROFILE)).await?;
                fresh_dir(&staging).map_err(io)?;
                let suffix = if target == Target::Server {
                    "-server"
                } else {
                    ""
                };
                let name = format!(
                    "{}{suffix}{}",
                    game_name(root),
                    std::env::consts::EXE_SUFFIX
                );
                std::fs::copy(&exe, staging.join(&name)).map_err(io)?;
                std::fs::write(staging.join(BUNDLE_FILE), &bundle).map_err(io)?;
            }
            Target::Web => {
                fresh_dir(&staging).map_err(io)?;
                // The browser build runs cargo synchronously; keep it off the async workers.
                let (project, role, out) = (root.to_path_buf(), role.clone(), staging.clone());
                tokio::task::spawn_blocking(move || {
                    crate::web_export::export_web(&project, &role, &bundle, &out)
                })
                .await
                .map_err(|e| format!("browser export stopped: {e}"))??;
            }
        }
        Ok::<(), String>(())
    }
    .await;
    if let Err(problem) = written {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(problem);
    }
    let io = |e: std::io::Error| format!("{}: {e}", dir.display());
    remove_dir(&dir).map_err(io)?;
    std::fs::rename(&staging, &dir).map_err(io)?;
    let mut files = Vec::new();
    list(&dir, "", &mut files).map_err(io)?;
    files.sort();
    Ok(Exported { dir, files })
}

/// The executable's name: the project directory's (with `-server` for the server).
fn game_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "game".to_string())
}

fn fresh_dir(dir: &Path) -> std::io::Result<()> {
    remove_dir(dir)?;
    std::fs::create_dir_all(dir)
}

/// Remove `dir` and everything in it, if it exists.
fn remove_dir(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn list(dir: &Path, prefix: &str, out: &mut Vec<(String, u64)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
        let meta = entry.metadata()?;
        if meta.is_dir() {
            list(&entry.path(), &format!("{path}/"), out)?;
        } else {
            out.push((path, meta.len()));
        }
    }
    Ok(())
}

/// The content a release ships: `game/` without its tests. Hidden files are already left out
/// by [`DiskSource`].
struct Shipped(DiskSource);

impl ContentSource for Shipped {
    fn list(&self) -> Result<Vec<String>, String> {
        let mut files = self.0.list()?;
        files.retain(|path| !path.ends_with(".test.nybl"));
        Ok(files)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.0.read(path)
    }
}

#[cfg(test)]
mod tests {
    use mycelium_core::unpack_bundle;

    use super::*;

    #[test]
    fn the_bundle_leaves_out_tests_and_hidden_files() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path();
        for path in [
            "game.ron",
            "ball/ball.behaviour.nybl",
            "ball/ball.test.nybl",
            "rules.test.nybl",
            ".notes",
            ".cache/x.ron",
        ] {
            let path = game.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        let bundle = pack_bundle(&Shipped(DiskSource::new(game))).unwrap();
        let shipped = unpack_bundle(&bundle).unwrap().list().unwrap();
        assert_eq!(shipped, ["ball/ball.behaviour.nybl", "game.ron"]);
    }

    #[tokio::test]
    async fn a_failed_export_leaves_the_previous_one() {
        // No Cargo.toml, so the build of either target fails.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("game")).unwrap();
        std::fs::write(root.join("game/game.ron"), "()").unwrap();
        let config: ProjectConfig = ron::from_str(
            r#"(mcp_port: 1, roles: {"standalone": (package: "client"), "server": (package: "server")})"#,
        )
        .unwrap();
        for target in [Target::Native, Target::Web, Target::Server] {
            let previous = root.join(EXPORT_DIR).join(target.name());
            std::fs::create_dir_all(&previous).unwrap();
            std::fs::write(previous.join(BUNDLE_FILE), "previous").unwrap();

            assert!(export(root, &config, target).await.is_err());
            assert_eq!(
                std::fs::read_to_string(previous.join(BUNDLE_FILE)).unwrap(),
                "previous",
                "{target:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_server_export_needs_a_server_role() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("game")).unwrap();
        std::fs::write(root.join("game/game.ron"), "()").unwrap();
        let config: ProjectConfig =
            ron::from_str(r#"(mcp_port: 1, roles: {"standalone": (package: "client")})"#).unwrap();

        let error = export(root, &config, Target::Server).await.unwrap_err();
        assert!(error.contains("no `server` role"), "{error}");
    }
}
