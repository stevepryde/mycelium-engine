//! `World` state container, deterministic `SystemPhase` execution, panic rollback, `fork`, and `BLAKE3` `state_digest` (`ECS-1`..`ECS-12`, `HOT-3`, `HOT-4`, `ARCH-4`).

use std::any::Any;

use mycelium_api::{
    Component, EmptySpatialNavBackend, LogicVTable, NavQueryBackend, PlayerAim, SimRole,
    SpatialQueryBackend, SystemCtx, SystemDescriptor, SystemDomain, SystemPhase, Tune, WorldHost,
    builtin_component_bindings, builtin_event_schemas,
};
use mycelium_schema::{ComponentId, EntityId, LineageId, SchemaDescriptor, SymbolId, fnv1a_64};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use sgl_core::{Digest, SplitMix64, StateHasher};

use crate::arena::Arena;
use crate::entity::{EntityDirectory, EntitySlot};
use crate::events::{
    CommandBuffer, EventRegistry, PlayerActionFrame, PlayerInputState, SoundEventRing,
    TunerRegistry,
};
use crate::host::HostWithBackends;
use crate::migration::apply_logic_module_impl;
use crate::net_support::IntentRegistry;
use crate::page::PagePool;
use crate::query::{ArchetypeStorage, AuthoredBaselineStore};
use crate::rewind::WorldSnapshot;
use crate::schedule::{ComponentRegistry, ComponentSource, MigrationReport, SystemSchedule};
use crate::trace::{CausalTraceRing, TraceKind};

const PHASES: [SystemPhase; 4] = [
    SystemPhase::PreSim,
    SystemPhase::Gameplay,
    SystemPhase::Physics,
    SystemPhase::PostSim,
];

/// Result of [`World::step_transactional`] (`HOT-4`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepOutcome {
    Ok {
        tick: u64,
    },
    Panicked {
        system_slug: String,
        message: String,
    },
}

/// Authoritative or forked simulation world backed by 64 KiB CoW archetype pages (`ECS-1`..`ECS-12`).
pub struct World {
    pub(crate) seed: u64,
    pub(crate) tick_hz: u32,
    pub(crate) fixed_dt: f32,
    pub(crate) fixed_dt_f64: f64,
    pub(crate) role: SimRole,
    pub(crate) is_prediction_step: bool,
    pub(crate) suppress_intent_outbound: bool,
    pub(crate) tick: u64,
    pub(crate) rng: SplitMix64,
    pub(crate) pool: PagePool,
    pub(crate) arena: Arena,
    pub(crate) entities: EntityDirectory,
    pub(crate) archetypes: ArchetypeStorage,
    pub(crate) authored_baselines: AuthoredBaselineStore,
    pub(crate) components: ComponentRegistry,
    pub(crate) events: EventRegistry,
    pub(crate) sound_ring: SoundEventRing,
    pub(crate) tuners: TunerRegistry,
    pub(crate) intents: IntentRegistry,
    pub(crate) inputs: PlayerInputState,
    pub(crate) scene_load_requested: bool,
    pub(crate) commands: CommandBuffer,
    pub(crate) host_systems: Vec<SystemDescriptor>,
    pub(crate) logic_vtable: Option<&'static LogicVTable>,
    pub(crate) logic_generation: u64,
    pub(crate) schedule: SystemSchedule,
    pub(crate) faulted_systems: FxHashSet<String>,
    pub(crate) trace: CausalTraceRing,
    pub(crate) current_phase: Option<SystemPhase>,
    pub(crate) current_domain: Option<SystemDomain>,
    pub(crate) current_system_slug: SymbolId,
    pub(crate) despawn_stack: Vec<EntityId>,
    pub(crate) sig_scratch: Vec<ComponentId>,
    pub(crate) trace_before_scratch: Vec<u8>,
}

