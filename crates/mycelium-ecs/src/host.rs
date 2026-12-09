//! `WorldHost` trait implementation, deferred command flushing, and raw row mutations (`ECS-10`, `ARCH-4`).

use mycelium_api::{SimRole, SystemDomain, WorldHost};
use mycelium_schema::{
    BlobId, ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId, SymbolId,
};

use crate::archetype::Archetype;
use crate::events::QueuedCommand;
use crate::page::PagePool;
use crate::trace::TraceKind;
use crate::world::World;

impl World {
    /// Flush all queued deferred commands deterministically (`ECS-10`).
    pub fn flush_commands(&mut self) {
        if self.commands.commands.is_empty() {
            return;
        }
        let count = self.commands.commands.len();
        for i in 0..count {
            let cmd = self.commands.commands[i];
            match cmd {
                QueuedCommand::Spawn {
                    entity,
                    parent,
                    flags,
                    name,
                } => {
                    self.activate_spawn_internal(entity, parent, flags, name, LineageId::DYNAMIC);
                }
                QueuedCommand::Despawn { entity } => {
                    self.despawn_recursive_internal(entity);
                }
                QueuedCommand::InsertRaw {
                    entity,
                    comp,
                    offset,
                    len,
                } => {
                    let slice = &self.commands.payload[offset..offset + len];
                    let mut stack = [0u8; 256];
                    if len <= stack.len() {
                        stack[..len].copy_from_slice(slice);
                        let _ = self.insert_raw_internal(entity, comp, &stack[..len]);
                    } else {
                        let heap = slice.to_vec();
                        let _ = self.insert_raw_internal(entity, comp, &heap);
                    }
                }
                QueuedCommand::Remove { entity, comp } => {
                    let _ = self.remove_raw(entity, comp);
                }
            }
        }
        self.commands.clear();
    }

    pub(crate) fn activate_spawn_internal(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
        lineage: LineageId,
    ) -> bool {
        let (page_idx, row_idx) =
            self.archetypes.archetypes[0].allocate_row(entity, &self.pool, self.tick);
        if !self
            .entities
            .activate(entity, flags, name, lineage, 0, page_idx, row_idx)
        {
            let _ = self.archetypes.archetypes[0]
                .swap_remove_row(page_idx, row_idx, &self.pool, self.tick);
            return false;
        }
        if let Some(p) = parent {
            let _ = self.entities.link_child(entity, p);
        }
        if self.trace.is_enabled() {
            self.trace.record(
                self.tick,
                self.current_phase,
                TraceKind::Spawned,
                self.current_system_slug,
                Some(entity),
                SymbolId::EMPTY,
                None,
                None,
            );
        }
        true
    }

    pub(crate) fn despawn_recursive_internal(&mut self, root: EntityId) -> bool {
        if !self.entities.is_alive(root) {
            return false;
        }
        self.entities.unlink_from_parent(root);
        self.despawn_stack.clear();
        self.despawn_stack.push(root);

        while let Some(ent) = self.despawn_stack.pop() {
            let Some(slot) = self.entities.get(ent).copied() else {
                continue;
            };
            let mut child = slot.first_child;
            while let Some(c) = child {
                let next = self.entities.get(c).and_then(|s| s.next_sibling);
                self.despawn_stack.push(c);
                child = next;
            }
            if let Some((arch_id, page_idx, row_idx)) = self.entities.deactivate(ent) {
                if let Some(moved) = self.archetypes.archetypes[arch_id as usize]
                    .swap_remove_row(page_idx, row_idx, &self.pool, self.tick)
                {
                    self.entities
                        .set_location(moved, arch_id, page_idx, row_idx);
                }
                self.authored_baselines.remove_entity(ent);
                if self.trace.is_enabled() {
                    self.trace.record(
                        self.tick,
                        self.current_phase,
                        TraceKind::Despawned,
                        self.current_system_slug,
                        Some(ent),
                        SymbolId::EMPTY,
                        None,
                        None,
                    );
                }
            }
        }
        true
    }

    pub fn insert_raw(
        &mut self,
        entity: EntityId,
        comp: ComponentId,
        bytes: &[u8],
    ) -> Result<(), String> {
        self.insert_raw_internal(entity, comp, bytes)
    }

