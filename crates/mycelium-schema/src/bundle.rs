//! Zero-copy 64-byte-aligned `game.bundle` (`MYCEBNDL`) archive reader (`PROJ-6`).
//!
//! Shared across `mycelium-world`, `mycelium-render` (`AssetSource`), `mycelium-engine`,
//! and `mycelium-dev`, backed by `Arc<[u8]>` so subsystems share one zero-copy buffer.

use std::collections::BTreeMap;
use std::sync::Arc;

pub const BUNDLE_MAGIC: &[u8; 8] = b"MYCEBNDL";
pub const BUNDLE_VERSION: u32 = 1;
pub const BUNDLE_ALIGNMENT: u64 = 64;
pub const BUNDLE_FILENAME: &str = "game.bundle";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleEntry {
    pub path: String,
    pub offset: u64,
    pub len: u64,
    pub blake3: [u8; 32],
}

/// Zero-copy shared reader over a `game.bundle` `Arc<[u8]>` archive (`PROJ-6`).
#[derive(Clone, Debug)]
pub struct BundleReader {
    bytes: Arc<[u8]>,
    entries: Arc<[BundleEntry]>,
    index: Arc<BTreeMap<String, usize>>,
}

impl BundleReader {
    /// Clone the underlying shared `Arc<[u8]>` archive buffer with zero copies.
    #[must_use]
    pub fn raw_bytes_arc(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }

    /// Parse and validate a `game.bundle` `Vec<u8>` without copying entry payloads.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        Self::from_arc(Arc::from(bytes))
    }

    /// Parse and validate a `game.bundle` byte slice by copying into a shared `Arc<[u8]>`.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, String> {
        Self::from_arc(Arc::from(bytes))
    }

    /// Parse and validate a shared `Arc<[u8]>` `game.bundle` buffer with zero payload copies.
    pub fn from_arc(bytes: Arc<[u8]>) -> Result<Self, String> {
        if bytes.len() < 16 {
            return Err("bundle truncated: smaller than 16-byte header".to_string());
        }
        if &bytes[0..8] != BUNDLE_MAGIC {
            return Err("invalid bundle magic (expected MYCEBNDL)".to_string());
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if version != BUNDLE_VERSION {
            return Err(format!("unsupported bundle version {version}"));
        }
        let count = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;

        let mut pos = 16usize;
        let mut entries = Vec::with_capacity(count);
        let mut index = BTreeMap::new();

        for idx in 0..count {
            if pos + 4 > bytes.len() {
                return Err("bundle truncated inside entry path length".to_string());
            }
            let path_len =
                u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                    as usize;
            pos += 4;
            let meta_end = pos
                .checked_add(path_len)
                .and_then(|v| v.checked_add(8 + 8 + 32))
                .ok_or_else(|| "bundle entry overflow".to_string())?;
            if meta_end > bytes.len() {
                return Err("bundle truncated inside entry table".to_string());
            }
            let path = std::str::from_utf8(&bytes[pos..pos + path_len])
                .map_err(|e| format!("invalid UTF-8 in bundle entry path: {e}"))?
                .to_string();
            pos += path_len;

            let offset = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
            pos += 8;
            let len = u64::from_le_bytes(bytes[pos..pos + 8].try_into().unwrap());
            pos += 8;
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&bytes[pos..pos + 32]);
            pos += 32;

            if offset % BUNDLE_ALIGNMENT != 0 {
                return Err(format!(
                    "bundle entry `{path}` offset {offset} is not 64-byte aligned"
                ));
            }
            let end = offset
                .checked_add(len)
                .ok_or_else(|| format!("bundle entry `{path}` size overflow"))?;
            if end > bytes.len() as u64 {
                return Err(format!("bundle entry `{path}` extends past end of buffer"));
            }
            if index.insert(path.clone(), idx).is_some() {
                return Err(format!("duplicate bundle entry `{path}`"));
            }
            entries.push(BundleEntry {
                path,
                offset,
                len,
                blake3: hash,
            });
        }

        let table_end = pos as u64;
        for entry in &entries {
            if entry.offset < table_end {
                return Err(format!(
                    "bundle entry `{}` overlaps entry table",
                    entry.path
                ));
            }
        }

        Ok(Self {
            bytes,
            entries: Arc::from(entries),
            index: Arc::new(index),
        })
    }

    #[must_use]
    pub fn entries(&self) -> &[BundleEntry] {
        &self.entries
    }

    /// Borrow the underlying shared `Arc<[u8]>` archive buffer.
    #[must_use]
    pub fn as_arc(&self) -> &Arc<[u8]> {
        &self.bytes
    }

    /// Zero-copy slice lookup by relative archive path (e.g. `"world/regions/start.region.ron"`).
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&[u8]> {
        let idx = *self.index.get(path)?;
        let entry = &self.entries[idx];
        let start = entry.offset as usize;
        let end = start + entry.len as usize;
        Some(&self.bytes[start..end])
    }

    /// UTF-8 string lookup by relative archive path.
    pub fn get_str(&self, path: &str) -> Result<Option<&str>, String> {
        let Some(slice) = self.get(path) else {
            return Ok(None);
        };
        std::str::from_utf8(slice)
            .map(Some)
            .map_err(|e| format!("bundle entry `{path}` is not valid UTF-8: {e}"))
    }

    /// Verify every entry's payload matches its recorded BLAKE3 digest.
    pub fn verify_hashes(&self) -> Result<(), String> {
        for entry in self.entries.iter() {
            let data = self
                .get(&entry.path)
                .ok_or_else(|| format!("missing entry `{}`", entry.path))?;
            if blake3::hash(data).as_bytes() != &entry.blake3 {
                return Err(format!("BLAKE3 mismatch for bundle entry `{}`", entry.path));
            }
        }
        Ok(())
    }
}