impl World {
    /// Create a new simulation world with built-in engine components and events pre-registered.
    #[must_use]
    pub fn new(seed: u64, tick_hz: u32, role: SimRole) -> Self {
        assert!(tick_hz > 0, "tick_hz must be greater than zero");
        let fixed_dt_f64 = 1.0 / f64::from(tick_hz);
        let fixed_dt = fixed_dt_f64 as f32;

        let pool = PagePool::default();
        let mut arena = Arena::new(pool.clone());
        let mut components = ComponentRegistry::default();
        for binding in builtin_component_bindings() {
            components
                .register_new(binding, ComponentSource::Builtin, &mut arena)
                .expect("built-in component registration must succeed");
        }
        let mut events = EventRegistry::default();
        for &schema in builtin_event_schemas() {
            events.register(schema, &mut arena);
        }

        Self {
            seed,
            tick_hz,
            fixed_dt,
            fixed_dt_f64,
            role,
            is_prediction_step: false,
            suppress_intent_outbound: false,
            tick: 0,
            rng: SplitMix64::new(seed),
            pool,
            arena,
            entities: EntityDirectory::default(),
            archetypes: ArchetypeStorage::new(),
            authored_baselines: AuthoredBaselineStore::default(),
            components,
            events,
            sound_ring: SoundEventRing::new(),
            tuners: TunerRegistry::default(),
            intents: IntentRegistry::default(),
            inputs: PlayerInputState::default(),
            scene_load_requested: false,
            commands: CommandBuffer::default(),
            host_systems: Vec::new(),
            logic_vtable: None,
            logic_generation: 0,
            schedule: SystemSchedule::default(),
            faulted_systems: FxHashSet::default(),
            trace: CausalTraceRing::default(),
            current_phase: None,
            current_domain: None,
            current_system_slug: SymbolId::EMPTY,
            despawn_stack: Vec::new(),
            sig_scratch: Vec::new(),
            trace_before_scratch: Vec::new(),
        }
    }

    /// Current logical presentation viewport `(width, height)` in UI points.
    #[inline]
    #[must_use]
    pub const fn viewport_size(&self) -> glam::Vec2 {
        self.inputs.presentation.viewport_size
    }

    /// Update the logical presentation viewport `(width, height)` in UI points (clamped >= 1x1).
    #[inline]
    pub fn set_viewport_size(&mut self, size: glam::Vec2) {
        if size.x.is_finite() && size.y.is_finite() {
            self.inputs.presentation.viewport_size =
                glam::Vec2::new(size.x.max(1.0), size.y.max(1.0));
        }
    }

    /// Current logical presentation cursor position `(x, y)` in UI points.
    #[inline]
    #[must_use]
    pub const fn cursor_position(&self) -> glam::Vec2 {
        self.inputs.presentation.cursor_position
    }

    /// Update the logical presentation cursor position `(x, y)` in UI points.
    #[inline]
    pub fn set_cursor_position(&mut self, pos: glam::Vec2) {
        if pos.x.is_finite() && pos.y.is_finite() {
            self.inputs.presentation.cursor_position = pos;
        }
    }

    /// Current smoothed wall-clock frame time in milliseconds.
    #[inline]
    #[must_use]
    pub const fn frame_time_ms(&self) -> f32 {
        self.inputs.presentation.frame_time_ms
    }

    /// Update the smoothed wall-clock frame time in milliseconds.
    #[inline]
    pub fn set_frame_time_ms(&mut self, ms: f32) {
        if ms.is_finite() && ms > 0.0 {
            self.inputs.presentation.frame_time_ms = ms;
        }
    }

    #[inline]
    #[must_use]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    #[inline]
    #[must_use]
    pub fn tick_hz(&self) -> u32 {
        self.tick_hz
    }

    #[inline]
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    #[inline]
    #[must_use]
    pub fn role(&self) -> SimRole {
        self.role
    }

    /// Menus can stop the standalone simulation while still accepting input.
    #[must_use]
    pub fn gameplay_paused(&self) -> bool {
        if self.role != SimRole::Standalone {
            return false;
        }
        use mycelium_api::GameplayPause;
        let Some(id) = self.component_id_by_slug(GameplayPause::SCHEMA.slug) else {
            return false;
        };
        let mut paused = false;
        self.for_each_read_pages(&[id], &[], &mut |_, cols| {
            paused |= cols[0]
                .as_chunks::<{ GameplayPause::SCHEMA.size }>()
                .0
                .iter()
                .any(|bytes| GameplayPause::read_component_bytes(bytes).active);
        });
        paused
    }

    #[inline]
    #[must_use]
    pub fn is_prediction_step(&self) -> bool {
        self.is_prediction_step
    }

    pub fn set_prediction_step(&mut self, prediction: bool) {
        self.is_prediction_step = prediction;
    }

    pub fn set_suppress_intent_outbound(&mut self, suppress: bool) {
        self.suppress_intent_outbound = suppress;
    }

    #[inline]
    #[must_use]
    pub fn logic_generation(&self) -> u64 {
        self.logic_generation
    }

