//! Tick-boundary 3-way schema & archetype migration for `apply_logic_module` (`HOT-3`, `D-8`).

use mycelium_api::{ComponentBinding, LogicModuleHeader, LogicVTable};
use mycelium_schema::{ComponentId, EntityId, LineageId, MigrationPlan, SchemaDescriptor};
use rustc_hash::FxHashSet;

use crate::archetype::{Archetype, ArchetypeLayout};
use crate::arena::Arena;
use crate::entity::EntityDirectory;
use crate::events::{EventRegistry, TunerRegistry};
use crate::net_support::IntentRegistry;
use crate::page::PagePool;
use crate::query::{ArchetypeStorage, AuthoredBaselineStore};
use crate::schedule::{ComponentRegistry, ComponentSource, MigrationReport, SystemSchedule};
use crate::trace::{CausalTraceRing, TraceKind};

/// Callback querying any authored prefab baseline bytes for a newly added component field (`HOT-3`).
pub type AuthoredLookupFn<'a> =
    dyn FnMut(EntityId, LineageId, &SchemaDescriptor) -> Option<Vec<u8>> + 'a;

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_logic_module_impl(
    vtable: &'static LogicVTable,
    tick: u64,
    logic_generation: &mut u64,
    pool: &PagePool,
    arena: &mut Arena,
    entities: &mut EntityDirectory,
    archetypes: &mut ArchetypeStorage,
    authored_baselines: &mut AuthoredBaselineStore,
    components: &mut ComponentRegistry,
    events: &mut EventRegistry,
    tuners: &mut TunerRegistry,
    intents: &mut IntentRegistry,
    host_systems: &[mycelium_api::SystemDescriptor],
    schedule: &mut SystemSchedule,
    faulted_systems: &mut FxHashSet<String>,
    trace: &mut CausalTraceRing,
    resolve_new_authored: &mut AuthoredLookupFn<'_>,
) -> Result<MigrationReport, String> {
    vtable
        .header
        .verify_compatible(&LogicModuleHeader::current())?;

    // Validate new system DAG before mutating world state.
    let new_schedule = SystemSchedule::build(host_systems, vtable.systems, arena)?;

    let mut report = MigrationReport {
        generation: *logic_generation + 1,
        ..Default::default()
    };

    let mut incoming_slugs: FxHashSet<&'static str> = FxHashSet::default();
    for binding in vtable.components {
        if !incoming_slugs.insert(binding.schema.slug) {
            return Err(format!(
                "duplicate component slug `{}` in LogicVTable",
                binding.schema.slug
            ));
        }
    }

    // 1. Detach components that were previously registered by game-logic and are now removed.
    let removed_ids: Vec<(ComponentId, String)> = components
        .entries
        .iter()
        .filter(|e| {
            e.active
                && e.source == ComponentSource::Logic
                && !incoming_slugs.contains(e.schema.slug)
        })
        .map(|e| (e.id, e.schema.slug.to_string()))
        .collect();

    for (cid, slug) in removed_ids {
        let detached = detach_component_globally(cid, tick, pool, entities, archetypes, components);
        authored_baselines.remove_all_for_component(cid);
        components.entries[cid.0 as usize].active = false;
        report.removed_components.push(slug.clone());
        report.notices.push(format!(
            "component `{slug}` removed in logic module; detached from {detached} entities"
        ));
    }

    // 2. Register new components or migrate existing ones whose `layout_hash` changed.
    for binding in vtable.components {
        apply_component_binding(
            binding,
            tick,
            pool,
            arena,
            entities,
            archetypes,
            authored_baselines,
            components,
            &mut report,
            resolve_new_authored,
        )?;
    }

    // 3. Register events and register/migrate tuners.
    for &ev in vtable.events {
        events.register(ev, arena);
    }
    for &tuner in vtable.tuners {
        let notices = tuners.register_or_migrate(tuner);
        report.notices.extend(notices);
    }
    for &intent in vtable.intents {
        intents.register(intent);
    }

    // 4. Commit schedule, increment generation, clear panic quarantines, and trace swap.
    *logic_generation = report.generation;
    *schedule = new_schedule;
    faulted_systems.clear();

    let summary = format!(
        "gen={} added={} migrated={} removed={}",
        report.generation,
        report.added_components.len(),
        report.migrated_components.len(),
        report.removed_components.len()
    );
    let mod_sym = arena.intern_symbol("logic_module");
    trace.record_with_detail(
        tick,
        None,
        TraceKind::LogicSwapped,
        mod_sym,
        None,
        mod_sym,
        Some(summary),
    );

    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn apply_component_binding(
    binding: &ComponentBinding,
    tick: u64,
    pool: &PagePool,
    arena: &mut Arena,
    entities: &mut EntityDirectory,
    archetypes: &mut ArchetypeStorage,
    authored_baselines: &mut AuthoredBaselineStore,
    components: &mut ComponentRegistry,
    report: &mut MigrationReport,
    resolve_new_authored: &mut AuthoredLookupFn<'_>,
) -> Result<(), String> {
    let slug = binding.schema.slug;
    let hash = binding.schema.slug_hash;
    let new_layout_hash = binding.schema.layout_hash();

    if let Some(&existing_id) = components.by_hash.get(&hash) {
        let existing = &components.entries[existing_id.0 as usize];
        if existing.schema.slug != slug {
            return Err(format!(
                "component slug hash collision between `{}` and `{slug}` ({hash:#x})",
                existing.schema.slug
            ));
        }

        if !existing.active {
            // Re-activate retired slot cleanly.
            let sym = arena.intern_symbol(slug);
            let entry = &mut components.entries[existing_id.0 as usize];
            entry.schema = binding.schema;
            entry.layout_hash = new_layout_hash;
            entry.source = ComponentSource::Logic;
            entry.symbol = sym;
            entry.active = true;
            (binding.bind_id)(existing_id);
            report.added_components.push(slug.to_string());
            return Ok(());
        }

        if existing.layout_hash == new_layout_hash {
            components.entries[existing_id.0 as usize].schema = binding.schema;
            (binding.bind_id)(existing_id);
            report.unchanged_components.push(slug.to_string());
            return Ok(());
        }

        let old_schema = existing.schema;
        let plan = MigrationPlan::compute(&old_schema, &binding.schema);
        report.notices.extend(plan.notices.iter().cloned());

        components.entries[existing_id.0 as usize].schema = binding.schema;
        components.entries[existing_id.0 as usize].layout_hash = new_layout_hash;

        migrate_component_in_archetypes(
            existing_id,
            &binding.schema,
            &plan,
            tick,
            pool,
            entities,
            archetypes,
            authored_baselines,
            components,
            resolve_new_authored,
        );

        (binding.bind_id)(existing_id);
        report.migrated_components.push(slug.to_string());
        Ok(())
    } else {
        components.register_new(binding, ComponentSource::Logic, arena)?;
        report.added_components.push(slug.to_string());
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn migrate_component_in_archetypes(
    cid: ComponentId,
    new_schema: &SchemaDescriptor,
    plan: &MigrationPlan,
    tick: u64,
    pool: &PagePool,
    entities: &mut EntityDirectory,
    archetypes: &mut ArchetypeStorage,
    authored_baselines: &mut AuthoredBaselineStore,
    components: &ComponentRegistry,
    resolve_new_authored: &mut AuthoredLookupFn<'_>,
) {
    let mut migrated_live = vec![0u8; plan.new_size];
    let mut migrated_auth = vec![0u8; plan.new_size];

    for arch_idx in 0..archetypes.archetypes.len() {
        let Some(target_col) = archetypes.archetypes[arch_idx].layout.column_index(cid) else {
            continue;
        };
        let old_arch = &mut archetypes.archetypes[arch_idx];
        let old_layout = old_arch.layout.clone();
        let schemas: Vec<_> = old_layout
            .signature
            .iter()
            .map(|&c| components.schema(c))
            .collect();
        let new_layout = ArchetypeLayout::compute(&old_layout.signature, &schemas);
        let mut new_arch = Archetype::new(old_arch.id, new_layout);

        for old_page in &old_arch.pages {
            for row in 0..old_page.len {
                let entity = old_page.entities[row];
                let lineage = entities
                    .get(entity)
                    .map_or(LineageId::DYNAMIC, |s| s.lineage);
                let (new_p, new_r) = new_arch.allocate_row(entity, pool, tick);
                for col_idx in 0..old_layout.columns.len() {
                    if col_idx == target_col {
                        let old_live = old_page.read_cell(&old_layout, col_idx, row);
                        let old_auth = authored_baselines.get(entity, cid);
                        let resolved_new_auth = resolve_new_authored(entity, lineage, new_schema)
                            .filter(|bytes| bytes.len() == plan.new_size);
                        let new_auth = resolved_new_auth.as_deref();
                        plan.migrate_row(old_live, old_auth, new_auth, &mut migrated_live);
                        new_arch.pages[new_p as usize].write_cell(
                            &new_arch.layout,
                            col_idx,
                            new_r as usize,
                            &migrated_live,
                            pool,
                            tick,
                        );
                        if let Some(na) = new_auth {
                            authored_baselines.set(entity, cid, na);
                        } else if let Some(oa) = old_auth {
                            plan.migrate_row(oa, Some(oa), None, &mut migrated_auth);
                            authored_baselines.set(entity, cid, &migrated_auth);
                        }
                    } else {
                        let cell = old_page.read_cell(&old_layout, col_idx, row);
                        new_arch.pages[new_p as usize].write_cell(
                            &new_arch.layout,
                            col_idx,
                            new_r as usize,
                            cell,
                            pool,
                            tick,
                        );
                    }
                }
                entities.set_location(entity, new_arch.id, new_p, new_r);
            }
        }

        old_arch.release_pages(pool);
        *old_arch = new_arch;
    }
}

fn detach_component_globally(
    cid: ComponentId,
    tick: u64,
    pool: &PagePool,
    entities: &mut EntityDirectory,
    archetypes: &mut ArchetypeStorage,
    components: &ComponentRegistry,
) -> usize {
    let mut detached_count = 0usize;
    let affected: Vec<u32> = archetypes
        .archetypes
        .iter()
        .filter(|a| !a.pages.is_empty() && a.layout.column_index(cid).is_some())
        .map(|a| a.id)
        .collect();

    for old_id in affected {
        let old_layout = archetypes.archetypes[old_id as usize].layout.clone();
        let new_sig: Vec<ComponentId> = old_layout
            .signature
            .iter()
            .copied()
            .filter(|&c| c != cid)
            .collect();
        let target_id = archetypes.get_or_create_archetype(&new_sig, |c| components.schema(c));

        let mut old_arch = std::mem::replace(
            &mut archetypes.archetypes[old_id as usize],
            Archetype::new(old_id, (*old_layout).clone()),
        );
        let target_arch = &mut archetypes.archetypes[target_id as usize];
        for page in &old_arch.pages {
            for row in 0..page.len {
                let entity = page.entities[row];
                let (new_p, new_r) = target_arch.allocate_row(entity, pool, tick);
                let mut dst_col = 0usize;
                for (src_col, col_layout) in old_layout.columns.iter().enumerate() {
                    if col_layout.component == cid {
                        continue;
                    }
                    let cell = page.read_cell(&old_layout, src_col, row);
                    target_arch.pages[new_p as usize].write_cell(
                        &target_arch.layout,
                        dst_col,
                        new_r as usize,
                        cell,
                        pool,
                        tick,
                    );
                    dst_col += 1;
                }
                entities.set_location(entity, target_id, new_p, new_r);
                detached_count += 1;
            }
        }
        old_arch.release_pages(pool);
    }

    detached_count
}