    /// Insert authored component bytes and record them as the 3-way migration baseline (`D-8`, `HOT-3`).
    pub fn insert_authored_raw(
        &mut self,
        entity: EntityId,
        comp: ComponentId,
        bytes: &[u8],
    ) -> Result<(), String> {
        self.insert_raw_internal(entity, comp, bytes)?;
        self.authored_baselines.set(entity, comp, bytes);
        Ok(())
    }

    pub(crate) fn insert_raw_internal(
        &mut self,
        entity: EntityId,
        comp: ComponentId,
        bytes: &[u8],
    ) -> Result<(), String> {
        let Some(entry) = self.components.get(comp) else {
            return Err(format!("unknown or inactive component {comp:?}"));
        };
        if bytes.len() != entry.schema.size {
            return Err(format!(
                "component `{}` byte length mismatch: expected {}, got {}",
                entry.schema.slug,
                entry.schema.size,
                bytes.len()
            ));
        }
        let comp_sym = entry.symbol;
        let Some(slot) = self.entities.get(entity).copied() else {
            return Err(format!("entity {entity} is not alive"));
        };

        let old_arch_id = slot.archetype_id;
        if let Some(col_idx) = self.archetypes.archetypes[old_arch_id as usize]
            .layout
            .column_index(comp)
        {
            if self.trace.is_enabled() {
                let mut old_buf = [0u8; 32];
                let old_len = bytes.len().min(32);
                {
                    let arch = &self.archetypes.archetypes[old_arch_id as usize];
                    let old_cell = arch.pages[slot.page_idx as usize].read_cell(
                        &arch.layout,
                        col_idx,
                        slot.row_idx as usize,
                    );
                    old_buf[..old_len].copy_from_slice(&old_cell[..old_len]);
                }
                self.trace.record(
                    self.tick,
                    self.current_phase,
                    TraceKind::ComponentMutated,
                    self.current_system_slug,
                    Some(entity),
                    comp_sym,
                    Some(&old_buf[..old_len]),
                    Some(bytes),
                );
            }
            let arch = &mut self.archetypes.archetypes[old_arch_id as usize];
            arch.pages[slot.page_idx as usize].write_cell(
                &arch.layout,
                col_idx,
                slot.row_idx as usize,
                bytes,
                &self.pool,
                self.tick,
            );
            return Ok(());
        }

        // Move entity to target archetype including `comp`.
        self.sig_scratch.clear();
        let old_sig = &self.archetypes.archetypes[old_arch_id as usize]
            .layout
            .signature;
        let insert_pos = old_sig.partition_point(|&c| c < comp);
        self.sig_scratch.extend_from_slice(&old_sig[..insert_pos]);
        self.sig_scratch.push(comp);
        self.sig_scratch.extend_from_slice(&old_sig[insert_pos..]);

        let components = &self.components;
        let new_arch_id = self
            .archetypes
            .get_or_create_archetype(&self.sig_scratch, |c| components.schema(c));

        let (new_page, new_row) = self.archetypes.archetypes[new_arch_id as usize]
            .allocate_row(entity, &self.pool, self.tick);

        copy_shared_columns(
            &mut self.archetypes.archetypes,
            old_arch_id,
            slot.page_idx,
            slot.row_idx,
            new_arch_id,
            new_page,
            new_row,
            &self.pool,
            self.tick,
        );

        let new_arch = &mut self.archetypes.archetypes[new_arch_id as usize];
        let target_col = new_arch
            .layout
            .column_index(comp)
            .expect("target archetype missing inserted component");
        new_arch.pages[new_page as usize].write_cell(
            &new_arch.layout,
            target_col,
            new_row as usize,
            bytes,
            &self.pool,
            self.tick,
        );

        if let Some(moved) = self.archetypes.archetypes[old_arch_id as usize].swap_remove_row(
            slot.page_idx,
            slot.row_idx,
            &self.pool,
            self.tick,
        ) {
            self.entities
                .set_location(moved, old_arch_id, slot.page_idx, slot.row_idx);
        }
        self.entities
            .set_location(entity, new_arch_id, new_page, new_row);

        if self.trace.is_enabled() {
            self.trace.record(
                self.tick,
                self.current_phase,
                TraceKind::ComponentMutated,
                self.current_system_slug,
                Some(entity),
                comp_sym,
                None,
                Some(bytes),
            );
        }
        Ok(())
    }

