//! 64 KiB Copy-on-Write (`Arc<PageData>`) page storage and pooled freelist (`ECS-6`, `ARCH-4`).

use std::fmt;
use std::sync::{Arc, Mutex};

/// Fixed byte size of every archetype and arena CoW page (`64 KiB`).
pub const PAGE_BYTES: usize = 65_536;

/// Default maximum number of recycled 64 KiB pages retained by a `PagePool`.
pub const DEFAULT_MAX_POOLED_PAGES: usize = 1024;

/// 64-byte aligned 64 KiB backing page shared via `Arc<PageData>` (`ECS-6`).
#[derive(Clone, Copy)]
#[repr(C, align(64))]
pub struct PageData {
    pub bytes: [u8; PAGE_BYTES],
}

impl PageData {
    /// Allocate a zero-filled `Box<PageData>`.
    #[must_use]
    pub fn new_boxed() -> Box<Self> {
        Box::new(Self::default())
    }

    /// Allocate a zero-filled `Arc<PageData>`.
    #[must_use]
    pub fn new_arc() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

impl Default for PageData {
    fn default() -> Self {
        Self {
            bytes: [0u8; PAGE_BYTES],
        }
    }
}

impl fmt::Debug for PageData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PageData({PAGE_BYTES} bytes)")
    }
}

/// Thread-safe freelist pooling recycled 64 KiB `Arc<PageData>` allocations (`ECS-6`, `ARCH-4`).
///
/// Cloning a `PagePool` shares the same underlying pool across snapshots and CoW world forks.
#[derive(Clone, Debug)]
pub struct PagePool {
    inner: Arc<Mutex<PoolState>>,
}

#[derive(Debug)]
struct PoolState {
    free_pages: Vec<Arc<PageData>>,
    max_cached: usize,
    allocations: u64,
    reuses: u64,
}

impl Default for PagePool {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_POOLED_PAGES)
    }
}

impl PagePool {
    /// Create a new pool retaining up to `max_cached` freed 64 KiB pages.
    #[must_use]
    pub fn new(max_cached: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolState {
                free_pages: Vec::new(),
                max_cached,
                allocations: 0,
                reuses: 0,
            })),
        }
    }

    /// Pre-allocate `count` zeroed 64 KiB pages into the pool for allocation-free steady-state bursts.
    pub fn prewarm(&self, count: usize) {
        let mut guard = self.inner.lock().expect("page pool mutex poisoned");
        let target = count.min(guard.max_cached);
        while guard.free_pages.len() < target {
            guard.free_pages.push(PageData::new_arc());
            guard.allocations += 1;
        }
    }

    /// Acquire a uniquely owned zero-filled `Arc<PageData>` (`strong_count == 1`), reusing a pooled
    /// page if available.
    #[must_use]
    pub fn acquire(&self) -> Arc<PageData> {
        let popped = {
            let mut guard = self.inner.lock().expect("page pool mutex poisoned");
            if let Some(mut page) = guard.free_pages.pop() {
                if let Some(data) = Arc::get_mut(&mut page) {
                    data.bytes.fill(0);
                    guard.reuses += 1;
                    Some(page)
                } else {
                    None
                }
            } else {
                guard.allocations += 1;
                None
            }
        };
        popped.unwrap_or_else(PageData::new_arc)
    }

    /// Acquire a uniquely owned `Arc<PageData>` whose contents will be immediately overwritten,
    /// skipping redundant zeroing when reusing from the pool.
    #[must_use]
    pub fn acquire_unzeroed_for_copy(&self) -> Arc<PageData> {
        let popped = {
            let mut guard = self.inner.lock().expect("page pool mutex poisoned");
            if let Some(mut page) = guard.free_pages.pop() {
                if Arc::get_mut(&mut page).is_some() {
                    guard.reuses += 1;
                    Some(page)
                } else {
                    None
                }
            } else {
                guard.allocations += 1;
                None
            }
        };
        popped.unwrap_or_else(PageData::new_arc)
    }

    /// Return a page to the pool if this handle is its sole owner (`strong_count == 1`).
    pub fn release(&self, mut page: Arc<PageData>) {
        if Arc::get_mut(&mut page).is_none() {
            return;
        }
        let mut guard = self.inner.lock().expect("page pool mutex poisoned");
        if guard.free_pages.len() < guard.max_cached {
            guard.free_pages.push(page);
        }
    }

    /// Number of pages currently cached in the freelist.
    #[must_use]
    pub fn pooled_count(&self) -> usize {
        self.inner
            .lock()
            .expect("page pool mutex poisoned")
            .free_pages
            .len()
    }

    /// Cumulative heap page allocations and pool reuse hits.
    #[must_use]
    pub fn stats(&self) -> (u64, u64) {
        let guard = self.inner.lock().expect("page pool mutex poisoned");
        (guard.allocations, guard.reuses)
    }
}

/// Obtain unique mutable access to a CoW `Arc<PageData>`.
///
/// - If `Arc::strong_count(page) == 1`: mutates in-place with **zero allocation and zero copy**.
/// - If `Arc::strong_count(page) > 1`: detaches by acquiring a pooled 64 KiB page and copying bytes.
#[inline]
pub fn make_page_mut<'a>(page: &'a mut Arc<PageData>, pool: &PagePool) -> &'a mut PageData {
    if Arc::strong_count(page) > 1 {
        let mut fresh = pool.acquire_unzeroed_for_copy();
        {
            let dst = Arc::get_mut(&mut fresh).expect("fresh pooled page must be unique");
            dst.bytes.copy_from_slice(&page.bytes);
        }
        *page = fresh;
    }
    Arc::get_mut(page).expect("detached page must be unique")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cow_detach_mutates_in_place_when_unique_and_copies_when_shared() {
        let pool = PagePool::new(8);
        let mut p1 = pool.acquire();
        assert_eq!(Arc::strong_count(&p1), 1);

        // Unique page: mutates in place without touching pool.
        make_page_mut(&mut p1, &pool).bytes[0] = 42;
        assert_eq!(pool.stats(), (1, 0));

        // Shared page: detaches onto a new page while keeping original intact.
        let p2 = Arc::clone(&p1);
        assert_eq!(Arc::strong_count(&p1), 2);
        make_page_mut(&mut p1, &pool).bytes[0] = 99;
        assert_eq!(p1.bytes[0], 99);
        assert_eq!(p2.bytes[0], 42);
        assert_eq!(Arc::strong_count(&p1), 1);
        assert_eq!(Arc::strong_count(&p2), 1);

        // Releasing p2 allows subsequent detach to reuse without new allocation.
        pool.release(p2);
        assert_eq!(pool.pooled_count(), 1);
        let p3 = Arc::clone(&p1);
        make_page_mut(&mut p1, &pool).bytes[1] = 7;
        assert_eq!(p3.bytes[1], 0);
        assert_eq!(p1.bytes[1], 7);
        assert_eq!(pool.stats(), (2, 1));
    }
}
