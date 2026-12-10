//! Copy-on-Write host `Arena` for interned `SymbolId` strings and `BlobId` payloads (`ECS-7`).

use std::sync::Arc;

use bytemuck::Pod;
use mycelium_schema::{AssetId, BlobId, SymbolId, SymbolResolver, fnv1a_64};
use rustc_hash::FxHashMap;

use crate::page::{PAGE_BYTES, PageData, PagePool, make_page_mut};

const SYMBOL_CHUNK_LEN: usize = 256;
const BLOB_META_CHUNK_LEN: usize = 1024;

#[derive(Clone, Debug, Default)]
struct SymbolChunk {
    data: String,
    spans: Vec<(u32, u32)>,
}

impl SymbolChunk {
    fn get(&self, idx: usize) -> Option<&str> {
        let (start, end) = *self.spans.get(idx)?;
        self.data.get(start as usize..end as usize)
    }

    fn push(&mut self, s: &str) {
        let start = u32::try_from(self.data.len()).expect("symbol chunk byte length exceeded u32");
        self.data.push_str(s);
        let end = u32::try_from(self.data.len()).expect("symbol chunk byte length exceeded u32");
        self.spans.push((start, end));
    }
}

#[derive(Clone, Copy, Debug)]
enum BlobLoc {
    Inline { page: u32, offset: u32, len: u32 },
    Large(u32),
}

#[derive(Clone, Debug, Default)]
struct BlobMetaChunk {
    entries: Vec<BlobLoc>,
}

/// CoW host arena storing append-only `SymbolId` strings and 64 KiB page-backed `BlobId` slices (`ECS-7`).
///
/// Cloning an `Arena` (for `WorldSnapshot` or `World::fork`) only clones `Arc` chunk/page handles
/// in `O(pages + chunks)`.
#[derive(Clone, Debug)]
pub struct Arena {
    pool: PagePool,
    symbol_chunks: Vec<Arc<SymbolChunk>>,
    symbol_index: Arc<FxHashMap<u64, Vec<SymbolId>>>,
    next_symbol: u32,
    blob_pages: Vec<Arc<PageData>>,
    blob_tail_used: usize,
    blob_meta_chunks: Vec<Arc<BlobMetaChunk>>,
    large_blobs: Vec<Arc<[u8]>>,
    next_blob: u64,
}

impl Default for Arena {
    fn default() -> Self {
        Self::new(PagePool::default())
    }
}

impl Arena {
    /// Create a new `Arena` backed by `pool` with `SymbolId::EMPTY` (`0`) pre-bound to `""`.
    #[must_use]
    pub fn new(pool: PagePool) -> Self {
        let mut root_chunk = SymbolChunk::default();
        root_chunk.push("");
        let mut index = FxHashMap::default();
        index.insert(fnv1a_64(b""), vec![SymbolId::EMPTY]);

        Self {
            pool,
            symbol_chunks: vec![Arc::new(root_chunk)],
            symbol_index: Arc::new(index),
            next_symbol: 1,
            blob_pages: Vec::new(),
            blob_tail_used: 0,
            blob_meta_chunks: Vec::new(),
            large_blobs: Vec::new(),
            next_blob: 1,
        }
    }

    /// Intern a UTF-8 string, returning `SymbolId::EMPTY` for `""` and deduplicating existing strings.
    pub fn intern_symbol(&mut self, text: &str) -> SymbolId {
        if text.is_empty() {
            return SymbolId::EMPTY;
        }
        let hash = fnv1a_64(text.as_bytes());
        if let Some(candidates) = self.symbol_index.get(&hash) {
            for &id in candidates {
                if self.resolve_symbol(id) == Some(text) {
                    return id;
                }
            }
        }

        let id = SymbolId(self.next_symbol);
        self.next_symbol = self
            .next_symbol
            .checked_add(1)
            .expect("symbol table capacity exceeded u32::MAX");

        let need_new_chunk = self
            .symbol_chunks
            .last()
            .is_none_or(|c| c.spans.len() >= SYMBOL_CHUNK_LEN);
        if need_new_chunk {
            let mut chunk = SymbolChunk::default();
            chunk.push(text);
            self.symbol_chunks.push(Arc::new(chunk));
        } else if let Some(last) = self.symbol_chunks.last_mut() {
            Arc::make_mut(last).push(text);
        }

        Arc::make_mut(&mut self.symbol_index)
            .entry(hash)
            .or_default()
            .push(id);
        id
    }