    pub fn remove_raw(&mut self, entity: EntityId, comp: ComponentId) -> bool {
        let Some(slot) = self.entities.get(entity).copied() else {
            return false;
        };
        let old_arch_id = slot.archetype_id;
        if self.archetypes.archetypes[old_arch_id as usize]
            .layout
            .column_index(comp)
            .is_none()
        {
            return false;
        }

        self.sig_scratch.clear();
        for &c in &self.archetypes.archetypes[old_arch_id as usize]
            .layout
            .signature
        {
            if c != comp {
                self.sig_scratch.push(c);
            }
        }

        let components = &self.components;
        let new_arch_id = self
            .archetypes
            .get_or_create_archetype(&self.sig_scratch, |c| components.schema(c));
        let (new_page, new_row) = self.archetypes.archetypes[new_arch_id as usize]
            .allocate_row(entity, &self.pool, self.tick);

        copy_shared_columns(
            &mut self.archetypes.archetypes,
            old_arch_id,
            slot.page_idx,
            slot.row_idx,
            new_arch_id,
            new_page,
            new_row,
            &self.pool,
            self.tick,
        );

        if let Some(moved) = self.archetypes.archetypes[old_arch_id as usize].swap_remove_row(
            slot.page_idx,
            slot.row_idx,
            &self.pool,
            self.tick,
        ) {
            self.entities
                .set_location(moved, old_arch_id, slot.page_idx, slot.row_idx);
        }
        self.entities
            .set_location(entity, new_arch_id, new_page, new_row);
        self.authored_baselines.remove_component(entity, comp);
        true
    }
}

impl WorldHost for World {
    fn tick(&self) -> u64 {
        self.tick
    }

    fn dt_f64(&self) -> f64 {
        self.fixed_dt_f64
    }

    fn fixed_dt(&self) -> f32 {
        self.fixed_dt
    }

    fn role(&self) -> SimRole {
        self.role
    }

    fn random_u64(&mut self) -> u64 {
        self.rng.next_u64()
    }

    fn is_alive(&self, entity: EntityId) -> bool {
        self.entities.is_alive(entity)
    }

    fn entity_flags(&self, entity: EntityId) -> Option<EntityFlags> {
        self.entities.get(entity).map(|s| s.flags)
    }

    fn component_id_by_slug(&self, slug: &str) -> Option<ComponentId> {
        self.components.id_by_slug(slug)
    }

    fn read_component_raw(&self, entity: EntityId, comp: ComponentId, out: &mut [u8]) -> bool {
        let Some(slot) = self.entities.get(entity) else {
            return false;
        };
        let arch = &self.archetypes.archetypes[slot.archetype_id as usize];
        let Some(col_idx) = arch.layout.column_index(comp) else {
            return false;
        };
        let cell = arch.pages[slot.page_idx as usize].read_cell(
            &arch.layout,
            col_idx,
            slot.row_idx as usize,
        );
        if out.len() != cell.len() {
            return false;
        }
        out.copy_from_slice(cell);
        true
    }

