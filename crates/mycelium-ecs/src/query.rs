//! Archetype table storage, zero-allocation page query iteration, and authored-baseline tracking (`ECS-6`, `ARCH-4`, `HOT-3`).

use std::collections::BTreeMap;
use std::sync::Arc;

use mycelium_schema::{ComponentId, EntityId, SchemaDescriptor};
use rustc_hash::FxHashMap;

use crate::archetype::{Archetype, ArchetypeLayout, STACK_QUERY_COLS};
use crate::page::PagePool;

type BaselineMap = BTreeMap<(EntityId, ComponentId), Arc<[u8]>>;
type ReadPageVisitor<'a> = &'a mut dyn FnMut(&[EntityId], &[&[u8]]);
type WritePageVisitor<'a> = &'a mut dyn FnMut(&[EntityId], &mut [u8], &[&[u8]]);

/// Optional per-entity authored-baseline component bytes used for 3-way schema migration (`D-8`, `HOT-3`).
#[derive(Clone, Debug, Default)]
pub struct AuthoredBaselineStore {
    entries: Arc<BaselineMap>,
}

impl AuthoredBaselineStore {
    pub fn set(&mut self, entity: EntityId, comp: ComponentId, bytes: &[u8]) {
        Arc::make_mut(&mut self.entries).insert((entity, comp), Arc::from(bytes));
    }

    #[must_use]
    pub fn get(&self, entity: EntityId, comp: ComponentId) -> Option<&[u8]> {
        self.entries.get(&(entity, comp)).map(|b| &**b)
    }

    pub fn remove_component(&mut self, entity: EntityId, comp: ComponentId) {
        if self.entries.contains_key(&(entity, comp)) {
            Arc::make_mut(&mut self.entries).remove(&(entity, comp));
        }
    }

    pub fn remove_entity(&mut self, entity: EntityId) {
        if self.entries.is_empty() {
            return;
        }
        let start = (entity, ComponentId(0));
        let end = (entity, ComponentId(u16::MAX));
        if self.entries.range(start..=end).next().is_none() {
            return;
        }
        let map = Arc::make_mut(&mut self.entries);
        let keys: Vec<(EntityId, ComponentId)> = map.range(start..=end).map(|(k, _)| *k).collect();
        for k in keys {
            map.remove(&k);
        }
    }

    pub fn remove_all_for_component(&mut self, comp: ComponentId) {
        if self.entries.is_empty() {
            return;
        }
        if !self.entries.keys().any(|&(_, c)| c == comp) {
            return;
        }
        let map = Arc::make_mut(&mut self.entries);
        map.retain(|&(_, c), _| c != comp);
    }
}

/// Container managing all [`Archetype`] tables and zero-allocation page queries (`ECS-6`, `ARCH-4`).
#[derive(Clone, Debug)]
pub struct ArchetypeStorage {
    pub archetypes: Vec<Archetype>,
    signature_index: Arc<FxHashMap<Vec<ComponentId>, u32>>,
}

impl Default for ArchetypeStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchetypeStorage {
    #[must_use]
    pub fn new() -> Self {
        let empty_layout = ArchetypeLayout::compute(&[], &[]);
        let empty_arch = Archetype::new(0, empty_layout);
        let mut map = FxHashMap::default();
        map.insert(Vec::new(), 0);
        Self {
            archetypes: vec![empty_arch],
            signature_index: Arc::new(map),
        }
    }

    #[must_use]
    pub fn find_archetype(&self, sorted_sig: &[ComponentId]) -> Option<u32> {
        self.signature_index.get(sorted_sig).copied()
    }