    #[must_use]
    pub fn faulted_systems(&self) -> &FxHashSet<String> {
        &self.faulted_systems
    }

    #[must_use]
    pub fn page_pool(&self) -> &PagePool {
        &self.pool
    }

    #[must_use]
    pub fn arena(&self) -> &Arena {
        &self.arena
    }

    pub fn arena_mut(&mut self) -> &mut Arena {
        &mut self.arena
    }

    #[must_use]
    pub fn entities(&self) -> &EntityDirectory {
        &self.entities
    }

    #[must_use]
    pub fn archetypes(&self) -> &ArchetypeStorage {
        &self.archetypes
    }

    #[must_use]
    pub fn components(&self) -> &ComponentRegistry {
        &self.components
    }

    #[must_use]
    pub fn events(&self) -> &EventRegistry {
        &self.events
    }

    /// Latest sequence cursor of the non-destructive [`SoundEventRing`] (`CAP-4`, `CAP-5`).
    #[inline]
    #[must_use]
    pub fn sound_head_seq(&self) -> u64 {
        self.sound_ring.head_seq()
    }

    /// Visit all [`mycelium_api::PlaySoundEvent`] entries pushed after `after_seq` with zero allocations.
    pub fn read_sounds_since(
        &self,
        after_seq: u64,
        visit: impl FnMut(mycelium_api::PlaySoundEvent),
    ) -> u64 {
        self.sound_ring.read_since(after_seq, visit)
    }

    /// Enqueue a server-authoritative sound cue received over the network on a client (`CAP-4`).
    pub fn push_replicated_sound(&mut self, mut ev: mycelium_api::PlaySoundEvent) {
        ev.replicated = false;
        if !ev.clip.is_none() {
            self.sound_ring.push(ev);
        }
    }

    #[must_use]
    pub fn tuners(&self) -> &TunerRegistry {
        &self.tuners
    }

    #[must_use]
    pub fn trace(&self) -> &CausalTraceRing {
        &self.trace
    }

    pub fn trace_mut(&mut self) -> &mut CausalTraceRing {
        &mut self.trace
    }

    /// Register an engine subsystem (e.g. physics/world in Phase 2) into the deterministic schedule.
    pub fn register_host_system(&mut self, desc: SystemDescriptor) -> Result<(), String> {
        self.host_systems.push(desc);
        let logic_systems = self.logic_vtable.map_or(&[][..], |v| v.systems);
        self.schedule = SystemSchedule::build(&self.host_systems, logic_systems, &mut self.arena)?;
        Ok(())
    }

    /// Apply or hot-swap a gameplay [`LogicVTable`] at a tick boundary with 3-way schema migration (`HOT-3`).
    pub fn apply_logic_module(
        &mut self,
        vtable: &'static LogicVTable,
    ) -> Result<MigrationReport, String> {
        self.apply_logic_module_with_authored(vtable, |_, _, _| None)
    }

    /// Apply or hot-swap a gameplay [`LogicVTable`] at a tick boundary, resolving optional new
    /// authored prefab baseline bytes per `(EntityId, LineageId, &SchemaDescriptor)` (`HOT-3`, `D-8`).
    pub fn apply_logic_module_with_authored<F>(
        &mut self,
        module: &'static LogicVTable,
        mut resolve_new_authored: F,
    ) -> Result<MigrationReport, String>
    where
        F: FnMut(EntityId, LineageId, &SchemaDescriptor) -> Option<Vec<u8>>,
    {
        let report = apply_logic_module_impl(
            module,
            self.tick,
            &mut self.logic_generation,
            &self.pool,
            &mut self.arena,
            &mut self.entities,
            &mut self.archetypes,
            &mut self.authored_baselines,
            &mut self.components,
            &mut self.events,
            &mut self.tuners,
            &mut self.intents,
            &self.host_systems,
            &mut self.schedule,
            &mut self.faulted_systems,
            &mut self.trace,
            &mut resolve_new_authored,
        )?;
        self.logic_vtable = Some(module);
        Ok(report)
    }

    /// Zero-overhead deterministic fixed simulation step (release / headless forks, `ECS-10`, `ARCH-4`).
    pub fn step(&mut self) {
        let empty = EmptySpatialNavBackend::default();
        self.step_with_backends(&empty, &empty);
    }

