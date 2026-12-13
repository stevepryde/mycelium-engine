//! File-stamp scanner, `notify` watcher, and `rustc` JSON diagnostic parser (`DEV-3`, `HOT-2`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use mycelium_protocol::{ContentFile, Severity, WireDiagnostic};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::blake3_hash::blake3_hash;

const DEBOUNCE: Duration = Duration::from_millis(100);
const SMALL_FILE_BYTES: u64 = 256 * 1024;
const RECENT_MTIME_WINDOW: Duration = Duration::from_secs(2);
const MAX_BROWSER_CONTENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
    pub hash: Option<[u8; 32]>,
}

/// Start a recursive `notify` file watcher invoking `on_change` after debounced edits.
pub fn spawn_watcher<F>(project_root: &Path, on_change: F) -> notify::Result<RecommendedWatcher>
where
    F: Fn() + Send + Sync + 'static,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !matches!(event.kind, EventKind::Access(_))
        {
            let _ = tx.send(());
        }
    })?;

    for sub in ["crates", "shells", "world", "shaders", "assets"] {
        let path = project_root.join(sub);
        if path.is_dir() {
            let _ = watcher.watch(&path, RecursiveMode::Recursive);
        }
    }
    let manifest = project_root.join("engine.ron");
    if manifest.is_file() {
        let _ = watcher.watch(&manifest, RecursiveMode::NonRecursive);
    }

    let cb = Arc::new(on_change);
    tokio::spawn(async move {
        while rx.recv().await.is_some() {
            while let Ok(Some(())) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {}
            let cb_run = cb.clone();
            let _ = tokio::task::spawn_blocking(move || cb_run()).await;
        }
    });

    Ok(watcher)
}

/// Parse `cargo build --message-format=json` lines into structured [`WireDiagnostic`] entries.
#[must_use]
pub fn parse_rustc_json_diagnostics(stdout: &str) -> Vec<WireDiagnostic> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = val.get("message") else {
            continue;
        };
        let level = msg.get("level").and_then(Value::as_str).unwrap_or("");
        let severity = if level.starts_with("error") {
            Severity::Error
        } else if level == "warning" {
            Severity::Warning
        } else {
            continue;
        };

        let main_text = msg
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let spans = msg
            .get("spans")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if spans.is_empty()
            && (main_text.starts_with("aborting due to ")
                || main_text.ends_with(" warning emitted")
                || main_text.ends_with(" warnings emitted"))
        {
            continue;
        }

        let primary = spans
            .iter()
            .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
            .or_else(|| spans.first());

        let file = primary
            .and_then(|s| s.get("file_name"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let line_no = primary
            .and_then(|s| s.get("line_start"))
            .and_then(Value::as_u64)
            .map(|n| n as u32);
        let col_no = primary
            .and_then(|s| s.get("column_start"))
            .and_then(Value::as_u64)
            .map(|n| n as u32);

        let mut full_message = main_text.to_string();
        if let Some(children) = msg.get("children").and_then(Value::as_array) {
            for child in children {
                let child_level = child.get("level").and_then(Value::as_str).unwrap_or("");
                if matches!(child_level, "help" | "note")
                    && let Some(child_msg) = child.get("message").and_then(Value::as_str)
                    && !child_msg.trim().is_empty()
                {
                    full_message.push_str("\n  ");
                    full_message.push_str(child_level);
                    full_message.push_str(": ");
                    full_message.push_str(child_msg.trim());
                }
            }
        }

        out.push(WireDiagnostic {
            severity,
            message: full_message,
            file,
            line: line_no,
            column: col_no,
        });
    }
    out
}

/// Extract the compiled dynamic library path from `cargo build --message-format=json` output.
#[must_use]
pub fn find_dylib_artifact(stdout: &str) -> Option<PathBuf> {
    let mut found = None;
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let is_dylib = val
            .get("target")
            .and_then(|t| t.get("kind"))
            .and_then(Value::as_array)
            .is_some_and(|kinds| {
                kinds
                    .iter()
                    .any(|k| matches!(k.as_str(), Some("cdylib" | "dylib")))
            });
        if !is_dylib {
            continue;
        }
        if let Some(filenames) = val.get("filenames").and_then(Value::as_array) {
            for f in filenames {
                if let Some(path_str) = f.as_str() {
                    let p = PathBuf::from(path_str);
                    if p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| matches!(ext, "dylib" | "so" | "dll"))
                    {
                        found = Some(p);
                    }
                }
            }
        }
    }
    found
}

