//! Release exporter and browser dev page builder (`PROJ-7`, `PROJ-8`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mycelium_protocol::{EngineConfig, RoleConfig, Severity};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wasm_bindgen_cli_support::Bindgen;

use crate::assets::AssetCompiler;
use crate::bundle::{BUNDLE_FILENAME, pack_bundle};
use crate::compiler::parse_rustc_json_diagnostics;
use crate::host::format_compile_errors;
pub use crate::notices::{
    MacosAppSpec, NOTICES_FILENAME, generate_third_party_notices,
    generate_third_party_notices_for_target, package_macos_app,
};
use crate::notices::{
    bundle_identifier, copy_executable_permissions, find_macos_icon, sanitize_app_name,
    write_notices, xml_escape,
};

pub const EXPORT_DIR: &str = "export";
pub const WEB_HEADERS_FILENAME: &str = "_headers";

const WEB_HTML_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover" />
  <link rel="icon" href="data:," />
  <title>{{title}}</title>
  <style>
    html, body {
      margin: 0; padding: 0; width: 100%; height: 100%;
      background: #0a0d14; color: #e2e8f0; overflow: hidden;
      font-family: system-ui, -apple-system, sans-serif;
      user-select: none; -webkit-user-select: none;
    }
    #mycelium-canvas {
      display: block; width: 100%; height: 100%;
      outline: none; touch-action: none;
    }
    #mycelium-boot-overlay {
      position: fixed; inset: 0; display: flex; flex-direction: column;
      align-items: center; justify-content: center; gap: 12px;
      background: #0a0d14; pointer-events: none; z-index: 10;
    }
    #mycelium-boot-overlay[hidden] { display: none; }
    #mycelium-boot-overlay.error { pointer-events: auto; padding: 24px; text-align: center; }
    #mycelium-boot-overlay.error #mycelium-boot-status {
      color: #fda4af; max-width: 640px; line-height: 1.5; white-space: pre-wrap;
    }
    #mycelium-boot-spinner {
      width: 28px; height: 28px; border-radius: 50%;
      border: 2px solid rgba(76, 201, 240, 0.2); border-top-color: #4cc9f0;
      animation: mycelium-spin 0.8s linear infinite;
    }
    #mycelium-boot-overlay.error #mycelium-boot-spinner { display: none; }
    #mycelium-boot-status { font-size: 14px; color: #94a3b8; letter-spacing: 0.01em; }
    @keyframes mycelium-spin { to { transform: rotate(360deg); } }
  </style>
</head>
<body>
  <canvas id="mycelium-canvas" tabindex="0" oncontextmenu="event.preventDefault()"></canvas>
  <div id="mycelium-boot-overlay" role="status" aria-live="polite">
    <div id="mycelium-boot-spinner"></div>
    <div id="mycelium-boot-status">Loading WebAssembly &amp; game bundle…</div>
  </div>
  <script type="module">
    import init from "./game.js";
    const overlay = document.getElementById("mycelium-boot-overlay");
    const statusEl = document.getElementById("mycelium-boot-status");
    function fail(msg) {
      globalThis.__MYCELIUM_BOOT_ERROR = String(msg);
      if (overlay) {
        overlay.hidden = false;
        overlay.classList.add("error");
        overlay.setAttribute("role", "alert");
      }
      if (statusEl) statusEl.textContent = String(msg);
      console.error("Mycelium boot failed:", msg);
    }
    if (!("gpu" in navigator)) {
      fail("WebGPU is not supported or enabled in this browser. Please open in Chromium 113+, Edge 113+, Firefox 141+, or Safari 26+.");
    } else {
      const params = new URLSearchParams(window.location.search);
      globalThis.__MYCELIUM_CONNECT = params.get("connect") || "";
      // Kick off game.bundle HTTP fetch concurrently with streaming .wasm compilation.
      globalThis.__MYCELIUM_BUNDLE_PROMISE = fetch("./game.bundle");
      init().catch((err) => fail(err?.message || err));
    }
  </script>
</body>
</html>
"#;

const WEB_HEADERS_TEMPLATE: &str = r#"/*
  X-Content-Type-Options: nosniff
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: credentialless