    pub fn get_or_create_archetype<'s>(
        &mut self,
        sorted_sig: &[ComponentId],
        resolve_schema: impl Fn(ComponentId) -> &'s SchemaDescriptor,
    ) -> u32 {
        if let Some(&id) = self.signature_index.get(sorted_sig) {
            return id;
        }
        let id = u32::try_from(self.archetypes.len()).expect("archetype count exceeded u32");
        let schemas: Vec<&SchemaDescriptor> =
            sorted_sig.iter().map(|&c| resolve_schema(c)).collect();
        let layout = ArchetypeLayout::compute(sorted_sig, &schemas);
        self.archetypes.push(Archetype::new(id, layout));
        Arc::make_mut(&mut self.signature_index).insert(sorted_sig.to_vec(), id);
        id
    }

    pub fn rebuild_signature_index(&mut self) {
        let mut map = FxHashMap::default();
        for (idx, arch) in self.archetypes.iter().enumerate() {
            map.insert(arch.layout.signature.clone(), idx as u32);
        }
        self.signature_index = Arc::new(map);
    }

    /// Zero-steady-state-allocation read-only page iteration (`ECS-6`, `ARCH-4`).
    pub fn for_each_read_pages(
        &self,
        required: &[ComponentId],
        without: &[ComponentId],
        visit: ReadPageVisitor<'_>,
    ) {
        if required.len() <= STACK_QUERY_COLS {
            let mut col_indices = [0usize; STACK_QUERY_COLS];
            let mut col_slices: [&[u8]; STACK_QUERY_COLS] = [&[]; STACK_QUERY_COLS];
            for_each_read_with_buffers(
                &self.archetypes,
                required,
                without,
                &mut col_indices[..required.len()],
                &mut col_slices[..required.len()],
                visit,
            );
        } else {
            let mut col_indices = vec![0usize; required.len()];
            let mut col_slices = vec![&[][..]; required.len()];
            for_each_read_with_buffers(
                &self.archetypes,
                required,
                without,
                &mut col_indices,
                &mut col_slices,
                visit,
            );
        }
    }

    /// Zero-steady-state-allocation single-column mutable + multi-column read page iteration.
    pub fn for_each_write_single_pages(
        &mut self,
        write_comp: ComponentId,
        read_comps: &[ComponentId],
        without: &[ComponentId],
        pool: &PagePool,
        tick: u64,
        visit: WritePageVisitor<'_>,
    ) {
        assert!(
            !read_comps.contains(&write_comp),
            "for_each_write_single_pages cannot borrow component {write_comp:?} both mutably and immutably"
        );
        if read_comps.len() <= STACK_QUERY_COLS {
            let mut read_indices = [0usize; STACK_QUERY_COLS];
            for_each_write_with_stack(
                &mut self.archetypes,
                write_comp,
                read_comps,
                without,
                &mut read_indices[..read_comps.len()],
                pool,
                tick,
                visit,
            );
        } else {
            let mut read_indices = vec![0usize; read_comps.len()];
            for_each_write_with_heap(
                &mut self.archetypes,
                write_comp,
                read_comps,
                without,
                &mut read_indices,
                pool,
                tick,
                visit,
            );
        }
    }
}

fn for_each_read_with_buffers<'a>(
    archetypes: &'a [Archetype],
    required: &[ComponentId],
    without: &[ComponentId],
    col_indices: &mut [usize],
    col_slices: &mut [&'a [u8]],
    visit: ReadPageVisitor<'_>,
) {
    for arch in archetypes {
        if !arch.layout.matches(required, without) {
            continue;
        }
        for (q, &cid) in required.iter().enumerate() {
            col_indices[q] = arch
                .layout
                .column_index(cid)
                .expect("matched archetype missing required column");
        }
        for page in &arch.pages {
            if page.len == 0 {
                continue;
            }
            let raw = page.as_bytes();
            for (q, &cidx) in col_indices.iter().enumerate() {
                let col = &arch.layout.columns[cidx];
                col_slices[q] = &raw[col.offset..col.offset + col.size * page.len];
            }
            visit(&page.entities[..page.len], col_slices);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn for_each_write_with_stack(
    archetypes: &mut [Archetype],
    write_comp: ComponentId,
    read_comps: &[ComponentId],
    without: &[ComponentId],
    read_indices: &mut [usize],
    pool: &PagePool,
    tick: u64,
    visit: WritePageVisitor<'_>,
) {
    for arch in archetypes {
        let Some(w_idx) = arch.layout.column_index(write_comp) else {
            continue;
        };
        if !arch.layout.matches(read_comps, without) {
            continue;
        }
        for (q, &cid) in read_comps.iter().enumerate() {
            read_indices[q] = arch
                .layout
                .column_index(cid)
                .expect("matched archetype missing read column");
        }
        let layout = Arc::clone(&arch.layout);
        for page in &mut arch.pages {
            if page.len == 0 {
                continue;
            }
            let entities = Arc::clone(&page.entities);
            let len = page.len;
            let mut read_slices: [&[u8]; STACK_QUERY_COLS] = [&[]; STACK_QUERY_COLS];
            let w_slice = page.split_write_and_read(
                &layout,
                w_idx,
                read_indices,
                pool,
                tick,
                &mut read_slices[..read_comps.len()],
            );
            visit(&entities[..len], w_slice, &read_slices[..read_comps.len()]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn for_each_write_with_heap(
    archetypes: &mut [Archetype],
    write_comp: ComponentId,
    read_comps: &[ComponentId],
    without: &[ComponentId],
    read_indices: &mut [usize],
    pool: &PagePool,
    tick: u64,
    visit: WritePageVisitor<'_>,
) {
    for arch in archetypes {
        let Some(w_idx) = arch.layout.column_index(write_comp) else {
            continue;
        };
        if !arch.layout.matches(read_comps, without) {
            continue;
        }
        for (q, &cid) in read_comps.iter().enumerate() {
            read_indices[q] = arch
                .layout
                .column_index(cid)
                .expect("matched archetype missing read column");
        }
        let layout = Arc::clone(&arch.layout);
        for page in &mut arch.pages {
            if page.len == 0 {
                continue;
            }
            let entities = Arc::clone(&page.entities);
            let len = page.len;
            let mut read_slices = vec![&[][..]; read_comps.len()];
            let w_slice = page.split_write_and_read(
                &layout,
                w_idx,
                read_indices,
                pool,
                tick,
                &mut read_slices,
            );
            visit(&entities[..len], w_slice, &read_slices);
        }
    }
}
