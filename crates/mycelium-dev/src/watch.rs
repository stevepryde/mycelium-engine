//! Change detection under `game/`.
//!
//! What has changed is decided by comparing each file's modification time,
//! size, and content hash with what was last sent, never by the watcher's
//! events alone. The watcher only says when to look; [`Host::sync_files`]
//! also looks before every forwarded tool call, so a call made right after
//! an edit reaches the game behind the notice of that edit.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::host::Host;

/// Changes closer together than this are looked at once.
const DEBOUNCE: Duration = Duration::from_millis(100);
/// Files up to this size (all `.ron`, `.nybl`, and small assets) are always
/// content-hashed. Larger binary files are only hashed when `modified` is
/// missing or within [`RECENT_MTIME_WINDOW`] of `SystemTime::now()`.
pub(crate) const LARGE_FILE_BYTES: u64 = 256 * 1024;
/// Window around `SystemTime::now()` during which even large files are
/// content-hashed so same-second, same-size rewrites are never missed.
const RECENT_MTIME_WINDOW: Duration = Duration::from_secs(2);

/// What a file looked like when it was last seen: modification time, size,
/// and a deterministic content hash (when hashed and readable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
    hash: Option<u128>,
}

/// Start watching `<root>/game`. The returned watcher must be kept alive.
pub fn watch(host: Arc<Host>) -> notify::Result<RecommendedWatcher> {
    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !matches!(event.kind, EventKind::Access(_))
        {
            let _ = tx.send(());
        }
    })?;
    watcher.watch(&host.root.join("game"), RecursiveMode::Recursive)?;

    tokio::spawn(async move {
        while rx.recv().await.is_some() {
            while let Ok(Some(())) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {}
            host.sync_files();
        }
    });
    Ok(watcher)
}

/// Every file path under `<root>/game`, relative to `root` with `/`
/// separators, without reading or hashing file contents. Names starting
/// with `.` are skipped, as the engine skips them.
pub fn list_paths(root: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    walk_paths(&root.join("game"), "game/", &mut paths);
    paths.sort();
    paths
}

fn walk_paths(dir: &Path, prefix: &str, paths: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let path = format!("{prefix}{name}");
        if meta.is_dir() {
            walk_paths(&entry.path(), &format!("{path}/"), paths);
        } else {
            paths.push(path);
        }
    }
}

/// Every file under `<root>/game`, by path relative to `root` with `/`
/// separators. Names starting with `.` are skipped, as the engine skips
/// them.
pub fn scan(root: &Path) -> BTreeMap<String, Stamp> {
    scan_with_previous(root, &BTreeMap::new())
}

/// [`scan`], reusing cached hashes for unchanged large files (`> 256 KiB`)
/// whose `mtime` is older than [`RECENT_MTIME_WINDOW`] so `sync_files()`
/// stays fast even with large 3D/audio assets.
pub fn scan_with_previous(
    root: &Path,
    previous: &BTreeMap<String, Stamp>,
) -> BTreeMap<String, Stamp> {
    let mut files = BTreeMap::new();
    let now = SystemTime::now();
    walk(&root.join("game"), "game/", now, previous, &mut files);
    files
}

fn is_recent(modified: Option<SystemTime>, now: SystemTime) -> bool {
    let Some(mtime) = modified else {
        return true;
    };
    match now.duration_since(mtime) {
        Ok(age) => age <= RECENT_MTIME_WINDOW,
        // Future mtime (e.g. clock skew): treat as recent.
        Err(_) => true,
    }
}

fn walk(
    dir: &Path,
    prefix: &str,
    now: SystemTime,
    previous: &BTreeMap<String, Stamp>,
    files: &mut BTreeMap<String, Stamp>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let path = format!("{prefix}{name}");
        if meta.is_dir() {
            walk(&entry.path(), &format!("{path}/"), now, previous, files);
        } else {
            let modified = meta.modified().ok();
            let len = meta.len();
            let hash = if len <= LARGE_FILE_BYTES || is_recent(modified, now) {
                hash_file(&entry.path())
            } else if let Some(prev) = previous
                .get(&path)
                .filter(|prev| prev.modified == modified && prev.len == len)
            {
                prev.hash
            } else {
                None
            };
            files.insert(path, Stamp { modified, len, hash });
        }
    }
}

/// 128-bit FNV-1a hash of a file's bytes, or `None` if it cannot be read.
fn hash_file(path: &Path) -> Option<u128> {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = OFFSET_BASIS;
    let mut buf = [0u8; 8192];
    loop {
        let read = file.read(&mut buf).ok()?;
        if read == 0 {
            return Some(hash);
        }
        for &byte in &buf[..read] {
            hash ^= u128::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
}

/// The paths that differ between two scans: created, modified or deleted.
pub fn changed(before: &BTreeMap<String, Stamp>, now: &BTreeMap<String, Stamp>) -> Vec<String> {
    let mut paths: Vec<String> = now
        .iter()
        .filter(|(path, stamp)| before.get(*path) != Some(stamp))
        .map(|(path, _)| path.clone())
        .collect();
    paths.extend(
        before
            .keys()
            .filter(|path| !now.contains_key(*path))
            .cloned(),
    );
    paths.sort();
    paths
}
