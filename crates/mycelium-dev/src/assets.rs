//! Content-addressed automated asset ingestion daemon (`PROJ-3`..`PROJ-5`, `D-28`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mycelium_protocol::{Severity, WireDiagnostic};
use serde::{Deserialize, Serialize};

use crate::assets_audio::{ingest_audio, ingest_font};
use crate::assets_glb::ingest_glb_or_gltf;
use crate::assets_media::{ingest_hdr, ingest_ktx2, ingest_raster_image};
use crate::blake3_hash::{blake3_hash, to_hex};

pub const ASSET_CACHE_DIR: &str = ".mycelium/cache/assets";
pub const CACHE_INDEX_FILENAME: &str = ".cache_index.json";
pub const CACHE_INDEX_VERSION: u32 = 1;
pub const MAX_MESH_LODS: usize = 8;
pub const MAX_MESH_TRIANGLES: usize = 500_000;
pub const MAX_TEXTURE_DIM: u32 = 8_192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Mesh,
    Texture,
    Environment,
    Audio,
    Font,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIngestSummary {
    pub total_assets: usize,
    pub rebuilt: usize,
    pub cached_hits: usize,
    pub failed: usize,
    pub warnings: usize,
    pub diagnostics: Vec<WireDiagnostic>,
}

impl AssetIngestSummary {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.failed > 0
            || self
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCacheEntry {
    pub relative_path: String,
    pub source_blake3_hex: String,
    pub kind: AssetKind,
    pub artifact_paths: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<WireDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCacheIndex {
    pub version: u32,
    pub entries: BTreeMap<String, AssetCacheEntry>,
}

impl Default for AssetCacheIndex {
    fn default() -> Self {
        Self {
            version: CACHE_INDEX_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

pub(crate) struct IngestArtifactOutput {
    pub kind: AssetKind,
    pub artifacts: Vec<(String, Vec<u8>)>,
    pub warnings: Vec<WireDiagnostic>,
}

/// Content-addressed asset ingestion daemon (`D-28`, `PROJ-3`..`PROJ-5`).
pub struct AssetCompiler;

impl AssetCompiler {
    /// Scan `project_root/assets/**/*`, validate/compile changed assets into
    /// `.mycelium/cache/assets/`, skip unchanged entries via `(relative_path, blake3)` cache hits,
    /// and preserve prior valid cached artifacts if an edited source asset is malformed.
    pub fn ingest_all(project_root: &Path) -> Result<AssetIngestSummary, String> {
        let assets_dir = project_root.join("assets");
        if !assets_dir.is_dir() {
            return Ok(AssetIngestSummary::default());
        }

        let cache_root = project_root.join(ASSET_CACHE_DIR);
        std::fs::create_dir_all(&cache_root)
            .map_err(|e| format!("creating {}: {e}", cache_root.display()))?;

        let mut index = load_cache_index(&cache_root);
        let mut discovered = Vec::new();
        collect_asset_files(&assets_dir, "assets", &mut discovered)?;
        discovered.sort();

        let mut summary = AssetIngestSummary::default();
        let mut seen_rel_paths = BTreeSet::new();

        for (rel_path, full_path) in discovered {
            let Some(kind) = classify_asset_path(&rel_path) else {
                continue;
            };
            seen_rel_paths.insert(rel_path.clone());
            summary.total_assets += 1;

            let bytes = match std::fs::read(&full_path) {
                Ok(b) => b,
                Err(err) => {
                    record_error(
                        &mut summary,
                        &rel_path,
                        format!("failed to read `{rel_path}`: {err}"),
                    );
                    continue;
                }
            };
            let source_blake3_hex = to_hex(&blake3_hash(&bytes));

            if let Some(cached) = index.entries.get(&rel_path)
                && cached.source_blake3_hex == source_blake3_hex
                && cached.kind == kind
                && artifacts_exist(&cache_root, &cached.artifact_paths)
            {
                summary.cached_hits += 1;
                summary.warnings += cached.warnings.len();
                summary.diagnostics.extend(cached.warnings.iter().cloned());
                continue;
            }

            let inner_rel = rel_path.strip_prefix("assets/").unwrap_or(&rel_path);
            match compile_single_asset(
                kind,
                &rel_path,
                inner_rel,
                &full_path,
                &bytes,
                &source_blake3_hex,
            ) {
                Ok(output) => {
                    let mut artifact_paths = Vec::with_capacity(output.artifacts.len());
                    for (art_rel, art_bytes) in output.artifacts {
                        write_cached_file(&cache_root, &art_rel, &art_bytes)?;
                        artifact_paths.push(art_rel);
                    }
                    // Clean up any obsolete artifacts from an earlier revision of this asset.
                    if let Some(prev) = index.entries.get(&rel_path) {
                        for old_art in &prev.artifact_paths {
                            if !artifact_paths.contains(old_art) {
                                let _ = std::fs::remove_file(cache_root.join(old_art));
                            }
                        }
                    }

                    summary.rebuilt += 1;
                    summary.warnings += output.warnings.len();
                    summary.diagnostics.extend(output.warnings.iter().cloned());

                    index.entries.insert(
                        rel_path.clone(),
                        AssetCacheEntry {
                            relative_path: rel_path,
                            source_blake3_hex,
                            kind: output.kind,
                            artifact_paths,
                            warnings: output.warnings,
                        },
                    );
                }
                Err(err_msg) => {
                    // Resilience (PROJ-5): emit structured error and preserve last valid cached artifact.
                    record_error(&mut summary, &rel_path, err_msg);
                }
            }
        }

        // Prune index entries whose source files were deleted from `assets/`.
        let removed_keys: Vec<String> = index
            .entries
            .keys()
            .filter(|k| !seen_rel_paths.contains(*k))
            .cloned()
            .collect();
        for key in removed_keys {
            if let Some(removed) = index.entries.remove(&key) {
                for art in removed.artifact_paths {
                    let _ = std::fs::remove_file(cache_root.join(art));
                }
            }
        }

        save_cache_index(&cache_root, &index)?;
        Ok(summary)
    }
}

fn compile_single_asset(
    kind: AssetKind,
    rel_path: &str,
    inner_rel: &str,
    full_path: &Path,
    bytes: &[u8],
    source_blake3_hex: &str,
) -> Result<IngestArtifactOutput, String> {
    match kind {
        AssetKind::Mesh => {
            ingest_glb_or_gltf(rel_path, inner_rel, full_path, bytes, source_blake3_hex)
        }
        AssetKind::Texture => {
            let ext = extension_lower(rel_path);
            if ext == "ktx2" {
                ingest_ktx2(rel_path, inner_rel, bytes)
            } else {
                ingest_raster_image(rel_path, inner_rel, bytes)
            }
        }
        AssetKind::Environment => ingest_hdr(rel_path, inner_rel, bytes, source_blake3_hex),
        AssetKind::Audio => ingest_audio(rel_path, inner_rel, bytes),
        AssetKind::Font => ingest_font(rel_path, inner_rel, bytes),
    }
}

fn record_error(summary: &mut AssetIngestSummary, rel_path: &str, message: String) {
    summary.failed += 1;
    summary.diagnostics.push(WireDiagnostic {
        severity: Severity::Error,
        message,
        file: Some(rel_path.to_string()),
        line: None,
        column: None,
    });
}

fn classify_asset_path(rel_path: &str) -> Option<AssetKind> {
    let ext = extension_lower(rel_path);
    match ext.as_str() {
        "glb" | "gltf" => Some(AssetKind::Mesh),
        "png" | "jpg" | "jpeg" | "ktx2" => Some(AssetKind::Texture),
        "hdr" => Some(AssetKind::Environment),
        "wav" | "mp3" | "ogg" => Some(AssetKind::Audio),
        "ttf" => Some(AssetKind::Font),
        _ => None,
    }
}

pub(crate) fn extension_lower(path: &str) -> String {
    path.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

pub(crate) fn stem_rel_path(inner_rel: &str) -> &str {
    match inner_rel.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => inner_rel,
    }
}

fn collect_asset_files(
    dir: &Path,
    rel_prefix: &str,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", dir.display()))?;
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
        let rel = format!("{rel_prefix}/{name}");
        if meta.is_dir() {
            collect_asset_files(&full, &rel, out)?;
        } else if meta.is_file() {
            out.push((rel, full));
        }
    }
    Ok(())
}

fn artifacts_exist(cache_root: &Path, artifact_paths: &[String]) -> bool {
    !artifact_paths.is_empty() && artifact_paths.iter().all(|p| cache_root.join(p).is_file())
}

fn write_cached_file(cache_root: &Path, rel: &str, bytes: &[u8]) -> Result<(), String> {
    let dest = cache_root.join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}",
        dest.file_name().and_then(|s| s.to_str()).unwrap_or("asset"),
        std::process::id()
    );
    let tmp = dest.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &dest).map_err(|e| format!("renaming {}: {e}", dest.display()))
}

fn load_cache_index(cache_root: &Path) -> AssetCacheIndex {
    let path = cache_root.join(CACHE_INDEX_FILENAME);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return AssetCacheIndex::default();
    };
    let Ok(idx) = serde_json::from_str::<AssetCacheIndex>(&text) else {
        return AssetCacheIndex::default();
    };
    if idx.version == CACHE_INDEX_VERSION {
        idx
    } else {
        AssetCacheIndex::default()
    }
}

fn save_cache_index(cache_root: &Path, index: &AssetCacheIndex) -> Result<(), String> {
    let json = serde_json::to_string_pretty(index)
        .map_err(|e| format!("serializing asset cache index: {e}"))?;
    write_cached_file(cache_root, CACHE_INDEX_FILENAME, json.as_bytes())
}