    /// Resolve a `SymbolId` to its interned `&str` in `O(1)`.
    #[must_use]
    pub fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        let idx = id.0 as usize;
        let chunk = self.symbol_chunks.get(idx / SYMBOL_CHUNK_LEN)?;
        chunk.get(idx % SYMBOL_CHUNK_LEN)
    }

    /// Number of interned symbols (including `SymbolId::EMPTY`).
    #[must_use]
    pub fn symbol_count(&self) -> usize {
        self.next_symbol as usize
    }

    /// Return the `(SymbolId, &str)` stored at append-only `index` (`0..self.symbol_count()`).
    #[must_use]
    pub fn symbol_at(&self, index: usize) -> Option<(SymbolId, &str)> {
        if index >= self.next_symbol as usize {
            return None;
        }
        let id = SymbolId(index as u32);
        self.resolve_symbol(id).map(|s| (id, s))
    }

    /// Resolve a canonical asset path interned in this arena by its `AssetId` hash.
    #[must_use]
    pub fn resolve_asset_path(&self, id: AssetId) -> Option<&str> {
        if id.is_none() {
            return None;
        }
        let candidates = self.symbol_index.get(&id.0)?;
        for &sym in candidates {
            if let Some(s) = self.resolve_symbol(sym)
                && AssetId::from_path(s) == id
            {
                return Some(s);
            }
        }
        None
    }

    /// Allocate an immutable byte blob in CoW 64 KiB arena pages (or large-blob storage if `> 64 KiB`).
    pub fn alloc_blob(&mut self, bytes: &[u8]) -> BlobId {
        if bytes.is_empty() {
            return BlobId::EMPTY;
        }

        let id = BlobId(self.next_blob);
        self.next_blob = self
            .next_blob
            .checked_add(1)
            .expect("blob ID space exhausted");

        let loc = if bytes.len() > PAGE_BYTES {
            let large_idx =
                u32::try_from(self.large_blobs.len()).expect("large blob count exceeded u32");
            self.large_blobs.push(Arc::from(bytes));
            BlobLoc::Large(large_idx)
        } else {
            let aligned = (self.blob_tail_used + 15) & !15;
            if self.blob_pages.is_empty() || aligned + bytes.len() > PAGE_BYTES {
                let page = self.pool.acquire();
                self.blob_pages.push(page);
                self.blob_tail_used = 0;
            }
            let page_idx = self.blob_pages.len() - 1;
            let offset = (self.blob_tail_used + 15) & !15;
            let page = make_page_mut(&mut self.blob_pages[page_idx], &self.pool);
            page.bytes[offset..offset + bytes.len()].copy_from_slice(bytes);
            self.blob_tail_used = offset + bytes.len();

            BlobLoc::Inline {
                page: u32::try_from(page_idx).expect("blob page index exceeded u32"),
                offset: offset as u32,
                len: bytes.len() as u32,
            }
        };

        let need_new_meta = self
            .blob_meta_chunks
            .last()
            .is_none_or(|c| c.entries.len() >= BLOB_META_CHUNK_LEN);
        if need_new_meta {
            let mut chunk = BlobMetaChunk::default();
            chunk.entries.push(loc);
            self.blob_meta_chunks.push(Arc::new(chunk));
        } else if let Some(last) = self.blob_meta_chunks.last_mut() {
            Arc::make_mut(last).entries.push(loc);
        }

        id
    }

    /// Read a blob by `BlobId` (`BlobId::EMPTY` returns `Some(&[])`).
    #[must_use]
    pub fn read_blob(&self, id: BlobId) -> Option<&[u8]> {
        if id == BlobId::EMPTY {
            return Some(&[]);
        }
        let idx = usize::try_from(id.0 - 1).ok()?;
        let chunk = self.blob_meta_chunks.get(idx / BLOB_META_CHUNK_LEN)?;
        let loc = chunk.entries.get(idx % BLOB_META_CHUNK_LEN)?;
        match *loc {
            BlobLoc::Inline { page, offset, len } => {
                let p = self.blob_pages.get(page as usize)?;
                p.bytes.get(offset as usize..offset as usize + len as usize)
            }
            BlobLoc::Large(lidx) => self.large_blobs.get(lidx as usize).map(|b| &**b),
        }
    }

    /// Store a slice of `Pod` elements in the CoW arena (16-byte aligned inside pages).
    pub fn alloc_typed_slice<T: Pod>(&mut self, slice: &[T]) -> BlobId {
        self.alloc_blob(bytemuck::cast_slice(slice))
    }

    /// Read a `Pod` slice stored in the CoW arena. Returns `None` if missing or misaligned/unsized.
    #[must_use]
    pub fn read_typed_slice<T: Pod>(&self, id: BlobId) -> Option<&[T]> {
        let bytes = self.read_blob(id)?;
        bytemuck::try_cast_slice(bytes).ok()
    }

    /// Number of allocated non-empty blobs.
    #[must_use]
    pub fn blob_count(&self) -> u64 {
        self.next_blob - 1
    }

    /// Number of 64 KiB CoW pages currently used for inline blob storage.
    #[must_use]
    pub fn blob_page_count(&self) -> usize {
        self.blob_pages.len()
    }
}

