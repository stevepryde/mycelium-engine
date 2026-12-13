//! Background `dev-hot` compiler coordinator (`DEV-3`, `HOT-2`).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Instant;

use mycelium_protocol::{ContentFile, Severity, WireDiagnostic};
use serde::{Deserialize, Serialize};

use crate::assets::{AssetCompiler, AssetIngestSummary};
use crate::watch::{
    FileStamp, build_content_files, diff_stamps, scan_content_files, scan_rust_files,
};
pub use crate::watch::{find_dylib_artifact, parse_rustc_json_diagnostics, spawn_watcher};

const MAX_RECENT_PANICS: usize = 32;

/// Outcome returned by [`Compiler::sync_changes`] (`DEV-3`, `HOT-2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    NoChanges,
    SwapLogic {
        generation: u64,
        dylib_path: PathBuf,
    },
    BuildFailed {
        duration_ms: u64,
        diagnostics: Vec<WireDiagnostic>,
    },
    FilesChanged {
        paths: Vec<String>,
        content_files: Vec<ContentFile>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RustSyncResult {
    pub generation: u64,
    pub dylib_path: Option<PathBuf>,
    pub duration_ms: u64,
    pub success: bool,
    pub diagnostics: Vec<WireDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentSyncResult {
    pub paths: Vec<String>,
    pub content_files: Vec<ContentFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub rust: Option<RustSyncResult>,
    pub content: Option<ContentSyncResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePanicRecord {
    pub process_id: String,
    pub tick: u64,
    pub system_slug: String,
    pub message: String,
    pub rolled_back: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildStatusSnapshot {
    pub generation: u64,
    pub last_dylib_path: Option<String>,
    pub last_compile_ms: Option<u64>,
    pub last_build_ok: bool,
    pub diagnostics: Vec<WireDiagnostic>,
    pub last_content_reload_paths: Vec<String>,
    pub runtime_panics: Vec<RuntimePanicRecord>,
    pub runtime_diagnostics: Vec<WireDiagnostic>,
    #[serde(default)]
    pub assets: AssetIngestSummary,
}

#[derive(Default)]
struct InnerState {
    rust_stamps: BTreeMap<String, FileStamp>,
    content_stamps: BTreeMap<String, FileStamp>,
    generation: u64,
    last_dylib_path: Option<PathBuf>,
    last_compile_ms: Option<u64>,
    last_build_ok: bool,
    diagnostics: Vec<WireDiagnostic>,
    last_content_reload_paths: Vec<String>,
    runtime_panics: VecDeque<RuntimePanicRecord>,
    runtime_diagnostics: VecDeque<WireDiagnostic>,
    assets: AssetIngestSummary,
}

/// Manages file-stamp tracking and `cargo build --profile dev-hot` execution.
pub struct Compiler {
    project_root: PathBuf,
    build_lock: Mutex<()>,
    state: Mutex<InnerState>,
}

impl Compiler {
    #[must_use]
    pub fn new(project_root: PathBuf) -> Self {
        let rust_stamps = scan_rust_files(&project_root, &BTreeMap::new());
        let content_stamps = scan_content_files(&project_root, &BTreeMap::new());
        let assets = AssetCompiler::ingest_all(&project_root).unwrap_or_default();
        Self {
            project_root,
            build_lock: Mutex::new(()),
            state: Mutex::new(InnerState {
                rust_stamps,
                content_stamps,
                last_build_ok: true,
                assets,
                ..InnerState::default()
            }),
        }
    }

    /// Synchronize both Rust and content changes, serializing concurrent callers so an
    /// MCP tool call after an edit always awaits any in-flight `dev-hot` build (`DEV-3`).
    pub fn sync_changes(&self) -> SyncOutcome {
        let report = self.sync_changes_detailed();
        if let Some(rust) = report.rust {
            if rust.success
                && let Some(dylib_path) = rust.dylib_path
            {
                return SyncOutcome::SwapLogic {
                    generation: rust.generation,
                    dylib_path,
                };
            }
            return SyncOutcome::BuildFailed {
                duration_ms: rust.duration_ms,
                diagnostics: rust.diagnostics,
            };
        }
        if let Some(content) = report.content {
            return SyncOutcome::FilesChanged {
                paths: content.paths,
                content_files: content.content_files,
            };
        }
        SyncOutcome::NoChanges
    }

    /// Detailed sync checking both content and Rust crates in one pass.
    pub fn sync_changes_detailed(&self) -> SyncReport {
        let _guard = self.build_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut report = SyncReport::default();

        let prev_content = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.content_stamps.clone()
        };
        let next_content = scan_content_files(&self.project_root, &prev_content);
        let changed_content = diff_stamps(&prev_content, &next_content);
        if !changed_content.is_empty() {
            let assets_updated = changed_content
                .iter()
                .any(|p| p.starts_with("assets/"))
                .then(|| AssetCompiler::ingest_all(&self.project_root).ok())
                .flatten();
            let mut valid_paths = Vec::with_capacity(changed_content.len());
            let mut wgsl_diags = Vec::new();
            for rel in &changed_content {
                if rel.ends_with(".wgsl") {
                    let full = self.project_root.join(rel);
                    if full.is_file()
                        && let Ok(src) = std::fs::read_to_string(&full)
                        && let Err(err) = crate::wgsl_check::validate_wgsl_source(rel, &src)
                    {
                        wgsl_diags.push(parse_wgsl_diagnostic(rel, &err));
                        continue;
                    }
                }
                valid_paths.push(rel.clone());
            }
            let content_files = build_content_files(&self.project_root, &valid_paths);
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.content_stamps = next_content;
                st.last_content_reload_paths = valid_paths.clone();
                if let Some(summary) = assets_updated {
                    st.assets = summary;
                }
                for diag in wgsl_diags {
                    if st.runtime_diagnostics.len() >= MAX_RECENT_PANICS {
                        st.runtime_diagnostics.pop_front();
                    }
                    st.runtime_diagnostics.push_back(diag);
                }
            }
            if !valid_paths.is_empty() {
                report.content = Some(ContentSyncResult {
                    paths: valid_paths,
                    content_files,
                });
            }
        }

        let prev_rust = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.rust_stamps.clone()
        };
        let next_rust = scan_rust_files(&self.project_root, &prev_rust);
        let changed_rust = diff_stamps(&prev_rust, &next_rust);
        if !changed_rust.is_empty() {
            let result = self.run_dev_hot_build();
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.rust_stamps = next_rust;
            st.last_compile_ms = Some(result.duration_ms);
            st.last_build_ok = result.success;
            st.diagnostics = result.diagnostics.clone();
            if result.success
                && let Some(path) = &result.dylib_path
            {
                st.generation = result.generation;
                st.last_dylib_path = Some(path.clone());
            }
            report.rust = Some(result);
        }

        report
    }

    /// Force a `dev-hot` build (used on initial process launch).
    pub fn build_dev_hot(&self) -> RustSyncResult {
        let _guard = self.build_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Record inputs before starting cargo. An edit during compilation
        // (including the fix for an error) must still trigger the next build.
        let previous = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rust_stamps
            .clone();
        let stamps = scan_rust_files(&self.project_root, &previous);
        let result = self.run_dev_hot_build();
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.rust_stamps = stamps;
        st.last_compile_ms = Some(result.duration_ms);
        st.last_build_ok = result.success;
        st.diagnostics = result.diagnostics.clone();
        if result.success
            && let Some(path) = &result.dylib_path
        {
            st.generation = result.generation;
            st.last_dylib_path = Some(path.clone());
        }
        result
    }

    fn run_dev_hot_build(&self) -> RustSyncResult {
        let current_gen = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.generation
        };
        let started = Instant::now();
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let output = Command::new(cargo)
            .current_dir(&self.project_root)
            .args([
                "build",
                "--profile",
                "dev-hot",
                "-p",
                "game-logic-dylib",
                "--message-format=json",
            ])
            .stdin(Stdio::null())
            .output();
        let duration_ms = started.elapsed().as_millis() as u64;

        let output = match output {
            Ok(out) => out,
            Err(err) => {
                return RustSyncResult {
                    generation: current_gen,
                    dylib_path: None,
                    duration_ms,
                    success: false,
                    diagnostics: vec![WireDiagnostic {
                        severity: Severity::Error,
                        message: format!("failed to execute cargo build: {err}"),
                        file: None,
                        line: None,
                        column: None,
                    }],
                };
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut diagnostics = parse_rustc_json_diagnostics(&stdout);

        if !output.status.success() {
            if diagnostics.is_empty() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let msg = if stderr.is_empty() {
                    format!("cargo build failed with status {}", output.status)
                } else {
                    stderr
                };
                diagnostics.push(WireDiagnostic {
                    severity: Severity::Error,
                    message: msg,
                    file: None,
                    line: None,
                    column: None,
                });
            }
            return RustSyncResult {
                generation: current_gen,
                dylib_path: None,
                duration_ms,
                success: false,
                diagnostics,
            };
        }

        let Some(built_dylib) = find_dylib_artifact(&stdout) else {
            diagnostics.push(WireDiagnostic {
                severity: Severity::Error,
                message:
                    "cargo build succeeded but produced no cdylib artifact for game-logic-dylib"
                        .to_string(),
                file: None,
                line: None,
                column: None,
            });
            return RustSyncResult {
                generation: current_gen,
                dylib_path: None,
                duration_ms,
                success: false,
                diagnostics,
            };
        };

        let next_gen = current_gen + 1;
        let hot_dir = self.project_root.join(".mycelium/hot");
        if let Err(err) = std::fs::create_dir_all(&hot_dir) {
            diagnostics.push(WireDiagnostic {
                severity: Severity::Error,
                message: format!("failed to create {}: {err}", hot_dir.display()),
                file: None,
                line: None,
                column: None,
            });
            return RustSyncResult {
                generation: current_gen,
                dylib_path: None,
                duration_ms,
                success: false,
                diagnostics,
            };
        }

        let ext = std::env::consts::DLL_EXTENSION;
        let dest = hot_dir.join(format!("libgame_logic_gen{next_gen}.{ext}"));
        if let Err(err) = std::fs::copy(&built_dylib, &dest) {
            diagnostics.push(WireDiagnostic {
                severity: Severity::Error,
                message: format!(
                    "failed to copy {} to {}: {err}",
                    built_dylib.display(),
                    dest.display()
                ),
                file: None,
                line: None,
                column: None,
            });
            return RustSyncResult {
                generation: current_gen,
                dylib_path: None,
                duration_ms,
                success: false,
                diagnostics,
            };
        }

        RustSyncResult {
            generation: next_gen,
            dylib_path: Some(dest),
            duration_ms,
            success: true,
            diagnostics,
        }
    }

    pub fn record_runtime_panic(&self, panic: RuntimePanicRecord) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.runtime_panics.len() >= MAX_RECENT_PANICS {
            st.runtime_panics.pop_front();
        }
        st.runtime_panics.push_back(panic);
    }

    pub fn record_runtime_diagnostic(&self, diag: WireDiagnostic) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.runtime_diagnostics.len() >= MAX_RECENT_PANICS {
            st.runtime_diagnostics.pop_front();
        }
        st.runtime_diagnostics.push_back(diag);
    }

    /// Return active compiler diagnostics if the latest `dev-hot` build failed (`DEV-3`).
    #[must_use]
    pub fn active_build_failure(&self) -> Option<Vec<WireDiagnostic>> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (!st.last_build_ok).then(|| st.diagnostics.clone())
    }

    #[cfg(test)]
    pub(crate) fn set_build_failure_for_test(&self, diagnostics: Vec<WireDiagnostic>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_build_ok = false;
        st.diagnostics = diagnostics;
    }

    #[must_use]
    pub fn status(&self) -> BuildStatusSnapshot {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        BuildStatusSnapshot {
            generation: st.generation,
            last_dylib_path: st.last_dylib_path.as_ref().map(|p| p.display().to_string()),
            last_compile_ms: st.last_compile_ms,
            last_build_ok: st.last_build_ok,
            diagnostics: st.diagnostics.clone(),
            last_content_reload_paths: st.last_content_reload_paths.clone(),
            runtime_panics: st.runtime_panics.iter().cloned().collect(),
            runtime_diagnostics: st.runtime_diagnostics.iter().cloned().collect(),
            assets: st.assets.clone(),
        }
    }

    #[must_use]
    pub fn current_dylib(&self) -> Option<(u64, PathBuf)> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_dylib_path
            .as_ref()
            .filter(|_| st.generation > 0)
            .map(|p| (st.generation, p.clone()))
    }

    /// Collect all current content files as `ContentFile` entries (for initial browser attach).
    #[must_use]
    pub fn all_content_files(&self) -> Vec<ContentFile> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let paths: Vec<String> = st.content_stamps.keys().cloned().collect();
        build_content_files(&self.project_root, &paths)
    }
}

