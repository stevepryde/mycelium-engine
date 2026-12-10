//! Packed 64-byte-aligned `game.bundle` archive (`PROJ-6`).
//!
//! Binary layout (little-endian):
//! - `[0..8]`: magic `b"MYCEBNDL"`
//! - `[8..12]`: format version `1u32`
//! - `[12..16]`: entry count `u32`
//! - Entry table (`entry_count` records, sorted lexicographically by `path`):
//!   - `path_len: u32`
//!   - `path_utf8: [u8; path_len]`
//!   - `offset: u64` (multiple of 64)
//!   - `len: u64`
//!   - `blake3: [u8; 32]`
//! - Zero-padding up to the first 64-byte boundary.
//! - Each payload at `offset..offset + len`, followed by zero-padding to the next 64-byte boundary.

use std::collections::BTreeMap;
use std::path::Path;

use crate::blake3_hash::blake3_hash;

pub use mycelium_schema::bundle::{
    BUNDLE_ALIGNMENT, BUNDLE_FILENAME, BUNDLE_MAGIC, BUNDLE_VERSION, BundleEntry, BundleReader,
};

const SERVER_EXCLUDED_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "ktx2", "hdr", "pmrem", "wav", "mp3", "ogg", "ttf", "wgsl", "glb", "gltf",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleManifest {
    pub entries: Vec<BundleEntry>,
    pub total_bytes: u64,
    pub server_only: bool,
}

#[inline]
fn align_up(value: u64, align: u64) -> u64 {
    let rem = value % align;
    if rem == 0 {
        value
    } else {
        value + (align - rem)
    }
}

fn is_server_excluded(path: &str) -> bool {
    let Some((_, ext)) = path.rsplit_once('.') else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SERVER_EXCLUDED_EXTENSIONS.contains(&lower.as_str())
}

fn has_compiled_replacement(raw_rel: &str, compiled: &BTreeMap<String, Vec<u8>>) -> bool {
    let Some((stem, ext)) = raw_rel.rsplit_once('.') else {
        return false;
    };
    match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" => compiled.contains_key(&format!("{stem}.ktx2")),
        "hdr" => compiled.contains_key(&format!("{stem}.pmrem")),
        _ => false,
    }
}

