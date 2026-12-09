//! Columnar 64 KiB CoW archetype tables and authored-baseline tracking (`ECS-6`, `ARCH-4`, `HOT-3`).

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use mycelium_schema::{ComponentId, EntityId, SchemaDescriptor};

use crate::page::{PAGE_BYTES, PageData, PagePool, make_page_mut};

/// Maximum query column count handled completely on the stack with zero heap allocations.
pub const STACK_QUERY_COLS: usize = 16;

/// 64-byte aligned cache-line unit used for ultra-large component overflow pages (`capacity == 1`).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C, align(64))]
pub struct CacheLine(pub [u8; 64]);

/// Per-column byte offset and size inside an [`ArchetypePage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnLayout {
    pub component: ComponentId,
    pub offset: usize,
    pub size: usize,
    pub align: usize,
}

/// Deterministic SoA column layout inside a 64 KiB page (or overflow buffer for oversized rows).
#[derive(Clone, Debug)]
pub struct ArchetypeLayout {
    pub signature: Vec<ComponentId>,
    pub columns: Vec<ColumnLayout>,
    pub capacity: usize,
    pub overflow_bytes: Option<usize>,
    /// Column indices ordered by `SchemaDescriptor::slug_hash` ascending for canonical `state_digest`.
    pub digest_col_order: Vec<usize>,
}

impl ArchetypeLayout {
    /// Compute deterministic SoA offsets for sorted `signature` and matching `schemas`.
    #[must_use]
    pub fn compute(signature: &[ComponentId], schemas: &[&SchemaDescriptor]) -> Self {
        debug_assert_eq!(signature.len(), schemas.len());
        debug_assert!(signature.windows(2).all(|w| w[0] < w[1]));

        let mut digest_pairs: Vec<(u64, usize)> = schemas
            .iter()
            .enumerate()
            .map(|(i, s)| (s.slug_hash, i))
            .collect();
        digest_pairs.sort_unstable();
        let digest_col_order = digest_pairs.into_iter().map(|(_, i)| i).collect();

        if signature.is_empty() {
            return Self {
                signature: Vec::new(),
                columns: Vec::new(),
                capacity: (PAGE_BYTES / 8).min(4096),
                overflow_bytes: None,
                digest_col_order,
            };
        }

        let raw_row_bytes: usize = 8 + schemas.iter().map(|s| s.size).sum::<usize>();
        let max_cap = (PAGE_BYTES / raw_row_bytes.max(8)).clamp(1, 4096);

        // Prefer 64-byte alignment for SIMD `for_each_pod_slice_mut` whenever at least 1 row fits.
        if let Some((cap, cols)) = find_max_fit(signature, schemas, max_cap, 64) {
            return Self {
                signature: signature.to_vec(),
                columns: cols,
                capacity: cap,
                overflow_bytes: None,
                digest_col_order,
            };
        }

        // Fall back to `schema.align.max(8)` within 64 KiB.
        if let Some((cap, cols)) = find_max_fit(signature, schemas, max_cap, 8) {
            return Self {
                signature: signature.to_vec(),
                columns: cols,
                capacity: cap,
                overflow_bytes: None,
                digest_col_order,
            };
        }

        // Single ultra-large component row (`capacity == 1`) backed by 64-byte aligned overflow buffer.
        let (cols, total) = try_fit(signature, schemas, 1, 64, None).expect("unbounded fit");
        Self {
            signature: signature.to_vec(),
            columns: cols,
            capacity: 1,
            overflow_bytes: Some(total),
            digest_col_order,
        }
    }

    #[inline]
    #[must_use]
    pub fn column_index(&self, comp: ComponentId) -> Option<usize> {
        self.signature.binary_search(&comp).ok()
    }

    #[inline]
    #[must_use]
    pub fn matches(&self, required: &[ComponentId], without: &[ComponentId]) -> bool {
        for &w in without {
            if self.column_index(w).is_some() {
                return false;
            }
        }
        for &r in required {
            if self.column_index(r).is_none() {
                return false;
            }
        }
        true
    }
}

#[inline]
const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

fn try_fit(
    signature: &[ComponentId],
    schemas: &[&SchemaDescriptor],
    cap: usize,
    min_align: usize,
    limit: Option<usize>,
) -> Option<(Vec<ColumnLayout>, usize)> {
    let mut offset = cap * 8; // EntityId u64 column at offset 0..8*cap
    let mut cols = Vec::with_capacity(signature.len());
    for (&comp, &schema) in signature.iter().zip(schemas.iter()) {
        let align = schema.align.max(min_align).max(8);
        offset = align_up(offset, align);
        cols.push(ColumnLayout {
            component: comp,
            offset,
            size: schema.size,
            align,
        });
        offset = offset.checked_add(schema.size.checked_mul(cap)?)?;
    }
    if let Some(max_bytes) = limit
        && offset > max_bytes
    {
        return None;
    }
    Some((cols, offset))
}

