//! Watches `game/` and sends debounced `files_changed` to every connected process.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mycelium_protocol::HostMessage;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::host::Host;

/// Changes closer together than this are sent as one notice.
const DEBOUNCE: Duration = Duration::from_millis(100);

/// Start watching `<root>/game`. The returned watcher must be kept alive.
pub fn watch(host: Arc<Host>) -> notify::Result<RecommendedWatcher> {
    let root = host.root.clone();
    let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !matches!(event.kind, EventKind::Access(_))
        {
            for path in event.paths {
                let _ = tx.send(path);
            }
        }
    })?;
    watcher.watch(&root.join("game"), RecursiveMode::Recursive)?;

    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut paths = BTreeSet::new();
            paths.insert(relative(&root, &first));
            while let Ok(Some(path)) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {
                paths.insert(relative(&root, &path));
            }
            host.broadcast(HostMessage::FilesChanged {
                paths: paths.into_iter().collect(),
            });
        }
    });
    Ok(watcher)
}

/// `path` relative to the project root with `/` separators.
fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}
