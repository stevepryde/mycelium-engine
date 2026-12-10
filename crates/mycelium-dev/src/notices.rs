//! macOS `.app` bundle packaging and automated `THIRD_PARTY_NOTICES.txt` (`PROJ-7`, `PROJ-8`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_protocol::EngineConfig;
use serde_json::Value;

use crate::bundle::BUNDLE_FILENAME;
use crate::export::{ExportTarget, client_package, server_package};

pub const NOTICES_FILENAME: &str = "THIRD_PARTY_NOTICES.txt";

pub struct MacosAppSpec<'a> {
    pub app_name: &'a str,
    pub display_name: &'a str,
    pub exe_name: &'a str,
    pub bundle_id: &'a str,
    pub exe_src: &'a Path,
    pub bundle_bytes: &'a [u8],
    pub notices_text: &'a str,
    pub icon_src: Option<&'a Path>,
}

/// Assemble a code-sign-clean macOS `.app` bundle (zero symlinks) (`PROJ-7`).
pub fn package_macos_app(staging_dir: &Path, spec: &MacosAppSpec<'_>) -> Result<PathBuf, String> {
    let app_dir = staging_dir.join(format!("{}.app", spec.app_name));
    let contents = app_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    let res_dir = contents.join("Resources");

    std::fs::create_dir_all(&macos_dir)
        .map_err(|e| format!("creating {}: {e}", macos_dir.display()))?;
    std::fs::create_dir_all(&res_dir)
        .map_err(|e| format!("creating {}: {e}", res_dir.display()))?;

    let exe_dest = macos_dir.join(spec.exe_name);
    std::fs::copy(spec.exe_src, &exe_dest)
        .map_err(|e| format!("copying {}: {e}", exe_dest.display()))?;
    copy_executable_permissions(spec.exe_src, &exe_dest);

    std::fs::write(res_dir.join(BUNDLE_FILENAME), spec.bundle_bytes)
        .map_err(|e| format!("writing {}: {e}", res_dir.join(BUNDLE_FILENAME).display()))?;
    write_notices(&res_dir.join(NOTICES_FILENAME), spec.notices_text)?;

    let has_icon = if let Some(icon) = spec.icon_src {
        std::fs::copy(icon, res_dir.join("icon.icns"))
            .map_err(|e| format!("copying icon {}: {e}", icon.display()))?;
        true
    } else {
        false
    };

    let icon_entry = if has_icon {
        "  <key>CFBundleIconFile</key>\n  <string>icon.icns</string>\n"
    } else {
        ""
    };
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>{display}</string>
  <key>CFBundleExecutable</key>
  <string>{exe}</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{display}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>NSHighResolutionCapable</key>
  <true/>
{icon_entry}</dict>
</plist>
"#,
        display = xml_escape(spec.display_name),
        exe = xml_escape(spec.exe_name),
        bundle_id = xml_escape(spec.bundle_id),
    );
    std::fs::write(contents.join("Info.plist"), plist)
        .map_err(|e| format!("writing Info.plist: {e}"))?;

    verify_no_symlinks(&app_dir)?;
    ad_hoc_codesign(&app_dir)?;

    Ok(app_dir)
}

fn verify_no_symlinks(path: &Path) -> Result<(), String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "macOS app bundle must not contain symlinks: {}",
            path.display()
        ));
    }
    if meta.is_dir() {
        let entries =
            std::fs::read_dir(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("reading {}: {e}", path.display()))?;
            verify_no_symlinks(&entry.path())?;
        }
    }
    Ok(())
}