fn find_max_fit(
    signature: &[ComponentId],
    schemas: &[&SchemaDescriptor],
    max_cap: usize,
    min_align: usize,
) -> Option<(usize, Vec<ColumnLayout>)> {
    let mut lo = 1usize;
    let mut hi = max_cap;
    let mut best: Option<(usize, Vec<ColumnLayout>)> = None;
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        if let Some((cols, _)) = try_fit(signature, schemas, mid, min_align, Some(PAGE_BYTES)) {
            best = Some((mid, cols));
            lo = mid + 1;
        } else {
            if mid == 1 {
                break;
            }
            hi = mid - 1;
        }
    }
    best
}

/// Per-column dirty-tick stamp stored inline for up to 16 columns (zero allocation on copy/snapshot).
#[derive(Clone, Debug)]
pub struct DirtyTicks {
    inline: [u64; STACK_QUERY_COLS],
    extra: Option<Arc<Vec<u64>>>,
}

impl DirtyTicks {
    fn new(num_cols: usize, tick: u64) -> Self {
        let inline = [tick; STACK_QUERY_COLS];
        let extra = if num_cols > STACK_QUERY_COLS {
            Some(Arc::new(vec![tick; num_cols - STACK_QUERY_COLS]))
        } else {
            None
        };
        Self { inline, extra }
    }

    #[inline]
    #[must_use]
    pub fn get(&self, col: usize) -> u64 {
        if col < STACK_QUERY_COLS {
            self.inline[col]
        } else {
            self.extra
                .as_ref()
                .and_then(|v| v.get(col - STACK_QUERY_COLS).copied())
                .unwrap_or(0)
        }
    }

    #[inline]
    pub fn set(&mut self, col: usize, tick: u64) {
        if col < STACK_QUERY_COLS {
            self.inline[col] = tick;
        } else if let Some(extra) = self.extra.as_mut() {
            let idx = col - STACK_QUERY_COLS;
            if extra.get(idx).copied() != Some(tick) {
                Arc::make_mut(extra)[idx] = tick;
            }
        }
    }

    pub fn set_all(&mut self, num_cols: usize, tick: u64) {
        for c in 0..num_cols.min(STACK_QUERY_COLS) {
            self.inline[c] = tick;
        }
        if let Some(extra) = self.extra.as_mut() {
            Arc::make_mut(extra).fill(tick);
        }
    }
}

/// Backing 64-byte aligned CoW byte storage for an [`ArchetypePage`].
#[derive(Clone, Debug)]
pub enum PageBacking {
    Standard(Arc<PageData>),
    Overflow(Arc<Vec<CacheLine>>),
}

/// One 64 KiB CoW SoA page inside an [`Archetype`].
#[derive(Clone, Debug)]
pub struct ArchetypePage {
    pub len: usize,
    pub data: PageBacking,
    pub entities: Arc<Vec<EntityId>>,
    pub dirty_ticks: DirtyTicks,
}

impl ArchetypePage {
    fn new(layout: &ArchetypeLayout, pool: &PagePool, tick: u64) -> Self {
        let data = match layout.overflow_bytes {
            None => PageBacking::Standard(pool.acquire()),
            Some(bytes) => {
                let lines = bytes.div_ceil(64).max(1);
                PageBacking::Overflow(Arc::new(vec![CacheLine([0u8; 64]); lines]))
            }
        };
        Self {
            len: 0,
            data,
            entities: Arc::new(Vec::with_capacity(layout.capacity)),
            dirty_ticks: DirtyTicks::new(layout.columns.len(), tick),
        }
    }

