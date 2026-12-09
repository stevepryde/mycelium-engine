//! Generational `EntityId` slot directory and intrusive hierarchy links (`ECS-1`, `ECS-2`, `ECS-8`).

use std::sync::Arc;

use mycelium_schema::{EntityFlags, EntityId, LineageId, SymbolId};

/// Number of entity slots per CoW directory page (`ECS-8`).
pub const SLOT_PAGE_LEN: usize = 1_024;

/// Per-entity header & archetype location stored inside CoW [`SlotPage`]s (`ECS-1`, `ECS-2`).
#[derive(Clone, Copy, Debug)]
pub struct EntitySlot {
    pub generation: u32,
    pub alive: bool,
    pub flags: EntityFlags,
    pub name: SymbolId,
    pub lineage: LineageId,
    pub parent: Option<EntityId>,
    pub first_child: Option<EntityId>,
    pub next_sibling: Option<EntityId>,
    pub prev_sibling: Option<EntityId>,
    pub archetype_id: u32,
    pub page_idx: u16,
    pub row_idx: u16,
}

impl Default for EntitySlot {
    fn default() -> Self {
        Self {
            generation: 1,
            alive: false,
            flags: EntityFlags::DEFAULT_ACTOR,
            name: SymbolId::EMPTY,
            lineage: LineageId::DYNAMIC,
            parent: None,
            first_child: None,
            next_sibling: None,
            prev_sibling: None,
            archetype_id: 0,
            page_idx: 0,
            row_idx: 0,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct SlotPage {
    slots: Vec<EntitySlot>,
}

/// CoW-paged generational entity slot allocator and intrusive tree directory (`ECS-1`, `ECS-2`, `ECS-8`).
#[derive(Clone, Debug, Default)]
pub struct EntityDirectory {
    pages: Vec<Arc<SlotPage>>,
    free_slots: Arc<Vec<u32>>,
    total_slots: u32,
    live_count: usize,
}

impl EntityDirectory {
    #[must_use]
    pub fn live_count(&self) -> usize {
        self.live_count
    }

    #[must_use]
    pub fn total_slots(&self) -> u32 {
        self.total_slots
    }

    #[inline]
    #[must_use]
    pub fn get(&self, entity: EntityId) -> Option<&EntitySlot> {
        let slot_idx = entity.slot() as usize;
        let page = self.pages.get(slot_idx / SLOT_PAGE_LEN)?;
        let slot = page.slots.get(slot_idx % SLOT_PAGE_LEN)?;
        (slot.alive && slot.generation == entity.generation()).then_some(slot)
    }

    #[inline]
    #[must_use]
    pub fn is_alive(&self, entity: EntityId) -> bool {
        self.get(entity).is_some()
    }

    #[inline]
    fn get_mut_any(&mut self, slot_idx: u32) -> &mut EntitySlot {
        let idx = slot_idx as usize;
        let page = Arc::make_mut(&mut self.pages[idx / SLOT_PAGE_LEN]);
        &mut page.slots[idx % SLOT_PAGE_LEN]
    }

    #[inline]
    pub fn get_alive_mut(&mut self, entity: EntityId) -> Option<&mut EntitySlot> {
        if !self.is_alive(entity) {
            return None;
        }
        Some(self.get_mut_any(entity.slot()))
    }

    /// Reserve a fresh generational `EntityId` (initially `alive = false` until activated).
    pub fn reserve(&mut self) -> EntityId {
        if let Some(slot_idx) = Arc::make_mut(&mut self.free_slots).pop() {
            let page = &self.pages[(slot_idx as usize) / SLOT_PAGE_LEN];
            let generation = page.slots[(slot_idx as usize) % SLOT_PAGE_LEN].generation;
            return EntityId::new(slot_idx, generation).expect("generation must remain non-zero");
        }

        let slot_idx = self.total_slots;
        self.total_slots = self
            .total_slots
            .checked_add(1)
            .expect("entity slot count exceeded u32::MAX");
        let need_new_page = self
            .pages
            .last()
            .is_none_or(|p| p.slots.len() >= SLOT_PAGE_LEN);
        if need_new_page {
            let mut page = SlotPage {
                slots: Vec::with_capacity(SLOT_PAGE_LEN),
            };
            page.slots.push(EntitySlot::default());
            self.pages.push(Arc::new(page));
        } else if let Some(last) = self.pages.last_mut() {
            Arc::make_mut(last).slots.push(EntitySlot::default());
        }
        EntityId::new(slot_idx, 1).expect("generation 1 is non-zero")
    }

    /// Activate a previously reserved `EntityId` with initial header metadata and archetype location.
    #[allow(clippy::too_many_arguments)]
    pub fn activate(
        &mut self,
        entity: EntityId,
        flags: EntityFlags,
        name: SymbolId,
        lineage: LineageId,
        archetype_id: u32,
        page_idx: u16,
        row_idx: u16,
    ) -> bool {
        let slot_idx = entity.slot();
        if slot_idx >= self.total_slots {
            return false;
        }
        let slot = self.get_mut_any(slot_idx);
        if slot.alive || slot.generation != entity.generation() {
            return false;
        }
        slot.alive = true;
        slot.flags = flags;
        slot.name = name;
        slot.lineage = lineage;
        slot.parent = None;
        slot.first_child = None;
        slot.next_sibling = None;
        slot.prev_sibling = None;
        slot.archetype_id = archetype_id;
        slot.page_idx = page_idx;
        slot.row_idx = row_idx;
        self.live_count += 1;
        true
    }

    /// Update an alive entity's archetype table location after insertion/removal/swap-remove.
    pub fn set_location(
        &mut self,
        entity: EntityId,
        archetype_id: u32,
        page_idx: u16,
        row_idx: u16,
    ) {
        if let Some(slot) = self.get_alive_mut(entity) {
            slot.archetype_id = archetype_id;
            slot.page_idx = page_idx;
            slot.row_idx = row_idx;
        }
    }

    /// Link `child` under `parent` in the intrusive doubly-linked sibling hierarchy (`ECS-2`).
    pub fn link_child(&mut self, child: EntityId, parent: EntityId) -> Result<(), String> {
        if child == parent {
            return Err("entity cannot be its own parent".into());
        }
        if !self.is_alive(child) {
            return Err(format!("child entity {child} is not alive"));
        }
        if !self.is_alive(parent) {
            return Err(format!("parent entity {parent} is not alive"));
        }
        // Cycle check: walk ancestors of `parent`.
        let mut cur = Some(parent);
        while let Some(anc) = cur {
            if anc == child {
                return Err(format!(
                    "hierarchy cycle detected linking {child} under {parent}"
                ));
            }
            cur = self.get(anc).and_then(|s| s.parent);
        }

        self.unlink_from_parent(child);

        let old_first = self.get(parent).and_then(|s| s.first_child);
        if let Some(first) = old_first
            && let Some(first_slot) = self.get_alive_mut(first)
        {
            first_slot.prev_sibling = Some(child);
        }
        if let Some(child_slot) = self.get_alive_mut(child) {
            child_slot.parent = Some(parent);
            child_slot.prev_sibling = None;
            child_slot.next_sibling = old_first;
        }
        if let Some(parent_slot) = self.get_alive_mut(parent) {
            parent_slot.first_child = Some(child);
        }
        Ok(())
    }

    /// Detach `child` from its parent and sibling list without despawning it.
    pub fn unlink_from_parent(&mut self, child: EntityId) {
        let Some(slot) = self.get(child).copied() else {
            return;
        };
        let Some(parent) = slot.parent else {
            return;
        };
        if let Some(prev) = slot.prev_sibling {
            if let Some(prev_slot) = self.get_alive_mut(prev) {
                prev_slot.next_sibling = slot.next_sibling;
            }
        } else if let Some(parent_slot) = self.get_alive_mut(parent)
            && parent_slot.first_child == Some(child)
        {
            parent_slot.first_child = slot.next_sibling;
        }
        if let Some(next) = slot.next_sibling
            && let Some(next_slot) = self.get_alive_mut(next)
        {
            next_slot.prev_sibling = slot.prev_sibling;
        }
        if let Some(child_slot) = self.get_alive_mut(child) {
            child_slot.parent = None;
            child_slot.prev_sibling = None;
            child_slot.next_sibling = None;
        }
    }

    /// Mark `entity` dead, bump its non-zero generation, and push its slot index onto `free_slots`.
    pub fn deactivate(&mut self, entity: EntityId) -> Option<(u32, u16, u16)> {
        let loc = {
            let s = self.get(entity)?;
            (s.archetype_id, s.page_idx, s.row_idx)
        };
        let slot = self.get_mut_any(entity.slot());
        slot.alive = false;
        slot.generation = slot.generation.checked_add(1).unwrap_or(1);
        slot.parent = None;
        slot.first_child = None;
        slot.next_sibling = None;
        slot.prev_sibling = None;
        self.live_count -= 1;
        Arc::make_mut(&mut self.free_slots).push(entity.slot());
        Some(loc)
    }

    /// Collect all live `(EntityId, EntitySlot)` entries into `out` sorted by `EntityId`.
    pub fn collect_live_sorted(&self, out: &mut Vec<(EntityId, EntitySlot)>) {
        out.clear();
        for (p_idx, page) in self.pages.iter().enumerate() {
            let base = (p_idx * SLOT_PAGE_LEN) as u32;
            for (s_idx, &slot) in page.slots.iter().enumerate() {
                if slot.alive {
                    let id = EntityId::new(base + s_idx as u32, slot.generation)
                        .expect("live slot must have non-zero generation");
                    out.push((id, slot));
                }
            }
        }
        out.sort_unstable_by_key(|(id, _)| *id);
    }

    /// Collect direct children of `parent` in sibling order.
    #[must_use]
    pub fn children_of(&self, parent: EntityId) -> Vec<EntityId> {
        let mut out = Vec::new();
        let mut cur = self.get(parent).and_then(|s| s.first_child);
        while let Some(child) = cur {
            out.push(child);
            cur = self.get(child).and_then(|s| s.next_sibling);
        }
        out
    }
}