fn parse_wgsl_diagnostic(rel: &str, err: &str) -> WireDiagnostic {
    // Format from `wgsl_check`: `<rel>:<line>:<col>: <msg>`
    let (line, column) = err
        .strip_prefix(rel)
        .and_then(|s| s.strip_prefix(':'))
        .and_then(|rest| {
            let mut parts = rest.splitn(3, ':');
            let l = parts.next()?.parse::<u32>().ok()?;
            let c = parts.next()?.parse::<u32>().ok()?;
            Some((Some(l), Some(c)))
        })
        .unwrap_or((None, None));
    WireDiagnostic {
        severity: Severity::Error,
        message: err.to_string(),
        file: Some(rel.to_string()),
        line,
        column,
    }
}

// A fix can land while cargo is still returning its diagnostics. If the
// compiler stamps files at the end of the failed build it misses that edit.
#[test]
fn repair_during_build_is_picked_up_without_another_save() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("crates/game-logic-dylib/src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"
        [workspace]
        members = ["crates/game-logic-dylib"]
        resolver = "3"
        [profile.dev-hot]
        inherits = "dev"
    "#,
    )
    .unwrap();
    let logic = root.join("crates/game-logic-dylib");
    fs::write(
        logic.join("Cargo.toml"),
        r#"
        [package]
        name = "game-logic-dylib"
        version = "0.1.0"
        edition = "2024"
        [lib]
        crate-type = ["cdylib"]
    "#,
    )
    .unwrap();
    fs::write(logic.join("src/lib.rs"), "invalid input").unwrap();
    fs::write(
        logic.join("build.rs"),
        r#"
        fn main() {
            if !std::path::Path::new("repaired").exists() {
                std::fs::write("src/lib.rs", "pub fn run() {}").unwrap();
                std::fs::write("repaired", "").unwrap();
                panic!("first compilation failed");
            }
        }
    "#,
    )
    .unwrap();
    // Avoid an incidental Cargo.lock change hiding the missed source edit.
    fs::write(
        root.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"game-logic-dylib\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let compiler = Compiler::new(root.into());
    let failure = compiler.build_dev_hot();
    assert!(!failure.success);
    assert!(logic.join("repaired").exists(), "{:?}", failure.diagnostics);
    let result = compiler.sync_changes();
    assert!(
        matches!(&result, SyncOutcome::SwapLogic { dylib_path, .. } if dylib_path.is_file()),
        "{result:?}"
    );
    assert!(compiler.active_build_failure().is_none());
}