    #[inline]
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.data {
            PageBacking::Standard(arc) => &arc.bytes,
            PageBacking::Overflow(arc) => bytemuck::cast_slice(arc.as_slice()),
        }
    }

    #[inline]
    pub fn as_bytes_mut(&mut self, pool: &PagePool) -> &mut [u8] {
        match &mut self.data {
            PageBacking::Standard(arc) => &mut make_page_mut(arc, pool).bytes,
            PageBacking::Overflow(arc) => {
                bytemuck::cast_slice_mut(Arc::make_mut(arc).as_mut_slice())
            }
        }
    }

    /// Read raw bytes of component column `col_idx` at `row`.
    #[inline]
    #[must_use]
    pub fn read_cell(&self, layout: &ArchetypeLayout, col_idx: usize, row: usize) -> &[u8] {
        let col = &layout.columns[col_idx];
        let start = col.offset + row * col.size;
        &self.as_bytes()[start..start + col.size]
    }

    /// Write raw bytes of component column `col_idx` at `row`.
    #[inline]
    pub fn write_cell(
        &mut self,
        layout: &ArchetypeLayout,
        col_idx: usize,
        row: usize,
        src: &[u8],
        pool: &PagePool,
        tick: u64,
    ) {
        let col = &layout.columns[col_idx];
        debug_assert_eq!(src.len(), col.size);
        let start = col.offset + row * col.size;
        let bytes = self.as_bytes_mut(pool);
        bytes[start..start + col.size].copy_from_slice(src);
        self.dirty_ticks.set(col_idx, tick);
    }

    fn push_entity(&mut self, entity: EntityId, pool: &PagePool) -> usize {
        let row = self.len;
        Arc::make_mut(&mut self.entities).push(entity);
        let bytes = self.as_bytes_mut(pool);
        bytes[row * 8..(row + 1) * 8].copy_from_slice(&entity.raw().to_le_bytes());
        self.len += 1;
        row
    }

    /// Swap-remove `row`, returning `Some(moved_entity)` if the last row was relocated into `row`.
    fn swap_remove_row(
        &mut self,
        row: usize,
        layout: &ArchetypeLayout,
        pool: &PagePool,
        tick: u64,
    ) -> Option<EntityId> {
        debug_assert!(row < self.len);
        let last = self.len - 1;
        let moved = if row != last {
            let moved_entity = self.entities[last];
            {
                let bytes = self.as_bytes_mut(pool);
                bytes.copy_within(last * 8..(last + 1) * 8, row * 8);
                for col in &layout.columns {
                    if col.size > 0 {
                        let src_start = col.offset + last * col.size;
                        let dst_start = col.offset + row * col.size;
                        bytes.copy_within(src_start..src_start + col.size, dst_start);
                    }
                }
            }
            Arc::make_mut(&mut self.entities).swap_remove(row);
            self.dirty_ticks.set_all(layout.columns.len(), tick);
            Some(moved_entity)
        } else {
            Arc::make_mut(&mut self.entities).pop();
            None
        };
        self.len -= 1;
        moved
    }

    /// Split page bytes safely into `&mut [u8]` for `write_col` and `&[u8]` slices for `read_cols`.
    pub(crate) fn split_write_and_read<'a>(
        &'a mut self,
        layout: &ArchetypeLayout,
        write_col: usize,
        read_cols: &[usize],
        pool: &PagePool,
        tick: u64,
        out_read: &mut [&'a [u8]],
    ) -> &'a mut [u8] {
        let len = self.len;
        let w_col = &layout.columns[write_col];
        let w_start = w_col.offset;
        let w_cap_end = w_start + w_col.size * layout.capacity;
        let w_active_len = w_col.size * len;
        self.dirty_ticks.set(write_col, tick);

        let bytes = self.as_bytes_mut(pool);
        let (before_and_write, after) = bytes.split_at_mut(w_cap_end);
        let (before, write_full) = before_and_write.split_at_mut(w_start);
        for (dst, &r_idx) in out_read.iter_mut().zip(read_cols.iter()) {
            let r_col = &layout.columns[r_idx];
            let r_len = r_col.size * len;
            if r_idx < write_col {
                *dst = &before[r_col.offset..r_col.offset + r_len];
            } else {
                let rel = r_col.offset - w_cap_end;
                *dst = &after[rel..rel + r_len];
            }
        }
        &mut write_full[..w_active_len]
    }
}

/// Columnar archetype table storing entities with the exact same sorted component signature.
#[derive(Clone, Debug)]
pub struct Archetype {
    pub id: u32,
    pub layout: Arc<ArchetypeLayout>,
    pub pages: Vec<ArchetypePage>,
}

impl Archetype {
    #[must_use]
    pub fn new(id: u32, layout: ArchetypeLayout) -> Self {
        Self {
            id,
            layout: Arc::new(layout),
            pages: Vec::new(),
        }
    }

    /// Total number of live rows across all pages.
    #[must_use]
    pub fn entity_count(&self) -> usize {
        self.pages.iter().map(|p| p.len).sum()
    }

    /// Allocate a new uninitialized row slot in the last non-full page (or a new page), returning `(page_idx, row_idx)`.
    pub fn allocate_row(&mut self, entity: EntityId, pool: &PagePool, tick: u64) -> (u16, u16) {
        let cap = self.layout.capacity;
        let page_idx = if let Some(idx) = self.pages.iter().position(|p| p.len < cap) {
            idx
        } else {
            self.pages
                .push(ArchetypePage::new(&self.layout, pool, tick));
            self.pages.len() - 1
        };
        let row = self.pages[page_idx].push_entity(entity, pool);
        (
            u16::try_from(page_idx).expect("archetype page count exceeded u16"),
            u16::try_from(row).expect("page row index exceeded u16"),
        )
    }

    /// Swap-remove `(page_idx, row_idx)` and return `Some(moved_entity)` if another entity shifted into that slot.
    pub fn swap_remove_row(
        &mut self,
        page_idx: u16,
        row_idx: u16,
        pool: &PagePool,
        tick: u64,
    ) -> Option<EntityId> {
        let p_idx = page_idx as usize;
        let moved = self.pages[p_idx].swap_remove_row(row_idx as usize, &self.layout, pool, tick);
        if self.pages[p_idx].len == 0
            && p_idx + 1 == self.pages.len()
            && let Some(empty_page) = self.pages.pop()
            && let PageBacking::Standard(arc) = empty_page.data
        {
            pool.release(arc);
        }
        moved
    }

    /// Release all uniquely owned `PageData` pages back into `pool` when dropping an archetype.
    pub fn release_pages(&mut self, pool: &PagePool) {
        for page in self.pages.drain(..) {
            if let PageBacking::Standard(arc) = page.data {
                pool.release(arc);
            }
        }
    }
}