/*.wasm
  Content-Type: application/wasm

/*.js
  Content-Type: text/javascript; charset=utf-8

/*.bundle
  Content-Type: application/octet-stream
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExportTarget {
    Native,
    MacosApp,
    Web,
    Server,
}

impl ExportTarget {
    pub const NAMES: [&str; 4] = ["native", "macos-app", "web", "server"];

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "native" => Ok(Self::Native),
            "macos-app" => Ok(Self::MacosApp),
            "web" => Ok(Self::Web),
            "server" => Ok(Self::Server),
            other => Err(format!(
                "unknown export target `{other}`; expected one of: {}",
                Self::NAMES.join(", ")
            )),
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::MacosApp => "macos-app",
            Self::Web => "web",
            Self::Server => "server",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportReport {
    pub target: ExportTarget,
    pub dir: PathBuf,
    pub files: Vec<(String, u64)>,
}

/// Export a release build for `target` into `export/<target>/` (`PROJ-7`, `PROJ-8`).
pub fn export_target(
    project_root: &Path,
    config: &EngineConfig,
    target: ExportTarget,
) -> Result<ExportReport, String> {
    ingest_assets_for_export(project_root)?;

    let out_dir = project_root.join(EXPORT_DIR).join(target.slug());
    reset_dir(&out_dir)?;

    let notices = generate_third_party_notices_for_target(project_root, config, Some(target));

    match target {
        ExportTarget::Native => {
            let pkg = client_package(config);
            let features = detect_client_export_features(project_root, &pkg);
            let exe = build_cargo_bin(
                project_root,
                "release",
                &pkg,
                None,
                &["--no-default-features", "--features", features],
            )?;
            let exe_name = exe
                .file_name()
                .ok_or_else(|| "built binary has no file name".to_string())?;
            let dest_exe = out_dir.join(exe_name);
            std::fs::copy(&exe, &dest_exe)
                .map_err(|e| format!("copying {}: {e}", dest_exe.display()))?;
            copy_executable_permissions(&exe, &dest_exe);
            pack_bundle(project_root, &out_dir.join(BUNDLE_FILENAME), false)?;
            write_notices(&out_dir.join(NOTICES_FILENAME), &notices)?;
        }
        ExportTarget::MacosApp => {
            let pkg = client_package(config);
            let features = detect_client_export_features(project_root, &pkg);
            let exe = build_cargo_bin(
                project_root,
                "release",
                &pkg,
                None,
                &["--no-default-features", "--features", features],
            )?;
            let exe_name = exe
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| "built binary has invalid UTF-8 name".to_string())?;
            let bundle_staging = project_root.join(".mycelium/tmp-export-bundle");
            pack_bundle(project_root, &bundle_staging, false)?;
            let bundle_bytes = std::fs::read(&bundle_staging)
                .map_err(|e| format!("reading {}: {e}", bundle_staging.display()))?;
            let _ = std::fs::remove_file(&bundle_staging);

            let display_name = if config.title.trim().is_empty() {
                "Mycelium Game".to_string()
            } else {
                config.title.clone()
            };
            let app_name = sanitize_app_name(&display_name, exe_name);
            let bundle_id = bundle_identifier(exe_name, &display_name);
            let icon_src = find_macos_icon(project_root);

            package_macos_app(
                &out_dir,
                &MacosAppSpec {
                    app_name: &app_name,
                    display_name: &display_name,
                    exe_name,
                    bundle_id: &bundle_id,
                    exe_src: &exe,
                    bundle_bytes: &bundle_bytes,
                    notices_text: &notices,
                    icon_src: icon_src.as_deref(),
                },
            )?;
        }
        ExportTarget::Web => {
            let pkg = client_package(config);
            let features = detect_client_export_features(project_root, &pkg);
            let wasm = build_cargo_wasm(
                project_root,
                "web",
                &pkg,
                &["--no-default-features", "--features", features],
            )?;
            emit_web_page(&wasm, &config.title, true, &out_dir)?;
            std::fs::write(out_dir.join(WEB_HEADERS_FILENAME), WEB_HEADERS_TEMPLATE)
                .map_err(|e| format!("writing {WEB_HEADERS_FILENAME}: {e}"))?;
            pack_bundle(project_root, &out_dir.join(BUNDLE_FILENAME), false)?;
            write_notices(&out_dir.join(NOTICES_FILENAME), &notices)?;
        }
        ExportTarget::Server => {
            let pkg = server_package(config);
            let exe = build_cargo_bin(
                project_root,
                "release",
                &pkg,
                None,
                &["--no-default-features", "--features", "server"],
            )?;
            let exe_name = exe
                .file_name()
                .ok_or_else(|| "built server binary has no file name".to_string())?;
            let dest_exe = out_dir.join(exe_name);
            std::fs::copy(&exe, &dest_exe)
                .map_err(|e| format!("copying {}: {e}", dest_exe.display()))?;
            copy_executable_permissions(&exe, &dest_exe);
            pack_bundle(project_root, &out_dir.join(BUNDLE_FILENAME), true)?;
            write_notices(&out_dir.join(NOTICES_FILENAME), &notices)?;
        }
    }

    let mut files = Vec::new();
    collect_report_files(&out_dir, "", &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(ExportReport {
        target,
        dir: out_dir,
        files,
    })
}

/// Build a browser role (`wasm32-unknown-unknown` with `dev` feature) for live serving.
pub(crate) fn build_browser_page(
    project_root: &Path,
    role: &str,
    role_cfg: &RoleConfig,
    title: &str,
) -> Result<PathBuf, String> {
    let wasm = build_cargo_wasm(
        project_root,
        "dev",
        &role_cfg.package,
        &["--features", "dev"],
    )?;
    let page_dir = project_root.join(".mycelium/pages").join(role);
    let staging = project_root
        .join(".mycelium/pages")
        .join(format!("{role}.staging"));
    reset_dir(&staging)?;
    emit_web_page(&wasm, title, false, &staging)?;
    if page_dir.exists() {
        std::fs::remove_dir_all(&page_dir)
            .map_err(|e| format!("removing {}: {e}", page_dir.display()))?;
    }
    std::fs::rename(&staging, &page_dir).map_err(|e| {
        format!(
            "moving {} to {}: {e}",
            staging.display(),
            page_dir.display()
        )
    })?;
    Ok(page_dir)
}

fn emit_web_page(
    wasm: &Path,
    title: &str,
    remove_names: bool,
    out_dir: &Path,
) -> Result<(), String> {
    let mut output = Bindgen::new()
        .input_path(wasm)
        .web(true)
        .map_err(|e| format!("wasm-bindgen config: {e:#}"))?
        .typescript(false)
        .remove_name_section(remove_names)
        .omit_default_module_path(false)
        .out_name("game")
        .generate_output()
        .map_err(|e| format!("wasm-bindgen generate: {e:#}"))?;
    output
        .emit(out_dir)
        .map_err(|e| format!("wasm-bindgen emit: {e:#}"))?;
    let html = render_web_html(title);
    std::fs::write(out_dir.join("index.html"), html).map_err(|e| format!("writing index.html: {e}"))
}

pub(crate) fn render_web_html(title: &str) -> String {
    let display = if title.trim().is_empty() {
        "Mycelium Game"
    } else {
        title
    };
    WEB_HTML_TEMPLATE.replace("{{title}}", &xml_escape(display))
}

#[cfg(test)]
pub(crate) const fn web_headers_template() -> &'static str {
    WEB_HEADERS_TEMPLATE
}

/// Inspect `shells/<pkg>/Cargo.toml` (falling back to `shells/client/Cargo.toml`) to determine
/// whether the client shell defaults to 3D (`"client,render-3d"`) or 2D-only (`"client"`),
/// always stripping `dev` for release exports (`ARCH-7`).
pub(crate) fn detect_client_export_features(project_root: &Path, pkg: &str) -> &'static str {
    let candidates = [
        project_root.join("shells").join(pkg).join("Cargo.toml"),
        project_root.join("shells/client/Cargo.toml"),
    ];
    for manifest_path in candidates {
        let Ok(text) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let mut in_features = false;
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.starts_with('[') {
                in_features = line == "[features]";
                continue;
            }
            if in_features
                && let Some(rhs) = line.strip_prefix("default")
                && let Some(rest) = rhs.trim_start().strip_prefix('=')
            {
                return if rest.contains("\"render-3d\"") {
                    "client,render-3d"
                } else {
                    "client"
                };
            }
        }
    }
    "client,render-3d"
}

pub(crate) fn ingest_assets_for_export(project_root: &Path) -> Result<(), String> {
    let summary = AssetCompiler::ingest_all(project_root)?;
    if summary.has_errors() {
        let errors: Vec<String> = summary
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| {
                let file = d.file.as_deref().unwrap_or("<assets>");
                format!("error: {file}: {}", d.message)
            })
            .collect();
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
    Ok(())
}

fn build_cargo_bin(
    project_root: &Path,
    profile: &str,
    package: &str,
    target: Option<&str>,
    extra_args: &[&str],
) -> Result<PathBuf, String> {
    let stdout = run_cargo_build(project_root, profile, package, target, extra_args)?;
    find_artifact(&stdout, package, "bin", None)
        .ok_or_else(|| format!("cargo build of `{package}` produced no binary"))
}

fn build_cargo_wasm(
    project_root: &Path,
    profile: &str,
    package: &str,
    extra_args: &[&str],
) -> Result<PathBuf, String> {
    let stdout = run_cargo_build(
        project_root,
        profile,
        package,
        Some("wasm32-unknown-unknown"),
        extra_args,
    )?;
    find_artifact(&stdout, package, "bin", Some("wasm"))
        .ok_or_else(|| format!("cargo build of `{package}` for wasm32 produced no .wasm artifact"))
}

fn run_cargo_build(
    project_root: &Path,
    profile: &str,
    package: &str,
    target: Option<&str>,
    extra_args: &[&str],
) -> Result<String, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(project_root).args([
        "build",
        "--profile",
        profile,
        "-p",
        package,
        "--message-format=json",
    ]);
    if let Some(t) = target {
        cmd.args(["--target", t]);
    }
    cmd.args(extra_args).stdin(Stdio::null());
    let output = cmd
        .output()
        .map_err(|e| format!("failed to run cargo build: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        let diags = parse_rustc_json_diagnostics(&stdout);
        if !diags.is_empty() {
            return Err(format_compile_errors(&diags));
        }
        return Err(format!(
            "cargo build `{package}` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(stdout)
}

fn find_artifact(
    stdout: &str,
    package: &str,
    kind: &str,
    required_ext: Option<&str>,
) -> Option<PathBuf> {
    let mut found = None;
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let matches_kind = val
            .get("target")
            .and_then(|t| t.get("kind"))
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some(kind)));
        if !matches_kind {
            continue;
        }
        let target_name = val
            .get("target")
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str);
        if let Some(ext) = required_ext {
            if let Some(files) = val.get("filenames").and_then(Value::as_array) {
                for f in files {
                    if let Some(p) = f.as_str().map(PathBuf::from)
                        && p.extension().and_then(|e| e.to_str()) == Some(ext)
                        && (target_name == Some(package) || found.is_none())
                    {
                        found = Some(p);
                    }
                }
            }
        } else if let Some(exe) = val.get("executable").and_then(Value::as_str)
            && (target_name == Some(package) || found.is_none())
        {
            found = Some(PathBuf::from(exe));
        }
    }
    found
}

pub(crate) fn client_package(config: &EngineConfig) -> String {
    config
        .roles
        .get("standalone")
        .or_else(|| config.roles.get("client"))
        .map_or_else(|| "client".to_string(), |r| r.package.clone())
}

pub(crate) fn server_package(config: &EngineConfig) -> String {
    config
        .roles
        .get("server")
        .map_or_else(|| "server".to_string(), |r| r.package.clone())
}

fn reset_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(|e| format!("removing {}: {e}", dir.display()))?;
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))
}

fn collect_report_files(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, u64)>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = entry
            .metadata()
            .map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
        if meta.is_dir() {
            collect_report_files(&entry.path(), &rel, out)?;
        } else if meta.is_file() {
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}
