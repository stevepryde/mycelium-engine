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

/// What a file looked like when it was last seen: modification time, size,
/// and a deterministic content hash (when readable).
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

/// Every file under `<root>/game`, by path relative to `root` with `/`
/// separators. Names starting with `.` are skipped, as the engine skips
/// them.
pub fn scan(root: &Path) -> BTreeMap<String, Stamp> {
    let mut files = BTreeMap::new();
    walk(&root.join("game"), "game/", &mut files);
    files
}

fn walk(dir: &Path, prefix: &str, files: &mut BTreeMap<String, Stamp>) {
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
            walk(&entry.path(), &format!("{path}/"), files);
        } else {
            let entry_path = entry.path();
            files.insert(
                path,
                Stamp {
                    modified: meta.modified().ok(),
                    len: meta.len(),
                    hash: hash_file(&entry_path),
                },
            );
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