fn ad_hoc_codesign(app_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let codesign = Path::new("/usr/bin/codesign");
        if codesign.is_file() {
            let output = Command::new(codesign)
                .args(["--force", "--deep", "-s", "-"])
                .arg(app_dir)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("running codesign on {}: {e}", app_dir.display()))?;
            if !output.status.success() {
                return Err(format!(
                    "codesign failed for {} ({}):\n{}",
                    app_dir.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app_dir;
    }
    Ok(())
}

/// Generate `THIRD_PARTY_NOTICES.txt` combining engine/SGL notices, resolved Cargo crate
/// licenses, and `assets/LICENSES.ron` attributions (`PROJ-8`).
#[must_use]
pub fn generate_third_party_notices(project_root: &Path, config: &EngineConfig) -> String {
    generate_third_party_notices_for_target(project_root, config, None)
}

/// Generate `THIRD_PARTY_NOTICES.txt` filtered to `target`'s Cargo dependency graph (`PROJ-8`).
#[must_use]
pub fn generate_third_party_notices_for_target(
    project_root: &Path,
    config: &EngineConfig,
    target: Option<ExportTarget>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "THIRD-PARTY SOFTWARE AND ASSET NOTICES — {}\n",
        config.title
    ));
    if let Some(t) = target {
        out.push_str(&format!("Target: {}\n", t.slug()));
    }
    out.push_str("============================================================\n\n");
    out.push_str("Engine & Core Runtime:\n");
    out.push_str("- Mycelium Engine (MIT OR Apache-2.0)\n");
    out.push_str(
        "- SGL (https://github.com/stevepryde/sgl) (MIT OR Apache-2.0; sgl-post-fx Apache-2.0)\n",
    );
    out.push_str("  Alternative licence texts are retained as supplied; choosing MIT or Apache-2.0 does not require choosing both.\n\n");

    let resolved = collect_cargo_license_lines(project_root, config, target);
    out.push_str("Resolved Cargo Dependencies:\n");
    if resolved.lines.is_empty() {
        out.push_str("- (cargo metadata unavailable in offline/synthetic context)\n");
    } else {
        for line in &resolved.lines {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');

    if !resolved.sgl_notices.is_empty() {
        out.push_str("Bundled SGL Notices:\n");
        for (crate_name, text) in &resolved.sgl_notices {
            out.push_str(&format!("--- {crate_name} ---\n"));
            out.push_str(text.trim());
            out.push_str("\n\n");
        }
    }

    let licenses_ron = project_root.join("assets/LICENSES.ron");
    if let Ok(raw) = std::fs::read_to_string(&licenses_ron) {
        out.push_str("Asset Attributions (assets/LICENSES.ron):\n");
        out.push_str(raw.trim());
        out.push('\n');
    }

    out
}

#[derive(Default)]
pub(crate) struct ResolvedNotices {
    pub lines: BTreeSet<String>,
    pub sgl_notices: BTreeMap<String, String>,
}

fn collect_cargo_license_lines(
    project_root: &Path,
    config: &EngineConfig,
    target: Option<ExportTarget>,
) -> ResolvedNotices {
    if !project_root.join("Cargo.toml").is_file() {
        return ResolvedNotices::default();
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(project_root)
        .args(["metadata", "--format-version", "1"]);
    if project_root.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    if target == Some(ExportTarget::Web) {
        cmd.args(["--filter-platform", "wasm32-unknown-unknown"]);
    }
    let Ok(output) = cmd.stdin(Stdio::null()).output() else {
        return ResolvedNotices::default();
    };
    if !output.status.success() {
        return ResolvedNotices::default();
    }
    let Ok(meta) = serde_json::from_slice::<Value>(&output.stdout) else {
        return ResolvedNotices::default();
    };
    let root_pkg = target.map(|t| match t {
        ExportTarget::Server => server_package(config),
        ExportTarget::Native | ExportTarget::MacosApp | ExportTarget::Web => client_package(config),
    });
    let tree_crates = target.and_then(|t| {
        let pkg = root_pkg.as_deref()?;
        resolve_exact_cargo_tree_crates(project_root, pkg, t)
    });
    extract_cargo_notices_filtered(&meta, root_pkg.as_deref(), tree_crates.as_ref())
}

fn resolve_exact_cargo_tree_crates(
    project_root: &Path,
    package: &str,
    target: ExportTarget,
) -> Option<BTreeSet<(String, String)>> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let features = match target {
        ExportTarget::Server => "server",
        ExportTarget::Native | ExportTarget::MacosApp | ExportTarget::Web => "client,render-3d",
    };
    let mut cmd = Command::new(cargo);
    cmd.current_dir(project_root).args([
        "tree",
        "-p",
        package,
        "--no-default-features",
        "--features",
        features,
        "-e",
        "normal",
        "--prefix",
        "none",
    ]);
    if project_root.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    if target == ExportTarget::Web {
        cmd.args(["--target", "wasm32-unknown-unknown"]);
    }
    let out = cmd.stdin(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let mut set = BTreeSet::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(ver)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Some(stripped) = ver.strip_prefix('v') {
            set.insert((name.to_string(), stripped.to_string()));
        }
    }
    (!set.is_empty()).then_some(set)
}

#[cfg(test)]
pub(crate) fn extract_cargo_notices_from_metadata(
    meta: &Value,
    root_pkg: Option<&str>,
) -> ResolvedNotices {
    extract_cargo_notices_filtered(meta, root_pkg, None)
}

fn extract_cargo_notices_filtered(
    meta: &Value,
    root_pkg: Option<&str>,
    exact_tree: Option<&BTreeSet<(String, String)>>,
) -> ResolvedNotices {
    let mut out = ResolvedNotices::default();
    let Some(packages) = meta.get("packages").and_then(Value::as_array) else {
        return out;
    };

    let by_id: BTreeMap<&str, &Value> = packages
        .iter()
        .filter_map(|p| p.get("id").and_then(Value::as_str).map(|id| (id, p)))
        .collect();

    let allowed_ids: Option<BTreeSet<String>> = if exact_tree.is_none() {
        root_pkg.and_then(|pkg_name| resolve_reachable_package_ids(meta, &by_id, pkg_name))
    } else {
        None
    };

    for pkg in packages {
        let id = pkg.get("id").and_then(Value::as_str).unwrap_or("");
        let name = pkg.get("name").and_then(Value::as_str).unwrap_or("");
        let version = pkg.get("version").and_then(Value::as_str).unwrap_or("");
        if let Some(tree) = exact_tree
            && !tree.contains(&(name.to_string(), version.to_string()))
        {
            continue;
        }
        if let Some(allowed) = &allowed_ids
            && !allowed.contains(id)
        {
            continue;
        }
        let license = pkg
            .get("license")
            .and_then(Value::as_str)
            .unwrap_or("Unspecified");
        let repo = pkg.get("repository").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty() {
            if repo.is_empty() {
                out.lines.insert(format!("{name} {version} — {license}"));
            } else {
                out.lines
                    .insert(format!("{name} {version} — {license} ({repo})"));
            }
            if (name.starts_with("sgl-") || name.starts_with("mycelium-"))
                && let Some(manifest) = pkg.get("manifest_path").and_then(Value::as_str)
                && let Some(crate_dir) = Path::new(manifest).parent()
            {
                let notices_file = crate_dir.join(NOTICES_FILENAME);
                if notices_file.is_file()
                    && let Ok(text) = std::fs::read_to_string(&notices_file)
                {
                    out.sgl_notices.entry(name.to_string()).or_insert(text);
                }
            }
        }
    }
    out
}

fn resolve_reachable_package_ids(
    meta: &Value,
    by_id: &BTreeMap<&str, &Value>,
    root_pkg: &str,
) -> Option<BTreeSet<String>> {
    let nodes = meta
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(Value::as_array)?;
    let node_map: BTreeMap<&str, &Value> = nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(Value::as_str).map(|id| (id, n)))
        .collect();

    let workspace_members: BTreeSet<&str> = meta
        .get("workspace_members")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let root_id = by_id
        .iter()
        .find(|(id, pkg)| {
            workspace_members.contains(*id)
                && pkg.get("name").and_then(Value::as_str) == Some(root_pkg)
        })
        .or_else(|| {
            by_id
                .iter()
                .find(|(_, pkg)| pkg.get("name").and_then(Value::as_str) == Some(root_pkg))
        })
        .map(|(id, _)| (*id).to_string())?;

    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(root_id.clone());
    queue.push_back(root_id);

    while let Some(cur) = queue.pop_front() {
        let Some(node) = node_map.get(cur.as_str()) else {
            continue;
        };
        if let Some(deps) = node.get("deps").and_then(Value::as_array) {
            for dep in deps {
                let is_non_dev =
                    dep.get("dep_kinds")
                        .and_then(Value::as_array)
                        .is_none_or(|kinds| {
                            kinds.is_empty()
                                || kinds
                                    .iter()
                                    .any(|k| k.get("kind").and_then(Value::as_str) != Some("dev"))
                        });
                if !is_non_dev {
                    continue;
                }
                if let Some(pkg_id) = dep.get("pkg").and_then(Value::as_str)
                    && visited.insert(pkg_id.to_string())
                {
                    queue.push_back(pkg_id.to_string());
                }
            }
        } else if let Some(dep_ids) = node.get("dependencies").and_then(Value::as_array) {
            for dep_id in dep_ids.iter().filter_map(Value::as_str) {
                if visited.insert(dep_id.to_string()) {
                    queue.push_back(dep_id.to_string());
                }
            }
        }
    }

    Some(visited)
}

pub(crate) fn write_notices(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("writing {}: {e}", path.display()))
}

pub(crate) fn find_macos_icon(project_root: &Path) -> Option<PathBuf> {
    [
        project_root.join("assets/icon.icns"),
        project_root.join("icon.icns"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

pub(crate) fn sanitize_app_name(title: &str, fallback: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                ' '
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub(crate) fn bundle_identifier(exe_name: &str, title: &str) -> String {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    let id = if trimmed.is_empty() {
        exe_name
    } else {
        trimmed
    };
    format!("dev.mycelium.{id}")
}

pub(crate) fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn copy_executable_permissions(src: &Path, dst: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(src) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(dst, perms);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dst);
    }
}