    /// Zero-overhead deterministic fixed simulation step exposing `spatial` and `nav` via `SystemCtx`
    /// (`ECS-10`, `PHYS-3`, `NAV-3`, `ARCH-4`).
    pub fn step_with_backends(
        &mut self,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) {
        let paused = self.gameplay_paused();
        self.tick += 1;
        self.scene_load_requested = false;
        self.events.begin_step();
        self.intents.begin_step();

        for phase in PHASES {
            let phase_idx = phase as usize;
            let len = self.schedule.phases[phase_idx].len();
            for sys_idx in 0..len {
                let sys = self.schedule.phases[phase_idx][sys_idx];
                if (paused && sys.domain != SystemDomain::Presentation)
                    || !sys.domain.runs_in_role(self.role, self.is_prediction_step)
                {
                    continue;
                }
                if self.faulted_systems.contains(sys.slug) {
                    continue;
                }
                self.current_phase = Some(phase);
                self.current_domain = Some(sys.domain);
                self.current_system_slug = sys.slug_sym;
                let mut host = HostWithBackends::new(self, spatial, nav);
                let mut ctx = SystemCtx::new(&mut host);
                (sys.run)(&mut ctx);
            }
            self.current_domain = None;
            self.flush_commands();
            self.events.advance_phase(phase);
        }

        self.intents.end_step();
        self.inputs.finish_step();
        self.current_phase = None;
        self.current_domain = None;
        self.current_system_slug = SymbolId::EMPTY;
    }

    /// Transactional fixed step with `<100 µs` CoW pre-tick snapshot and per-system `catch_unwind` rollback (`HOT-4`).
    pub fn step_transactional(&mut self) -> StepOutcome {
        let empty = EmptySpatialNavBackend::default();
        self.step_transactional_with_backends(&empty, &empty)
    }