pub(crate) fn scan_rust_files(
    project_root: &Path,
    previous: &BTreeMap<String, FileStamp>,
) -> BTreeMap<String, FileStamp> {
    let mut out = BTreeMap::new();
    let crates_dir = project_root.join("crates");
    let now = SystemTime::now();
    walk_stamps(&crates_dir, "crates", now, previous, &mut out, &|rel| {
        rel.ends_with(".rs") || rel.ends_with("/Cargo.toml") || rel == "crates/Cargo.toml"
    });
    for root_file in ["Cargo.toml", "Cargo.lock"] {
        let p = project_root.join(root_file);
        if let Ok(meta) = std::fs::metadata(&p)
            && meta.is_file()
        {
            let stamp = compute_stamp(&p, &meta, now, previous.get(root_file));
            out.insert(root_file.to_string(), stamp);
        }
    }
    out
}

pub(crate) fn scan_content_files(
    project_root: &Path,
    previous: &BTreeMap<String, FileStamp>,
) -> BTreeMap<String, FileStamp> {
    let mut out = BTreeMap::new();
    let now = SystemTime::now();
    for dir_name in ["world", "shaders", "assets"] {
        walk_stamps(
            &project_root.join(dir_name),
            dir_name,
            now,
            previous,
            &mut out,
            &|_| true,
        );
    }
    let engine_ron = project_root.join("engine.ron");
    if let Ok(meta) = std::fs::metadata(&engine_ron)
        && meta.is_file()
    {
        let stamp = compute_stamp(&engine_ron, &meta, now, previous.get("engine.ron"));
        out.insert("engine.ron".to_string(), stamp);
    }
    out
}

fn walk_stamps(
    dir: &Path,
    prefix: &str,
    now: SystemTime,
    previous: &BTreeMap<String, FileStamp>,
    out: &mut BTreeMap<String, FileStamp>,
    include_file: &dyn Fn(&str) -> bool,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let rel = format!("{prefix}/{name}");
        if meta.is_dir() {
            walk_stamps(&path, &rel, now, previous, out, include_file);
        } else if meta.is_file() && include_file(&rel) {
            let stamp = compute_stamp(&path, &meta, now, previous.get(&rel));
            out.insert(rel, stamp);
        }
    }
}

fn compute_stamp(
    path: &Path,
    meta: &std::fs::Metadata,
    now: SystemTime,
    prev: Option<&FileStamp>,
) -> FileStamp {
    let modified = meta.modified().ok();
    let len = meta.len();
    let is_recent = modified.is_none_or(|m| match now.duration_since(m) {
        Ok(age) => age <= RECENT_MTIME_WINDOW,
        Err(_) => true,
    });
    let hash = if len <= SMALL_FILE_BYTES || is_recent {
        std::fs::read(path).ok().map(|b| blake3_hash(&b))
    } else if let Some(p) = prev
        && p.modified == modified
        && p.len == len
    {
        p.hash
    } else {
        std::fs::read(path).ok().map(|b| blake3_hash(&b))
    };
    FileStamp {
        modified,
        len,
        hash,
    }
}

pub(crate) fn diff_stamps(
    prev: &BTreeMap<String, FileStamp>,
    next: &BTreeMap<String, FileStamp>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (path, stamp) in next {
        if prev.get(path) != Some(stamp) {
            changed.push(path.clone());
        }
    }
    for path in prev.keys() {
        if !next.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed
}

pub(crate) fn build_content_files(project_root: &Path, paths: &[String]) -> Vec<ContentFile> {
    let cache_root = project_root.join(".mycelium/cache");
    paths
        .iter()
        .map(|rel| {
            let full = if rel.starts_with("assets/") {
                let cached = cache_root.join(rel);
                if cached.is_file() {
                    cached
                } else {
                    project_root.join(rel)
                }
            } else {
                project_root.join(rel)
            };
            let bytes_base64 = match std::fs::read(&full) {
                Ok(bytes) if bytes.len() <= MAX_BROWSER_CONTENT_BYTES => Some(BASE64.encode(bytes)),
                _ => None,
            };
            ContentFile {
                path: rel.clone(),
                bytes_base64,
            }
        })
        .collect()
}
