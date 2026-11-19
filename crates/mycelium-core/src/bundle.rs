//! The packed form of a game's content: one file that native, server and
//! browser builds all read in place of the content directory.
//!
//! Layout, all integers little endian: the magic `MYCB1`, a `u32` file
//! count, then for each file a `u32` path length, the UTF-8 path, a `u64`
//! data length and the data. Paths are sorted, so the same content always
//! packs to the same bytes.

use crate::{ContentSource, MemorySource};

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