    /// Transactional fixed step exposing `spatial` and `nav` via `SystemCtx`, with CoW pre-tick
    /// snapshot and per-system `catch_unwind` rollback (`HOT-4`, `PHYS-3`, `NAV-3`).
    pub fn step_transactional_with_backends(
        &mut self,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
    ) -> StepOutcome {
        let pre_tick = self.snapshot();
        let paused = self.gameplay_paused();
        self.tick += 1;
        self.scene_load_requested = false;
        self.events.begin_step();
        self.intents.begin_step();

        for phase in PHASES {
            let phase_idx = phase as usize;
            let len = self.schedule.phases[phase_idx].len();
            for sys_idx in 0..len {
                let sys = self.schedule.phases[phase_idx][sys_idx];
                if (paused && sys.domain != SystemDomain::Presentation)
                    || !sys.domain.runs_in_role(self.role, self.is_prediction_step)
                {
                    continue;
                }
                if self.faulted_systems.contains(sys.slug) {
                    continue;
                }
                self.current_phase = Some(phase);
                self.current_domain = Some(sys.domain);
                self.current_system_slug = sys.slug_sym;
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut host = HostWithBackends::new(self, spatial, nav);
                    let mut ctx = SystemCtx::new(&mut host);
                    (sys.run)(&mut ctx);
                }));
                if let Err(payload) = res {
                    let message = extract_panic_message(&payload);
                    self.restore_snapshot(&pre_tick);
                    self.faulted_systems.insert(sys.slug.to_string());
                    let sys_sym = self.arena.intern_symbol(sys.slug);
                    self.trace.record_with_detail(
                        pre_tick.tick + 1,
                        Some(phase),
                        TraceKind::SystemPanicked,
                        sys_sym,
                        None,
                        SymbolId::EMPTY,
                        Some(message.clone()),
                    );
                    return StepOutcome::Panicked {
                        system_slug: sys.slug.to_string(),
                        message,
                    };
                }
            }
            self.current_domain = None;
            self.flush_commands();
            self.events.advance_phase(phase);
        }

        self.intents.end_step();
        self.inputs.finish_step();
        self.current_phase = None;
        self.current_domain = None;
        self.current_system_slug = SymbolId::EMPTY;
        StepOutcome::Ok { tick: self.tick }
    }

    /// Take a `<100 µs` CoW [`WorldSnapshot`] (`ECS-8`).
    #[must_use]
    pub fn snapshot(&self) -> WorldSnapshot {
        WorldSnapshot {
            tick: self.tick,
            rng: self.rng,
            entities: self.entities.clone(),
            archetypes: self.archetypes.clone(),
            authored_baselines: self.authored_baselines.clone(),
            arena: self.arena.clone(),
            components: self.components.clone(),
            events: self.events.clone(),
            sound_ring: self.sound_ring.clone(),
            tuners: self.tuners.clone(),
            intents: self.intents.clone(),
            inputs: self.inputs.clone(),
        }
    }

    /// Restore world state from a [`WorldSnapshot`] in `O(pages)`.
    pub fn restore_snapshot(&mut self, snap: &WorldSnapshot) {
        self.scene_load_requested = false;
        self.tick = snap.tick;
        self.rng = snap.rng;
        self.entities = snap.entities.clone();
        self.archetypes = snap.archetypes.clone();
        self.authored_baselines = snap.authored_baselines.clone();
        self.arena = snap.arena.clone();
        self.components = snap.components.clone();
        self.events = snap.events.clone();
        self.sound_ring = snap.sound_ring.clone();
        self.tuners = snap.tuners.clone();
        self.intents = snap.intents.clone();
        self.inputs = snap.inputs.clone();
        self.commands.clear();
        self.despawn_stack.clear();
        self.sig_scratch.clear();
        self.trace_before_scratch.clear();
        self.current_phase = None;
        self.current_domain = None;
        self.current_system_slug = SymbolId::EMPTY;
    }

    /// Clone into an independent `Send + Sync` headless `World` in `<1 ms` using CoW 64 KiB pages (`ECS-8`).
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            seed: self.seed,
            tick_hz: self.tick_hz,
            fixed_dt: self.fixed_dt,
            fixed_dt_f64: self.fixed_dt_f64,
            role: self.role,
            is_prediction_step: self.is_prediction_step,
            suppress_intent_outbound: self.suppress_intent_outbound,
            tick: self.tick,
            rng: self.rng,
            pool: self.pool.clone(),
            arena: self.arena.clone(),
            entities: self.entities.clone(),
            archetypes: self.archetypes.clone(),
            authored_baselines: self.authored_baselines.clone(),
            components: self.components.clone(),
            events: self.events.clone(),
            sound_ring: self.sound_ring.clone(),
            tuners: self.tuners.clone(),
            intents: self.intents.clone(),
            inputs: self.inputs.clone(),
            scene_load_requested: false,
            commands: CommandBuffer::default(),
            host_systems: self.host_systems.clone(),
            logic_vtable: self.logic_vtable,
            logic_generation: self.logic_generation,
            schedule: self.schedule.clone(),
            faulted_systems: self.faulted_systems.clone(),
            trace: CausalTraceRing::new(self.trace.is_enabled()),
            current_phase: None,
            current_domain: None,
            current_system_slug: SymbolId::EMPTY,
            despawn_stack: Vec::new(),
            sig_scratch: Vec::new(),
            trace_before_scratch: Vec::new(),
        }
    }

    /// Compute the canonical platform-independent `BLAKE3` state digest (`ECS-9`).
    #[must_use]
    pub fn state_digest(&self) -> Digest {
        let mut hasher = StateHasher::new();
        hasher.u32(1);
        hasher.u64(self.tick);
        hasher.u64(self.rng.stream_seed());
        hasher.u64(self.rng.cursor());

        let mut live: Vec<(EntityId, EntitySlot)> = Vec::with_capacity(self.entities.live_count());
        self.entities.collect_live_sorted(&mut live);
        live.retain(|(id, slot)| {
            !id.is_local()
                && !slot
                    .flags
                    .contains(mycelium_schema::EntityFlags::LOCAL_ONLY)
        });
        hasher.length(live.len());

        for (entity, slot) in live {
            hasher.u64(entity.raw());
            hasher.u16(slot.flags.0);
            hasher.u32(slot.name.0);
            hasher.u32(slot.lineage.0);
            hasher.u64(slot.parent.map_or(0, EntityId::raw));

            let arch = &self.archetypes.archetypes[slot.archetype_id as usize];
            let page = &arch.pages[slot.page_idx as usize];
            hasher.length(arch.layout.digest_col_order.len());
            for &col_idx in &arch.layout.digest_col_order {
                let cid = arch.layout.columns[col_idx].component;
                let schema = self.components.schema(cid);
                let cell = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
                schema.hash_canonical_bytes(cell, &mut hasher);
            }
        }

        self.tuners.hash_canonical(&mut hasher);
        hasher.finish()
    }

    pub fn set_players(&mut self, players: &[u32]) {
        self.inputs.set_players(players);
    }

    #[must_use]
    pub fn player_actions(&self) -> &[crate::events::PlayerActionEntry] {
        &self.inputs.actions
    }

    pub fn set_player_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        self.inputs
            .set_action(player, fnv1a_64(action.as_bytes()), held, value);
    }

    #[must_use]
    pub fn player_aim(&self, player: u32) -> PlayerAim {
        self.inputs.player_aim(player)
    }

    pub fn set_player_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        self.inputs.set_aim(player, yaw, pitch);
    }

    pub fn add_player_aim_delta(
        &mut self,
        player: u32,
        delta_yaw: f32,
        delta_pitch: f32,
    ) -> PlayerAim {
        self.inputs.add_aim_delta(player, delta_yaw, delta_pitch)
    }

    pub fn seed_player_aim_baseline(&mut self, player: u32, yaw: f32, pitch: f32) {
        self.inputs.seed_aim_baseline(player, yaw, pitch);
    }

    #[must_use]
    pub fn scene_load_requested(&self) -> bool {
        self.scene_load_requested
    }

    #[must_use]
    pub fn pointer_capture_requested(&self) -> bool {
        self.inputs.pointer_capture_requested
    }

    pub fn set_pointer_capture_requested(&mut self, requested: bool) {
        self.inputs.pointer_capture_requested = requested;
    }

    pub fn remap_local_player(&mut self, from: u32, to: u32) {
        self.inputs.remap_player(from, to);
    }

    pub fn apply_network_player_input(
        &mut self,
        player: u32,
        yaw_rad: f32,
        pitch_rad: f32,
        actions: impl Iterator<Item = (u64, bool, f32)>,
    ) {
        self.inputs
            .apply_network_player_input(player, yaw_rad, pitch_rad, actions);
    }

    #[must_use]
    pub fn capture_action_frame(&self, tick: u64) -> PlayerActionFrame {
        self.inputs.capture_frame(tick)
    }

    pub fn apply_action_frame(&mut self, frame: &PlayerActionFrame) {
        self.inputs.apply_frame(frame);
    }

    #[must_use]
    pub fn get_component<C: Component>(&self, entity: EntityId) -> Option<C> {
        let cid = self.components.id_by_slug(C::SCHEMA.slug)?;
        let sz = core::mem::size_of::<C>();
        let mut stack = [0u8; 512];
        if sz <= stack.len() {
            if self.read_component_raw(entity, cid, &mut stack[..sz]) {
                Some(C::read_component_bytes(&stack[..sz]))
            } else {
                None
            }
        } else {
            let mut heap = vec![0u8; sz];
            if self.read_component_raw(entity, cid, &mut heap) {
                Some(C::read_component_bytes(&heap))
            } else {
                None
            }
        }
    }

    pub fn insert_component<C: Component>(
        &mut self,
        entity: EntityId,
        value: C,
    ) -> Result<(), String> {
        let cid = self
            .components
            .id_by_slug(C::SCHEMA.slug)
            .ok_or_else(|| format!("unregistered component `{}`", C::SCHEMA.slug))?;
        C::bind_id(cid);
        let mut buf = vec![0u8; C::SCHEMA.size];
        value.write_component_bytes(&mut buf);
        self.insert_raw(entity, cid, &buf)
    }

    pub fn insert_authored_component<C: Component>(
        &mut self,
        entity: EntityId,
        value: C,
    ) -> Result<(), String> {
        let cid = self
            .components
            .id_by_slug(C::SCHEMA.slug)
            .ok_or_else(|| format!("unregistered component `{}`", C::SCHEMA.slug))?;
        C::bind_id(cid);
        let mut buf = vec![0u8; C::SCHEMA.size];
        value.write_component_bytes(&mut buf);
        self.insert_authored_raw(entity, cid, &buf)
    }

    pub fn set_tuner<T: Tune>(&mut self, value: T) {
        self.tuners.register_or_migrate(T::SCHEMA);
        let mut buf = vec![0u8; T::SCHEMA.size];
        value.write_tune_bytes(&mut buf);
        self.tuners.write_raw(T::SCHEMA.slug_hash, &buf);
    }

    #[must_use]
    pub fn get_tuner<T: Tune>(&self) -> T {
        let mut buf = vec![0u8; T::SCHEMA.size];
        if self.tuners.read_raw(T::SCHEMA.slug_hash, &mut buf) {
            T::read_tune_bytes(&buf)
        } else {
            T::default()
        }
    }
}

fn extract_panic_message(payload: &Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}
