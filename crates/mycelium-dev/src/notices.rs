//! macOS `.app` bundle packaging and automated `THIRD_PARTY_NOTICES.txt` (`PROJ-7`, `PROJ-8`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_protocol::EngineConfig;
use serde_json::Value;

use crate::bundle::BUNDLE_FILENAME;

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

    Ok(app_dir)
}

/// Generate `THIRD_PARTY_NOTICES.txt` combining engine/SGL notices, resolved Cargo crate
/// licenses, and `assets/LICENSES.ron` attributions (`PROJ-8`).
#[must_use]
pub fn generate_third_party_notices(project_root: &Path, config: &EngineConfig) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "THIRD-PARTY SOFTWARE AND ASSET NOTICES — {}\n",
        config.title
    ));
    out.push_str("============================================================\n\n");
    out.push_str("Engine & Core Runtime:\n");
    out.push_str("- Mycelium Engine (MIT OR Apache-2.0)\n");
    out.push_str("- SGL (https://github.com/stevepryde/sgl) (MIT OR Apache-2.0)\n\n");

    let cargo_notices = collect_cargo_license_lines(project_root);
    out.push_str("Resolved Cargo Dependencies:\n");
    if cargo_notices.is_empty() {
        out.push_str("- (cargo metadata unavailable in offline/synthetic context)\n");
    } else {
        for line in cargo_notices {
            out.push_str("- ");
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push('\n');

    let licenses_ron = project_root.join("assets/LICENSES.ron");
    if let Ok(raw) = std::fs::read_to_string(&licenses_ron) {
        out.push_str("Asset Attributions (assets/LICENSES.ron):\n");
        out.push_str(raw.trim());
        out.push('\n');
    }

    out
}

fn collect_cargo_license_lines(project_root: &Path) -> BTreeSet<String> {
    let mut lines = BTreeSet::new();
    if !project_root.join("Cargo.toml").is_file() {
        return lines;
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let Ok(output) = Command::new(cargo)
        .current_dir(project_root)
        .args(["metadata", "--format-version", "1", "--locked"])
        .stdin(Stdio::null())
        .output()
    else {
        return lines;
    };
    if !output.status.success() {
        return lines;
    }
    let Ok(meta) = serde_json::from_slice::<Value>(&output.stdout) else {
        return lines;
    };
    let Some(packages) = meta.get("packages").and_then(Value::as_array) else {
        return lines;
    };
    for pkg in packages {
        let name = pkg.get("name").and_then(Value::as_str).unwrap_or("");
        let version = pkg.get("version").and_then(Value::as_str).unwrap_or("");
        let license = pkg
            .get("license")
            .and_then(Value::as_str)
            .unwrap_or("Unspecified");
        let repo = pkg.get("repository").and_then(Value::as_str).unwrap_or("");
        if !name.is_empty() {
            if repo.is_empty() {
                lines.insert(format!("{name} {version} — {license}"));
            } else {
                lines.insert(format!("{name} {version} — {license} ({repo})"));
            }
        }
    }
    lines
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