impl SymbolResolver for Arena {
    fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        self.resolve_symbol(id)
    }

    fn intern_symbol(&mut self, text: &str) -> SymbolId {
        self.intern_symbol(text)
    }

    fn resolve_asset_path(&self, id: AssetId) -> Option<&str> {
        self.resolve_asset_path(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_interning_deduplicates_and_cows_cleanly() {
        let mut a = Arena::default();
        assert_eq!(a.resolve_symbol(SymbolId::EMPTY), Some(""));
        assert_eq!(a.intern_symbol(""), SymbolId::EMPTY);

        let s1 = a.intern_symbol("player_spawn");
        let s2 = a.intern_symbol("player_spawn");
        let s3 = a.intern_symbol("enemy_goblin");
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
        assert_eq!(a.resolve_symbol(s1), Some("player_spawn"));
        assert_eq!(a.resolve_symbol(s3), Some("enemy_goblin"));

        let mut b = a.clone();
        let s4 = b.intern_symbol("fork_only");
        assert_eq!(b.resolve_symbol(s4), Some("fork_only"));
        assert_eq!(a.resolve_symbol(s4), None);
        assert_eq!(a.resolve_symbol(s1), Some("player_spawn"));
    }

    #[test]
    fn blob_storage_handles_empty_inline_cow_and_large() {
        let mut a = Arena::default();
        assert_eq!(a.read_blob(BlobId::EMPTY), Some(&[][..]));
        assert_eq!(a.alloc_blob(&[]), BlobId::EMPTY);

        let b1 = a.alloc_blob(b"hello mycelium");
        let mut b = a.clone();
        let b2 = b.alloc_blob(b"forked payload");

        assert_eq!(a.read_blob(b1), Some(&b"hello mycelium"[..]));
        assert_eq!(a.read_blob(b2), None);
        assert_eq!(b.read_blob(b1), Some(&b"hello mycelium"[..]));
        assert_eq!(b.read_blob(b2), Some(&b"forked payload"[..]));

        let big = vec![0x5Au8; PAGE_BYTES + 123];
        let b3 = b.alloc_blob(&big);
        assert_eq!(b.read_blob(b3), Some(big.as_slice()));
    }
}
