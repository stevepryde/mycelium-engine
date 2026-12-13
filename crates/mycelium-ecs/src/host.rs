//! `WorldHost` trait implementation, deferred command flushing, and raw row mutations (`ECS-10`, `ARCH-4`).

use glam::Vec3;
use mycelium_api::{
    Event, GroundHit3d, NavQueryBackend, OverlapHit3d, PlaySoundEvent, PlayerAim, RayHit3d,
    SimRole, SpatialQueryBackend, SphereCastHit3d, SystemDomain, WorldHost, WorldPos3d,
};
use mycelium_schema::{
    BlobId, ChunkCoord, ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId, SymbolId,
};

use crate::archetype::{Archetype, STACK_QUERY_COLS};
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
                    let mut stack = [0u8; 512];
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

    #[inline]
    fn resolve_component_id(&self, slug: &str, cached: ComponentId) -> Option<ComponentId> {
        if self
            .components
            .get(cached)
            .is_some_and(|e| e.schema.slug == slug)
        {
            Some(cached)
        } else {
            self.components.id_by_slug(slug)
        }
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
            let total_req = 1 + read_comps.len();
            let mut check_ids = |ids: &[EntityId], _: &[&[u8]]| {
                if forbidden.is_some() {
                    return;
                }
                for &eid in ids {
                    if !self.is_entity_local_presentation(eid) {
                        forbidden = Some(eid);
                        return;
                    }
                }
            };
            if total_req <= STACK_QUERY_COLS {
                let mut req_stack = [ComponentId::UNBOUND; STACK_QUERY_COLS];
                req_stack[0] = write_comp;
                req_stack[1..total_req].copy_from_slice(read_comps);
                self.archetypes.for_each_read_pages(
                    &req_stack[..total_req],
                    without,
                    &mut check_ids,
                );
            } else {
                let mut req_vec = Vec::with_capacity(total_req);
                req_vec.push(write_comp);
                req_vec.extend_from_slice(read_comps);
                self.archetypes
                    .for_each_read_pages(&req_vec, without, &mut check_ids);
            }
            if let Some(eid) = forbidden {
                self.guard_presentation_mutation(eid, Some(write_comp), "mutate");
            }
        }

        if !self.trace.is_enabled() {
            self.archetypes.for_each_write_single_pages(
                write_comp, read_comps, without, &self.pool, self.tick, visit,
            );
            return;
        }

        let comp_size = self.components.schema(write_comp).size;
        if comp_size == 0 {
            self.archetypes.for_each_write_single_pages(
                write_comp, read_comps, without, &self.pool, self.tick, visit,
            );
            return;
        }

        const MAX_TRACED_QUERY_MUTATIONS: usize = 64;
        let comp_sym = self
            .components
            .get(write_comp)
            .map(|e| e.symbol)
            .filter(|&s| s != SymbolId::EMPTY)
            .unwrap_or_else(|| {
                let slug = self.components.schema(write_comp).slug;
                self.arena.intern_symbol(slug)
            });
        let tick = self.tick;
        let phase = self.current_phase;
        let system_slug = self.current_system_slug;
        let pool = &self.pool;
        let trace = &mut self.trace;
        let before_buf = &mut self.trace_before_scratch;
        let archetypes = &mut self.archetypes;
        let mut traced_this_call = 0usize;

        archetypes.for_each_write_single_pages(
            write_comp,
            read_comps,
            without,
            pool,
            tick,
            &mut |ids, w_slice, r_slices| {
                if traced_this_call >= MAX_TRACED_QUERY_MUTATIONS {
                    visit(ids, w_slice, r_slices);
                    return;
                }
                before_buf.clear();
                before_buf.extend_from_slice(w_slice);
                visit(ids, w_slice, r_slices);
                for (row_idx, &eid) in ids.iter().enumerate() {
                    let start = row_idx * comp_size;
                    let end = start + comp_size;
                    let before = &before_buf[start..end];
                    let after = &w_slice[start..end];
                    if before != after {
                        trace.record(
                            tick,
                            phase,
                            TraceKind::ComponentMutated,
                            system_slug,
                            Some(eid),
                            comp_sym,
                            Some(before),
                            Some(after),
                        );
                        traced_this_call += 1;
                        if traced_this_call >= MAX_TRACED_QUERY_MUTATIONS {
                            break;
                        }
                    }
                }
            },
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
        if let Some(ev_sym) = self.events.emit_raw(event_slug_hash, bytes) {
            if !self.is_prediction_step
                && event_slug_hash == PlaySoundEvent::SCHEMA.slug_hash
                && bytes.len() == PlaySoundEvent::SCHEMA.size
            {
                let ev = PlaySoundEvent::read_event_bytes(bytes);
                if !ev.clip.is_none() {
                    let record = match self.role {
                        SimRole::Standalone => true,
                        SimRole::Server => ev.replicated,
                        SimRole::Client => !ev.replicated,
                    };
                    if record {
                        self.sound_ring.push(ev);
                    }
                }
            }
            if self.trace.is_enabled() {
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

    fn player_aim(&self, player: u32) -> PlayerAim {
        World::player_aim(self, player)
    }

    fn set_bot_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        self.set_player_aim(player, yaw, pitch);
    }

    fn request_scene_load(&mut self) {
        self.scene_load_requested = true;
    }

    fn pointer_capture_requested(&self) -> bool {
        World::pointer_capture_requested(self)
    }

    fn set_pointer_capture_requested(&mut self, requested: bool) {
        World::set_pointer_capture_requested(self, requested);
    }

    fn viewport_size(&self) -> glam::Vec2 {
        World::viewport_size(self)
    }

    fn cursor_position(&self) -> glam::Vec2 {
        World::cursor_position(self)
    }

    fn frame_time_ms(&self) -> f32 {
        World::frame_time_ms(self)
    }
}

/// Stack-only composite [`WorldHost`] binding a [`World`] with live [`SpatialQueryBackend`] and
/// [`NavQueryBackend`] references without heap allocation (`PHYS-3`, `NAV-3`, `ARCH-4`).
pub struct HostWithBackends<'a> {
    pub world: &'a mut World,
    pub spatial: &'a dyn SpatialQueryBackend,
    pub nav: &'a dyn NavQueryBackend,
}