fn collect_dir(
    root_dir: &Path,
    rel_prefix: &str,
    required_ext: Option<&str>,
    server_only: bool,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    if !root_dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(root_dir)
        .map_err(|e| format!("reading {}: {e}", root_dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("reading {}: {e}", root_dir.display()))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let full = entry.path();
        let meta = std::fs::symlink_metadata(&full)
            .map_err(|e| format!("stat {}: {e}", full.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        if rel == "tapes" || rel.starts_with("tapes/") {
            continue;
        }
        if meta.is_dir() {
            collect_dir(&full, &rel, required_ext, server_only, out)?;
        } else if meta.is_file() {
            if let Some(ext) = required_ext {
                let matches = full
                    .extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case(ext));
                if !matches {
                    continue;
                }
            }
            if server_only && is_server_excluded(&rel) {
                continue;
            }
            let bytes =
                std::fs::read(&full).map_err(|e| format!("reading {}: {e}", full.display()))?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Pack `engine.ron`, `world/**/*.ron`, `shaders/**/*.wgsl`, and compiled/raw `assets/**/*` into a
/// deterministic 64-byte-aligned `game.bundle` archive at `out_file` (`PROJ-6`).
pub fn pack_bundle(
    project_root: &Path,
    out_file: &Path,
    server_only: bool,
) -> Result<BundleManifest, String> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    let engine_ron = project_root.join("engine.ron");
    if engine_ron.is_file() {
        let bytes = std::fs::read(&engine_ron)
            .map_err(|e| format!("reading {}: {e}", engine_ron.display()))?;
        files.insert("engine.ron".to_string(), bytes);
    }

    collect_dir(
        &project_root.join("world"),
        "world",
        Some("ron"),
        server_only,
        &mut files,
    )?;
    if !server_only {
        collect_dir(
            &project_root.join("shaders"),
            "shaders",
            Some("wgsl"),
            server_only,
            &mut files,
        )?;
    }
    // Compiled cache assets take precedence over raw intermediate sources (`PROJ-6`).
    let mut compiled_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    collect_dir(
        &project_root.join(".mycelium/cache/assets"),
        "assets",
        None,
        server_only,
        &mut compiled_assets,
    )?;

    let mut raw_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    collect_dir(
        &project_root.join("assets"),
        "assets",
        None,
        server_only,
        &mut raw_assets,
    )?;
    for (rel, bytes) in raw_assets {
        if has_compiled_replacement(&rel, &compiled_assets) {
            continue;
        }
        files.insert(rel, bytes);
    }
    files.extend(compiled_assets);

    let entry_count = u32::try_from(files.len())
        .map_err(|_| format!("too many bundle entries ({})", files.len()))?;

    let mut table_bytes: u64 = 16; // magic (8) + version (4) + count (4)
    for path in files.keys() {
        let path_len =
            u32::try_from(path.len()).map_err(|_| format!("bundle entry path too long: {path}"))?;
        // path_len (4) + path_utf8 + offset (8) + len (8) + blake3 (32)
        table_bytes = table_bytes
            .checked_add(4 + u64::from(path_len) + 8 + 8 + 32)
            .ok_or_else(|| "bundle table size overflow".to_string())?;
    }

    let mut cursor = align_up(table_bytes, BUNDLE_ALIGNMENT);
    let mut manifest_entries = Vec::with_capacity(files.len());
    let mut payloads: Vec<&[u8]> = Vec::with_capacity(files.len());

    for (path, data) in &files {
        let offset = cursor;
        let len = data.len() as u64;
        let hash = blake3_hash(data);
        manifest_entries.push(BundleEntry {
            path: path.clone(),
            offset,
            len,
            blake3: hash,
        });
        payloads.push(data.as_slice());
        cursor = align_up(offset + len, BUNDLE_ALIGNMENT);
    }

    let total_bytes = cursor;
    let total_usize = usize::try_from(total_bytes)
        .map_err(|_| format!("bundle exceeds addressable size ({total_bytes} bytes)"))?;
    let mut out = Vec::with_capacity(total_usize);
    out.extend_from_slice(BUNDLE_MAGIC);
    out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());

    for entry in &manifest_entries {
        let path_bytes = entry.path.as_bytes();
        out.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(path_bytes);
        out.extend_from_slice(&entry.offset.to_le_bytes());
        out.extend_from_slice(&entry.len.to_le_bytes());
        out.extend_from_slice(&entry.blake3);
    }

    let data_start = align_up(table_bytes, BUNDLE_ALIGNMENT) as usize;
    out.resize(data_start, 0);

    for (entry, payload) in manifest_entries.iter().zip(payloads.iter()) {
        debug_assert_eq!(out.len() as u64, entry.offset);
        out.extend_from_slice(payload);
        let next_aligned = align_up(out.len() as u64, BUNDLE_ALIGNMENT) as usize;
        out.resize(next_aligned, 0);
    }
    debug_assert_eq!(out.len() as u64, total_bytes);

    if let Some(parent) = out_file.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    std::fs::write(out_file, &out).map_err(|e| format!("writing {}: {e}", out_file.display()))?;

    Ok(BundleManifest {
        entries: manifest_entries,
        total_bytes,
        server_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_bundle_retains_glb_beside_mesh_bin_and_server_excludes_glb() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("assets/chars")).unwrap();
        std::fs::create_dir_all(root.join(".mycelium/cache/assets/chars")).unwrap();

        std::fs::write(root.join("assets/chars/hero.glb"), b"glTF-raw-payload").unwrap();
        std::fs::write(
            root.join(".mycelium/cache/assets/chars/hero.mesh.bin"),
            b"collision-mesh-bin",
        )
        .unwrap();

        let client_out = root.join("client.bundle");
        pack_bundle(root, &client_out, false).expect("pack client bundle");
        let client_bytes = std::fs::read(&client_out).unwrap();
        let client_reader = BundleReader::from_slice(&client_bytes).unwrap();
        assert_eq!(
            client_reader.get("assets/chars/hero.glb"),
            Some(&b"glTF-raw-payload"[..]),
            "client/web game.bundle must retain raw .glb alongside compiled .mesh.bin"
        );
        assert!(client_reader.get("assets/chars/hero.mesh.bin").is_some());

        let server_out = root.join("server.bundle");
        pack_bundle(root, &server_out, true).expect("pack server bundle");
        let server_bytes = std::fs::read(&server_out).unwrap();
        let server_reader = BundleReader::from_slice(&server_bytes).unwrap();
        assert!(
            server_reader.get("assets/chars/hero.glb").is_none(),
            "server_only bundle must strip visual .glb models"
        );
        assert!(
            server_reader.get("assets/chars/hero.mesh.bin").is_some(),
            "server_only bundle must keep .mesh.bin collision artifacts"
        );
    }
}
