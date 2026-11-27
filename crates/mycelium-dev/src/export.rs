//! Export: a release build of the game for one target, with its bundle beside it.

use std::path::{Path, PathBuf};

use mycelium_core::{BUNDLE_FILE, ContentSource, DiskSource, World, pack_bundle, unpack_bundle};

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
    /// A macOS `.app` application bundle for this machine.
    MacosApp,
    /// A statically hostable browser build.
    Web,
    /// The headless server executable for this machine.
    Server,
}

impl Target {
    pub const NAMES: [&str; 4] = ["native", "macos-app", "web", "server"];

    pub fn parse(name: &str) -> Result<Target, String> {
        match name {
            "native" => Ok(Target::Native),
            "macos-app" => Ok(Target::MacosApp),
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
            Target::MacosApp => "macos-app",
            Target::Web => "web",
            Target::Server => "server",
        }
    }

    /// The role in `myce.ron` whose shell this target builds.
    fn role(self) -> &'static str {
        match self {
            Target::Native | Target::MacosApp | Target::Web => "standalone",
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
    if target == Target::MacosApp && !cfg!(target_os = "macos") {
        return Err("`macos-app` export can only run on macOS".to_string());
    }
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
            Target::MacosApp => {
                let exe = build(root, role, Build::Release(NATIVE_PROFILE)).await?;
                fresh_dir(&staging).map_err(io)?;
                let fallback = game_name(root);
                let display_name = game_title(&bundle, &fallback)?;
                let app_name = sanitize_app_name(&display_name, &fallback);
                let bundle_id = bundle_identifier(&fallback, &display_name);
                let icon_src = find_macos_icon(root);
                package_macos_app(
                    &staging,
                    &MacosAppSpec {
                        app_name: &app_name,
                        display_name: &display_name,
                        exe_name: &fallback,
                        bundle_id: &bundle_id,
                        exe_src: &exe,
                        bundle_bytes: &bundle,
                        icon_src: icon_src.as_deref(),
                    },
                )?;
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

struct MacosAppSpec<'a> {
    app_name: &'a str,
    display_name: &'a str,
    exe_name: &'a str,
    bundle_id: &'a str,
    exe_src: &'a Path,
    bundle_bytes: &'a [u8],
    icon_src: Option<&'a Path>,
}

const MACOS_ICON_FILE: &str = "icon.icns";

/// Package a macOS `.app` bundle under `staging`, placing the binary in
/// `Contents/MacOS/` and `game.bundle` (and optional `icon.icns`) in
/// `Contents/Resources/` with no symlink beside the binary.
fn package_macos_app(staging: &Path, spec: &MacosAppSpec<'_>) -> Result<PathBuf, String> {
    let app_dir = staging.join(format!("{}.app", spec.app_name));
    let contents_dir = app_dir.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    let resources_dir = contents_dir.join("Resources");
    let io = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());

    std::fs::create_dir_all(&macos_dir).map_err(|e| io(&macos_dir, e))?;
    std::fs::create_dir_all(&resources_dir).map_err(|e| io(&resources_dir, e))?;

    let exe_dst = macos_dir.join(spec.exe_name);
    std::fs::copy(spec.exe_src, &exe_dst).map_err(|e| io(&exe_dst, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&exe_dst)
            .map_err(|e| io(&exe_dst, e))?
            .permissions();
        perms.set_mode(perms.mode() | 0o111);
        std::fs::set_permissions(&exe_dst, perms).map_err(|e| io(&exe_dst, e))?;
    }

    let bundle_dst = resources_dir.join(BUNDLE_FILE);
    std::fs::write(&bundle_dst, spec.bundle_bytes).map_err(|e| io(&bundle_dst, e))?;

    let icon_file = if let Some(icon_src) = spec.icon_src {
        let icon_dst = resources_dir.join(MACOS_ICON_FILE);
        std::fs::copy(icon_src, &icon_dst).map_err(|e| io(&icon_dst, e))?;
        Some(MACOS_ICON_FILE)
    } else {
        None
    };

    let plist_path = contents_dir.join("Info.plist");
    let plist = render_info_plist(spec.display_name, spec.exe_name, spec.bundle_id, icon_file);
    std::fs::write(&plist_path, plist).map_err(|e| io(&plist_path, e))?;

    Ok(app_dir)
}

fn find_macos_icon(root: &Path) -> Option<PathBuf> {
    [
        root.join(MACOS_ICON_FILE),
        root.join("game").join(MACOS_ICON_FILE),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// The game's display title from `game.ron`, or `fallback` when empty.
fn game_title(bundle: &[u8], fallback: &str) -> Result<String, String> {
    let source = unpack_bundle(bundle)?;
    let mut world = World::new(0);
    world.load_project(&source);
    let title = world.definitions().settings.title.trim();
    if title.is_empty() {
        Ok(fallback.to_string())
    } else {
        Ok(title.to_string())
    }
}

/// Sanitize a display title into a safe `<AppName>` for `<AppName>.app`,
/// falling back to `fallback` (the project directory name) and then `"Game"`.
fn sanitize_app_name(title: &str, fallback: &str) -> String {
    fn clean(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if ch.is_control() {
                continue;
            }
            if matches!(ch, '/' | '\\' | ':') {
                out.push('-');
            } else {
                out.push(ch);
            }
        }
        let mut trimmed = out.trim().trim_start_matches('.').trim();
        let suffix_start = trimmed.len().saturating_sub(4);
        if trimmed.len() > 4
            && trimmed.is_char_boundary(suffix_start)
            && trimmed[suffix_start..].eq_ignore_ascii_case(".app")
        {
            trimmed = trimmed[..suffix_start].trim();
        }
        trimmed.trim_end_matches('.').trim().to_string()
    }
    let primary = clean(title);
    if !primary.is_empty() {
        return primary;
    }
    let secondary = clean(fallback);
    if !secondary.is_empty() {
        return secondary;
    }
    "Game".to_string()
}

/// Build a valid reverse-DNS `CFBundleIdentifier` (`com.mycelium.<slug>`).
fn bundle_identifier(primary: &str, fallback: &str) -> String {
    fn slug(raw: &str) -> String {
        let mut out = String::new();
        let mut prev_dash = false;
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if !out.is_empty() && !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
        out.trim_end_matches('-').to_string()
    }
    let s = slug(primary);
    let s = if s.is_empty() { slug(fallback) } else { s };
    let s = if s.is_empty() { "game".to_string() } else { s };
    format!("com.mycelium.{s}")
}

fn render_info_plist(
    display_name: &str,
    exe_name: &str,
    bundle_id: &str,
    icon_file: Option<&str>,
) -> String {
    let display = xml_escape(display_name);
    let executable = xml_escape(exe_name);
    let identifier = xml_escape(bundle_id);
    let icon_entry = icon_file
        .map(|icon| {
            format!(
                "\t<key>CFBundleIconFile</key>\n\t<string>{}</string>\n",
                xml_escape(icon)
            )
        })
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>CFBundleDevelopmentRegion</key>\n\
         \t<string>en</string>\n\
         \t<key>CFBundleDisplayName</key>\n\
         \t<string>{display}</string>\n\
         \t<key>CFBundleExecutable</key>\n\
         \t<string>{executable}</string>\n\
         {icon_entry}\
         \t<key>CFBundleIdentifier</key>\n\
         \t<string>{identifier}</string>\n\
         \t<key>CFBundleName</key>\n\
         \t<string>{display}</string>\n\
         \t<key>CFBundlePackageType</key>\n\
         \t<string>APPL</string>\n\
         \t<key>CFBundleShortVersionString</key>\n\
         \t<string>0.1.0</string>\n\
         \t<key>CFBundleVersion</key>\n\
         \t<string>1</string>\n\
         \t<key>LSMinimumSystemVersion</key>\n\
         \t<string>11.0</string>\n\
         \t<key>NSHighResolutionCapable</key>\n\
         \t<true/>\n\
         </dict>\n\
         </plist>\n"
    )
}

fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            ch if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') => {}
            _ => out.push(ch),
        }
    }
    out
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
        // No Cargo.toml, so the build of every target fails (and macos-app fails on non-macOS).
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("game")).unwrap();
        std::fs::write(root.join("game/game.ron"), "()").unwrap();
        let config: ProjectConfig = ron::from_str(
            r#"(mcp_port: 1, roles: {"standalone": (package: "client"), "server": (package: "server")})"#,
        )
        .unwrap();
        for target in [
            Target::Native,
            Target::MacosApp,
            Target::Web,
            Target::Server,
        ] {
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

    #[test]
    fn target_parse_accepts_macos_app() {
        assert_eq!(Target::parse("macos-app"), Ok(Target::MacosApp));
        assert!(Target::NAMES.contains(&"macos-app"));
        assert_eq!(Target::MacosApp.role(), "standalone");
    }

    #[test]
    fn sanitize_app_name_and_bundle_id() {
        assert_eq!(
            sanitize_app_name("Lantern Post", "lantern-post"),
            "Lantern Post"
        );
        assert_eq!(sanitize_app_name("A:B/C\\D", "fallback"), "A-B-C-D");
        assert_eq!(
            sanitize_app_name("Lantern Post.app", "lantern"),
            "Lantern Post"
        );
        assert_eq!(sanitize_app_name("...", "lantern_post"), "lantern_post");
        assert_eq!(sanitize_app_name("灯笼", "lantern"), "灯笼");
        assert_eq!(sanitize_app_name("", ""), "Game");

        assert_eq!(
            bundle_identifier("lantern_post", "Lantern Post"),
            "com.mycelium.lantern-post"
        );
        assert_eq!(
            bundle_identifier("___", "Lantern & Post!"),
            "com.mycelium.lantern-post"
        );
        assert_eq!(bundle_identifier("灯笼", "灯笼"), "com.mycelium.game");
    }

    #[test]
    fn info_plist_escapes_xml_and_includes_optional_icon() {
        let without_icon = render_info_plist(
            "Tom & <Jerry>'s \"Game\"",
            "tom-game",
            "com.mycelium.tom-game",
            None,
        );
        assert!(without_icon.contains("Tom &amp; &lt;Jerry&gt;&apos;s &quot;Game&quot;"));
        assert!(
            without_icon.contains("<key>CFBundleExecutable</key>\n\t<string>tom-game</string>")
        );
        assert!(
            without_icon.contains(
                "<key>CFBundleIdentifier</key>\n\t<string>com.mycelium.tom-game</string>"
            )
        );
        assert!(without_icon.contains("<key>CFBundlePackageType</key>\n\t<string>APPL</string>"));
        assert!(without_icon.contains("<key>NSHighResolutionCapable</key>\n\t<true/>"));
        assert!(!without_icon.contains("CFBundleIconFile"));

        let with_icon = render_info_plist(
            "Lantern Post",
            "lantern-post",
            "com.mycelium.lantern-post",
            Some(MACOS_ICON_FILE),
        );
        assert!(with_icon.contains("<key>CFBundleIconFile</key>\n\t<string>icon.icns</string>"));
    }

    #[test]
    fn package_macos_app_places_bundle_in_resources_without_macos_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("game")).unwrap();
        std::fs::write(root.join("game/game.ron"), "(title: \"Lantern Post\")").unwrap();
        let icon = root.join("game/icon.icns");
        std::fs::write(&icon, b"icns-bytes").unwrap();
        let fake_exe = root.join("lantern-post");
        std::fs::write(&fake_exe, b"fake-binary").unwrap();

        let bundle = pack_bundle(&Shipped(DiskSource::new(root.join("game")))).unwrap();
        let display_name = game_title(&bundle, "lantern-post").unwrap();
        assert_eq!(display_name, "Lantern Post");
        assert_eq!(find_macos_icon(root), Some(icon.clone()));

        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let app_dir = package_macos_app(
            &staging,
            &MacosAppSpec {
                app_name: &sanitize_app_name(&display_name, "lantern-post"),
                display_name: &display_name,
                exe_name: "lantern-post",
                bundle_id: &bundle_identifier("lantern-post", &display_name),
                exe_src: &fake_exe,
                bundle_bytes: &bundle,
                icon_src: Some(&icon),
            },
        )
        .unwrap();

        assert_eq!(app_dir, staging.join("Lantern Post.app"));
        assert!(app_dir.join("Contents/MacOS/lantern-post").is_file());
        assert!(
            !app_dir.join("Contents/MacOS").join(BUNDLE_FILE).exists(),
            "no game.bundle or symlink beside the executable"
        );
        assert_eq!(
            std::fs::symlink_metadata(app_dir.join("Contents/MacOS").join(BUNDLE_FILE))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );

        let resources_bundle = app_dir.join("Contents/Resources").join(BUNDLE_FILE);
        assert!(resources_bundle.is_file());
        let unpacked = unpack_bundle(&std::fs::read(&resources_bundle).unwrap()).unwrap();
        assert!(
            String::from_utf8(unpacked.read("game.ron").unwrap())
                .unwrap()
                .contains("Lantern Post")
        );
        assert_eq!(
            std::fs::read(app_dir.join("Contents/Resources/icon.icns")).unwrap(),
            b"icns-bytes"
        );
        let plist = std::fs::read_to_string(app_dir.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("<string>Lantern Post</string>"));
        assert!(plist.contains("<string>icon.icns</string>"));

        let mut files = Vec::new();
        list(&staging, "", &mut files).unwrap();
        files.sort();
        let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Lantern Post.app/Contents/Info.plist",
                "Lantern Post.app/Contents/MacOS/lantern-post",
                "Lantern Post.app/Contents/Resources/game.bundle",
                "Lantern Post.app/Contents/Resources/icon.icns",
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn packaged_macos_app_passes_plutil_and_strict_deep_codesign() {
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("game")).unwrap();
        std::fs::write(root.join("game/game.ron"), "(title: \"Lantern & Post\")").unwrap();
        let bundle = pack_bundle(&Shipped(DiskSource::new(root.join("game")))).unwrap();
        let exe = std::env::current_exe().unwrap();

        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let display_name = game_title(&bundle, "lantern-post").unwrap();
        let app_dir = package_macos_app(
            &staging,
            &MacosAppSpec {
                app_name: &sanitize_app_name(&display_name, "lantern-post"),
                display_name: &display_name,
                exe_name: "lantern-post",
                bundle_id: &bundle_identifier("lantern-post", &display_name),
                exe_src: &exe,
                bundle_bytes: &bundle,
                icon_src: None,
            },
        )
        .unwrap();

        let plutil = Command::new("plutil")
            .args(["-lint"])
            .arg(app_dir.join("Contents/Info.plist"))
            .output()
            .unwrap();
        assert!(
            plutil.status.success(),
            "plutil -lint failed: {}{}",
            String::from_utf8_lossy(&plutil.stdout),
            String::from_utf8_lossy(&plutil.stderr),
        );

        let sign = Command::new("codesign")
            .args(["--force", "--deep", "--sign", "-"])
            .arg(&app_dir)
            .output()
            .unwrap();
        assert!(
            sign.status.success(),
            "codesign failed: {}{}",
            String::from_utf8_lossy(&sign.stdout),
            String::from_utf8_lossy(&sign.stderr),
        );

        let verify = Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app_dir)
            .output()
            .unwrap();
        assert!(
            verify.status.success(),
            "codesign --verify --deep --strict failed: {}{}",
            String::from_utf8_lossy(&verify.stdout),
            String::from_utf8_lossy(&verify.stderr),
        );
    }
}