impl<'a> HostWithBackends<'a> {
    #[inline]
    #[must_use]
    pub fn new(
        world: &'a mut World,
        spatial: &'a dyn SpatialQueryBackend,
        nav: &'a dyn NavQueryBackend,
    ) -> Self {
        Self {
            world,
            spatial,
            nav,
        }
    }
}

impl WorldHost for HostWithBackends<'_> {
    #[inline]
    fn tick(&self) -> u64 {
        WorldHost::tick(self.world)
    }

    #[inline]
    fn dt_f64(&self) -> f64 {
        WorldHost::dt_f64(self.world)
    }

    #[inline]
    fn fixed_dt(&self) -> f32 {
        WorldHost::fixed_dt(self.world)
    }

    #[inline]
    fn role(&self) -> SimRole {
        WorldHost::role(self.world)
    }

    #[inline]
    fn random_u64(&mut self) -> u64 {
        WorldHost::random_u64(self.world)
    }

    #[inline]
    fn is_alive(&self, entity: EntityId) -> bool {
        WorldHost::is_alive(self.world, entity)
    }

    #[inline]
    fn entity_flags(&self, entity: EntityId) -> Option<EntityFlags> {
        WorldHost::entity_flags(self.world, entity)
    }

    #[inline]
    fn component_id_by_slug(&self, slug: &str) -> Option<ComponentId> {
        WorldHost::component_id_by_slug(self.world, slug)
    }

    #[inline]
    fn resolve_component_id(&self, slug: &str, cached: ComponentId) -> Option<ComponentId> {
        self.world.resolve_component_id(slug, cached)
    }

    #[inline]
    fn read_component_raw(&self, entity: EntityId, comp: ComponentId, out: &mut [u8]) -> bool {
        WorldHost::read_component_raw(self.world, entity, comp, out)
    }

    #[inline]
    fn for_each_read_pages(
        &self,
        required: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &[&[u8]]),
    ) {
        WorldHost::for_each_read_pages(self.world, required, without, visit);
    }

    #[inline]
    fn for_each_write_single_pages(
        &mut self,
        write_comp: ComponentId,
        read_comps: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &mut [u8], &[&[u8]]),
    ) {
        WorldHost::for_each_write_single_pages(self.world, write_comp, read_comps, without, visit);
    }

    #[inline]
    fn reserve_entity(&mut self) -> EntityId {
        WorldHost::reserve_entity(self.world)
    }

    #[inline]
    fn queue_spawn(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
    ) {
        WorldHost::queue_spawn(self.world, entity, parent, flags, name);
    }

    #[inline]
    fn queue_despawn(&mut self, entity: EntityId) {
        WorldHost::queue_despawn(self.world, entity);
    }

    #[inline]
    fn queue_insert_raw(&mut self, entity: EntityId, comp: ComponentId, bytes: &[u8]) {
        WorldHost::queue_insert_raw(self.world, entity, comp, bytes);
    }

    #[inline]
    fn queue_remove(&mut self, entity: EntityId, comp: ComponentId) {
        WorldHost::queue_remove(self.world, entity, comp);
    }

    #[inline]
    fn emit_event_raw(&mut self, event_slug_hash: u64, bytes: &[u8]) {
        WorldHost::emit_event_raw(self.world, event_slug_hash, bytes);
    }

    #[inline]
    fn read_events_raw(&self, event_slug_hash: u64, visit: &mut dyn FnMut(&[u8])) {
        WorldHost::read_events_raw(self.world, event_slug_hash, visit);
    }

    #[inline]
    fn send_intent_raw(&mut self, player: u32, intent_slug_hash: u64, bytes: &[u8]) {
        WorldHost::send_intent_raw(self.world, player, intent_slug_hash, bytes);
    }

    #[inline]
    fn read_intents_raw(&self, intent_slug_hash: u64, visit: &mut dyn FnMut(u32, &[u8])) {
        WorldHost::read_intents_raw(self.world, intent_slug_hash, visit);
    }

    #[inline]
    fn read_tuner_raw(&self, slug_hash: u64, out: &mut [u8]) -> bool {
        WorldHost::read_tuner_raw(self.world, slug_hash, out)
    }

    #[inline]
    fn write_tuner_raw(&mut self, slug_hash: u64, bytes: &[u8]) -> bool {
        WorldHost::write_tuner_raw(self.world, slug_hash, bytes)
    }

    #[inline]
    fn intern_symbol(&mut self, text: &str) -> SymbolId {
        WorldHost::intern_symbol(self.world, text)
    }

    #[inline]
    fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        WorldHost::resolve_symbol(self.world, id)
    }

    #[inline]
    fn alloc_blob(&mut self, bytes: &[u8]) -> BlobId {
        WorldHost::alloc_blob(self.world, bytes)
    }

    #[inline]
    fn read_blob(&self, id: BlobId) -> Option<&[u8]> {
        WorldHost::read_blob(self.world, id)
    }

    #[inline]
    fn players(&self) -> &[u32] {
        WorldHost::players(self.world)
    }

    #[inline]
    fn action_held(&self, player: u32, action_hash: u64) -> bool {
        WorldHost::action_held(self.world, player, action_hash)
    }

    #[inline]
    fn action_value(&self, player: u32, action_hash: u64) -> f32 {
        WorldHost::action_value(self.world, player, action_hash)
    }

    #[inline]
    fn set_bot_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        WorldHost::set_bot_action(self.world, player, action, held, value);
    }

    #[inline]
    fn player_aim(&self, player: u32) -> PlayerAim {
        WorldHost::player_aim(self.world, player)
    }

    #[inline]
    fn set_bot_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        WorldHost::set_bot_aim(self.world, player, yaw, pitch);
    }

    #[inline]
    fn request_scene_load(&mut self) {
        WorldHost::request_scene_load(self.world);
    }

    #[inline]
    fn pointer_capture_requested(&self) -> bool {
        WorldHost::pointer_capture_requested(self.world)
    }

    #[inline]
    fn set_pointer_capture_requested(&mut self, requested: bool) {
        WorldHost::set_pointer_capture_requested(self.world, requested);
    }

    #[inline]
    fn viewport_size(&self) -> glam::Vec2 {
        WorldHost::viewport_size(self.world)
    }

    #[inline]
    fn cursor_position(&self) -> glam::Vec2 {
        WorldHost::cursor_position(self.world)
    }

    #[inline]
    fn frame_time_ms(&self) -> f32 {
        WorldHost::frame_time_ms(self.world)
    }

    #[inline]
    fn chunk_size(&self) -> f32 {
        self.spatial.chunk_size()
    }

    #[inline]
    fn raycast3d(
        &self,
        origin_chunk: ChunkCoord,
        origin_local: Vec3,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        self.spatial.pick_ray3d(
            WorldPos3d::new(origin_chunk, origin_local),
            dir,
            max_dist,
            mask,
        )
    }

    #[inline]
    fn raycast3d_ignoring(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<RayHit3d> {
        self.spatial.pick_ray3d_ignoring(
            origin,
            dir,
            max_dist,
            mask,
            ignore_entity.map_or(0, EntityId::raw),
        )
    }

    #[inline]
    fn cast_sphere3d(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<SphereCastHit3d> {
        self.spatial.cast_sphere3d(
            origin,
            radius,
            dir,
            max_dist,
            mask,
            ignore_entity.map_or(0, EntityId::raw),
        )
    }

    #[inline]
    fn overlap_sphere3d(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &mut [OverlapHit3d],
    ) -> usize {
        self.spatial
            .overlap_sphere3d_slice(center, radius, mask, out)
    }

    #[inline]
    fn ground_under3d(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d> {
        self.spatial.ground_under3d(pos, radius, max_drop, mask)
    }

    #[inline]
    fn nav_find_path(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        self.nav
            .find_path_slice(profile_id, start, goal, out_waypoints)
    }

    #[inline]
    fn nav_closest_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d> {
        self.nav.closest_nav_point(profile_id, pos, search_radius)
    }

    #[inline]
    fn nav_is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool {
        self.nav.is_reachable(profile_id, start, goal)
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
