//! Shared project-side Director notes. Only dev tools read this file. It sits
//! next to `world/`, outside both the runtime bundle and content watcher.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::DirectorAnnotation;

#[must_use]
pub fn annotation_path(root: &Path) -> PathBuf {
    root.join("world.annotations.json")
}

pub fn load(root: &Path) -> Result<Vec<DirectorAnnotation>, String> {
    let path = annotation_path(root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Reading {}: {e}", path.display())),
    };
    let records: Vec<DirectorAnnotation> =
        serde_json::from_slice(&bytes).map_err(|e| format!("Parsing {}: {e}", path.display()))?;
    let mut ids = HashSet::new();
    for record in &records {
        if record.id.is_empty() || !ids.insert(&record.id) {
            return Err(format!(
                "Missing or duplicate annotation ID in {}",
                path.display()
            ));
        }
    }
    Ok(records)
}

// Lock a stable inode, not the data file replaced by rename. The game and
// supervisor are separate processes and both can edit during a single frame.
fn edit<T>(
    root: &Path,
    change: impl FnOnce(&mut Vec<DirectorAnnotation>) -> Result<T, String>,
) -> Result<T, String> {
    let dir = root.join(".mycelium");
    fs::create_dir_all(&dir).map_err(|e| format!("Creating {}: {e}", dir.display()))?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("annotations.lock"))
        .map_err(|e| format!("Opening annotation lock: {e}"))?;
    lock.lock()
        .map_err(|e| format!("Locking annotations: {e}"))?;
    let mut records = load(root)?;
    let result = change(&mut records)?;
    let path = annotation_path(root);
    let mut bytes = serde_json::to_vec_pretty(&records).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    let temporary = dir.join(format!("annotations-{:x}.tmp", timestamp()?));
    let written = {
        let mut file = File::create_new(&temporary)
            .map_err(|e| format!("Creating {}: {e}", temporary.display()))?;
        file.write_all(&bytes).and_then(|()| file.sync_all())
    };
    if let Err(e) = written.and_then(|()| fs::rename(&temporary, &path)) {
        let _ = fs::remove_file(temporary);
        return Err(format!("Saving {}: {e}", path.display()));
    }
    Ok(result)
}

fn timestamp() -> Result<u128, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .map_err(|e| e.to_string())
}

fn locate(records: &[DirectorAnnotation], old: &DirectorAnnotation) -> Result<usize, String> {
    records
        .iter()
        .position(|r| r.id == old.id && r.revision == old.revision)
        .ok_or_else(|| {
            format!(
                "Annotation {} changed or was deleted. Reload before editing.",
                old.id
            )
        })
}

fn revise(note: &mut DirectorAnnotation, previous: u64) -> Result<(), String> {
    note.text = note.text.trim().to_owned();
    if note.text.is_empty() {
        return Err("Enter annotation text".into());
    }
    // JSON encodes non-finite floats as null, which would make the world file unreadable.
    if !note.camera_local.is_finite()
        || !note.camera_forward.is_finite()
        || !note.fov_y_degrees.is_finite()
        || note.pins.iter().any(|p| {
            !p.local_pos.is_finite()
                || !p.normal.is_finite()
                || p.global_pos
                    .is_some_and(|v| !v.into_iter().all(f64::is_finite))
                || p.world_aabb
                    .is_some_and(|(lo, hi)| !lo.into_iter().chain(hi).all(f32::is_finite))
        })
        || note
            .zone
            .as_ref()
            .is_some_and(|z| !z.center_local.is_finite() || !z.half_extents.is_finite())
    {
        return Err("Invalid spatial coordinates in annotation".into());
    }
    note.revision = previous
        .checked_add(1)
        .ok_or("Annotation revision exhausted")?;
    Ok(())
}

// Another window can have committed the same display name since selection.
fn unique_labels(note: &mut DirectorAnnotation, records: &[DirectorAnnotation]) {
    let mut used: HashSet<String> = records
        .iter()
        .flat_map(|r| {
            r.pins
                .iter()
                .map(|p| &p.name)
                .chain(r.zone.iter().map(|z| &z.name))
        })
        .map(|s| s.trim_start_matches('@').to_owned())
        .collect();
    let mut assign = |name: &mut String, prefix: &str| {
        let mut index = 1;
        while name.is_empty() || !used.insert(name.trim_start_matches('@').to_owned()) {
            *name = format!("@{prefix}{index}");
            index += 1;
        }
    };
    for pin in &mut note.pins {
        assign(&mut pin.name, "");
    }
    if let Some(zone) = &mut note.zone {
        assign(&mut zone.name, "zone_");
    }
}

/// Create a new annotation, or restore a deleted one with its original ID.
pub fn insert(root: &Path, mut note: DirectorAnnotation) -> Result<DirectorAnnotation, String> {
    edit(root, |records| {
        if note.id.is_empty() {
            note.id = format!("a{:x}", timestamp()?);
        }
        if records.iter().any(|r| r.id == note.id) {
            return Err(format!("Annotation {} already exists", note.id));
        }
        unique_labels(&mut note, records);
        let previous = note.revision;
        revise(&mut note, previous)?;
        records.push(note.clone());
        Ok(note)
    })
}

/// Compare against the revision which the editor actually displayed.
pub fn replace(
    root: &Path,
    old: &DirectorAnnotation,
    mut new: DirectorAnnotation,
) -> Result<DirectorAnnotation, String> {
    edit(root, |records| {
        let index = locate(records, old)?;
        new.id.clone_from(&old.id);
        revise(&mut new, old.revision)?;
        records[index] = new.clone();
        Ok(new)
    })
}

pub fn remove(root: &Path, old: &DirectorAnnotation) -> Result<(), String> {
    edit(root, |records| {
        let index = locate(records, old)?;
        records.remove(index);
        Ok(())
    })
}
