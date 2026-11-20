//! The packed form of a game's content: one file that native, server and
//! browser builds all read in place of the content directory.
//!
//! Layout, all integers little endian: the magic `MYCB1`, a `u32` file
//! count, then for each file a `u32` path length, the UTF-8 path, a `u64`
//! data length and the data. Paths are sorted, so the same content always
//! packs to the same bytes.

use crate::{ContentSource, MemorySource};

/// The hash of the content a bundle ships: every file of `source` but its
/// game tests, by path and bytes, in path order. A content directory and
/// the bundle packed from it hash the same, so a client and a server can
/// tell whether they run the same game.
pub fn content_hash(source: &dyn ContentSource) -> Result<[u8; 32], String> {
    let mut paths = source.list()?;
    paths.retain(|path| crate::testing::test_name(path).is_none());
    paths.sort();
    let mut hasher = blake3::Hasher::new();
    for path in paths {
        let data = source.read(&path)?;
        // Lengths first, so no two sets of files run together the same.
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(data.len() as u64).to_le_bytes());
        hasher.update(&data);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// The bundle's file name beside an exported executable or web page.
pub const BUNDLE_FILE: &str = "game.bundle";

const MAGIC: &[u8] = b"MYCB1";

/// Pack every file of `source`.
pub fn pack_bundle(source: &dyn ContentSource) -> Result<Vec<u8>, String> {
    let mut paths = source.list()?;
    paths.sort();
    let count = u32::try_from(paths.len()).map_err(|_| "too many files to bundle".to_string())?;
    let mut out = MAGIC.to_vec();
    out.extend(count.to_le_bytes());
    for path in paths {
        let data = source.read(&path)?;
        let path_len =
            u32::try_from(path.len()).map_err(|_| format!("path too long to bundle: {path}"))?;
        out.extend(path_len.to_le_bytes());
        out.extend(path.as_bytes());
        out.extend((data.len() as u64).to_le_bytes());
        out.extend(data);
    }
    Ok(out)
}

/// Read a bundle back into content. Bytes that are not a whole bundle are
/// refused with a reason.
pub fn unpack_bundle(bytes: &[u8]) -> Result<MemorySource, String> {
    let mut rest = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| "not a game bundle".to_string())?;
    let mut take = |len: usize| -> Result<&[u8], String> {
        if len > rest.len() {
            return Err("the game bundle is cut short".to_string());
        }
        let (head, tail) = rest.split_at(len);
        rest = tail;
        Ok(head)
    };
    let count = u32::from_le_bytes(take(4)?.try_into().expect("four bytes"));
    let mut source = MemorySource::new();
    for _ in 0..count {
        let path_len = u32::from_le_bytes(take(4)?.try_into().expect("four bytes")) as usize;
        let path = std::str::from_utf8(take(path_len)?)
            .map_err(|_| "a path in the game bundle is not text".to_string())?
            .to_string();
        let data_len = u64::from_le_bytes(take(8)?.try_into().expect("eight bytes"));
        let data_len =
            usize::try_from(data_len).map_err(|_| "the game bundle is cut short".to_string())?;
        source = source.with(&path, take(data_len)?.to_vec());
    }
    Ok(source)
}