    fn for_each_read_pages(
        &self,
        required: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &[&[u8]]),
    ) {
        self.archetypes
            .for_each_read_pages(required, without, visit);
    }

    fn for_each_write_single_pages(
        &mut self,
        write_comp: ComponentId,
        read_comps: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &mut [u8], &[&[u8]]),
    ) {
        if self.current_domain == Some(SystemDomain::Presentation)
            && self
                .components
                .schema(write_comp)
                .flags
                .contains(ComponentFlags::REPLICATED)
        {
            let mut forbidden: Option<EntityId> = None;
            self.archetypes
                .for_each_read_pages(&[write_comp], without, &mut |ids, _| {
                    for &eid in ids {
                        if !self.is_entity_local_presentation(eid) {
                            forbidden = Some(eid);
                            return;
                        }
                    }
                });
            if let Some(eid) = forbidden {
                self.guard_presentation_mutation(eid, Some(write_comp), "mutate");
            }
        }
        self.archetypes.for_each_write_single_pages(
            write_comp, read_comps, without, &self.pool, self.tick, visit,
        );
    }

    fn reserve_entity(&mut self) -> EntityId {
        if self.current_domain == Some(SystemDomain::Presentation) {
            self.entities.reserve_local()
        } else {
            self.entities.reserve()
        }
    }

    fn queue_spawn(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
    ) {
        let effective_flags =
            if self.current_domain == Some(SystemDomain::Presentation) || entity.is_local() {
                flags.with(EntityFlags::LOCAL_ONLY, true)
            } else {
                flags
            };
        self.commands
            .push_spawn(entity, parent, effective_flags, name);
    }

    fn queue_despawn(&mut self, entity: EntityId) {
        self.guard_presentation_mutation(entity, None, "despawn");
        self.commands.push_despawn(entity);
    }

    fn queue_insert_raw(&mut self, entity: EntityId, comp: ComponentId, bytes: &[u8]) {
        self.guard_presentation_mutation(entity, Some(comp), "insert/mutate");
        self.commands.push_insert(entity, comp, bytes);
    }

    fn queue_remove(&mut self, entity: EntityId, comp: ComponentId) {
        self.guard_presentation_mutation(entity, Some(comp), "remove");
        self.commands.push_remove(entity, comp);
    }

    fn emit_event_raw(&mut self, event_slug_hash: u64, bytes: &[u8]) {
        if let Some(ev_sym) = self.events.emit_raw(event_slug_hash, bytes)
            && self.trace.is_enabled()
        {
            self.trace.record(
                self.tick,
                self.current_phase,
                TraceKind::EventEmitted,
                self.current_system_slug,
                None,
                ev_sym,
                None,
                Some(bytes),
            );
        }
    }

    fn read_events_raw(&self, event_slug_hash: u64, visit: &mut dyn FnMut(&[u8])) {
        self.events.read_raw(event_slug_hash, visit);
    }

    fn send_intent_raw(&mut self, player: u32, intent_slug_hash: u64, bytes: &[u8]) {
        let in_step = self.current_phase.is_some();
        self.intents.send_from_system(
            self.role,
            in_step,
            self.suppress_intent_outbound,
            player,
            intent_slug_hash,
            bytes,
        );
    }

    fn read_intents_raw(&self, intent_slug_hash: u64, visit: &mut dyn FnMut(u32, &[u8])) {
        self.intents.read_raw(intent_slug_hash, visit);
    }

    fn read_tuner_raw(&self, slug_hash: u64, out: &mut [u8]) -> bool {
        self.tuners.read_raw(slug_hash, out)
    }

    fn write_tuner_raw(&mut self, slug_hash: u64, bytes: &[u8]) -> bool {
        self.tuners.write_raw(slug_hash, bytes)
    }

    fn intern_symbol(&mut self, text: &str) -> SymbolId {
        self.arena.intern_symbol(text)
    }

    fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        self.arena.resolve_symbol(id)
    }

    fn alloc_blob(&mut self, bytes: &[u8]) -> BlobId {
        self.arena.alloc_blob(bytes)
    }

    fn read_blob(&self, id: BlobId) -> Option<&[u8]> {
        self.arena.read_blob(id)
    }

    fn players(&self) -> &[u32] {
        &self.inputs.players
    }

    fn action_held(&self, player: u32, action_hash: u64) -> bool {
        self.inputs.action_held(player, action_hash)
    }

    fn action_value(&self, player: u32, action_hash: u64) -> f32 {
        self.inputs.action_value(player, action_hash)
    }

    fn set_bot_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        self.set_player_action(player, action, held, value);
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_shared_columns(
    archetypes: &mut [Archetype],
    src_arch_id: u32,
    src_page: u16,
    src_row: u16,
    dst_arch_id: u32,
    dst_page: u16,
    dst_row: u16,
    pool: &PagePool,
    tick: u64,
) {
    if src_arch_id == dst_arch_id {
        return;
    }
    let (src_arch, dst_arch) = if src_arch_id < dst_arch_id {
        let (left, right) = archetypes.split_at_mut(dst_arch_id as usize);
        (&left[src_arch_id as usize], &mut right[0])
    } else {
        let (left, right) = archetypes.split_at_mut(src_arch_id as usize);
        (&right[0], &mut left[dst_arch_id as usize])
    };

    let src_p = &src_arch.pages[src_page as usize];
    let dst_p = &mut dst_arch.pages[dst_page as usize];
    for (src_col_idx, src_col) in src_arch.layout.columns.iter().enumerate() {
        if let Some(dst_col_idx) = dst_arch.layout.column_index(src_col.component) {
            let bytes = src_p.read_cell(&src_arch.layout, src_col_idx, src_row as usize);
            dst_p.write_cell(
                &dst_arch.layout,
                dst_col_idx,
                dst_row as usize,
                bytes,
                pool,
                tick,
            );
        }
    }
}
