//! Component schema registry, topological `SystemPhase` scheduler, and migration report (`ECS-4`, `ECS-5`, `ECS-10`, `HOT-3`).

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use mycelium_api::{ComponentBinding, SystemCtx, SystemDescriptor, SystemDomain, SystemPhase};
use mycelium_schema::{ComponentId, SchemaDescriptor, SchemaInfo, SymbolId, fnv1a_64};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::arena::Arena;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentSource {
    Builtin,
    Logic,
}

#[derive(Clone, Debug)]
pub struct ComponentEntry {
    pub id: ComponentId,
    pub schema: SchemaDescriptor,
    pub layout_hash: [u8; 32],
    pub source: ComponentSource,
    pub symbol: SymbolId,
    pub active: bool,
}

/// Dense `ComponentId` (`u16`) registry shared CoW across snapshots and forks (`ECS-5`).
#[derive(Clone, Debug, Default)]
pub struct ComponentRegistry {
    pub entries: Vec<ComponentEntry>,
    pub by_hash: Arc<FxHashMap<u64, ComponentId>>,
}

impl ComponentRegistry {
    pub fn register_new(
        &mut self,
        binding: &ComponentBinding,
        source: ComponentSource,
        arena: &mut Arena,
    ) -> Result<ComponentId, String> {
        let slug = binding.schema.slug;
        let hash = binding.schema.slug_hash;
        if let Some(&existing_id) = self.by_hash.get(&hash) {
            let existing = &self.entries[existing_id.0 as usize];
            if existing.schema.slug != slug {
                return Err(format!(
                    "component slug hash collision between `{}` and `{}` ({hash:#x})",
                    existing.schema.slug, slug
                ));
            }
            if existing.active {
                return Ok(existing_id);
            }
        }

        let raw_id = u16::try_from(self.entries.len())
            .map_err(|_| "exceeded maximum 65,534 registered components".to_string())?;
        if raw_id == ComponentId::UNBOUND.0 {
            return Err("exceeded maximum 65,534 registered components".into());
        }
        let cid = ComponentId(raw_id);
        let sym = arena.intern_symbol(slug);
        let layout_hash = binding.schema.layout_hash();
        self.entries.push(ComponentEntry {
            id: cid,
            schema: binding.schema,
            layout_hash,
            source,
            symbol: sym,
            active: true,
        });
        Arc::make_mut(&mut self.by_hash).insert(hash, cid);
        (binding.bind_id)(cid);
        Ok(cid)
    }

    #[inline]
    #[must_use]
    pub fn id_by_slug(&self, slug: &str) -> Option<ComponentId> {
        let hash = fnv1a_64(slug.as_bytes());
        let &cid = self.by_hash.get(&hash)?;
        let entry = self.entries.get(cid.0 as usize)?;
        (entry.active && entry.schema.slug == slug).then_some(cid)
    }

    #[inline]
    #[must_use]
    pub fn get(&self, id: ComponentId) -> Option<&ComponentEntry> {
        self.entries.get(id.0 as usize).filter(|e| e.active)
    }

    #[inline]
    #[must_use]
    pub fn schema(&self, id: ComponentId) -> &SchemaDescriptor {
        &self.entries[id.0 as usize].schema
    }

    #[must_use]
    pub fn infos(&self) -> Vec<SchemaInfo> {
        self.entries
            .iter()
            .filter(|e| e.active)
            .map(|e| e.schema.to_info())
            .collect()
    }
}

/// Summary returned by `World::apply_logic_module` describing schema diffs and migrations (`HOT-3`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationReport {
    pub generation: u64,
    pub added_components: Vec<String>,
    pub migrated_components: Vec<String>,
    pub unchanged_components: Vec<String>,
    pub removed_components: Vec<String>,
    pub notices: Vec<String>,
}

/// Compiled system entry in one phase of [`SystemSchedule`].
#[derive(Clone, Copy, Debug)]
pub struct ScheduledSystem {
    pub slug: &'static str,
    pub slug_sym: SymbolId,
    pub phase: SystemPhase,
    pub domain: SystemDomain,
    pub run: fn(&mut SystemCtx<'_>),
}

/// Cached deterministic topological schedule across the 4 [`SystemPhase`]s (`ECS-10`).
#[derive(Clone, Debug, Default)]
pub struct SystemSchedule {
    pub phases: [Vec<ScheduledSystem>; 4],
}

impl SystemSchedule {
    /// Build a deterministic topological schedule across all 4 phases (`ECS-10`).
    ///
    /// Ties are broken alphabetically by `slug`. Returns `Err` on duplicate slugs in a phase
    /// or dependency cycles.
    pub fn build(
        host_systems: &[SystemDescriptor],
        logic_systems: &[SystemDescriptor],
        arena: &mut Arena,
    ) -> Result<Self, String> {
        let mut by_phase: [Vec<SystemDescriptor>; 4] = Default::default();
        for &sys in host_systems.iter().chain(logic_systems.iter()) {
            by_phase[sys.phase as usize].push(sys);
        }

        let mut phases: [Vec<ScheduledSystem>; 4] = Default::default();
        for (phase_idx, list) in by_phase.into_iter().enumerate() {
            phases[phase_idx] = sort_phase_systems(&list, arena)?;
        }
        Ok(Self { phases })
    }
}

fn sort_phase_systems(
    systems: &[SystemDescriptor],
    arena: &mut Arena,
) -> Result<Vec<ScheduledSystem>, String> {
    let n = systems.len();
    if n == 0 {
        return Ok(Vec::new());
    }

    let mut slug_to_idx: FxHashMap<&'static str, usize> = FxHashMap::default();
    for (idx, sys) in systems.iter().enumerate() {
        if slug_to_idx.insert(sys.slug, idx).is_some() {
            return Err(format!(
                "duplicate system slug `{}` in phase {:?}",
                sys.slug, sys.phase
            ));
        }
    }

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree = vec![0usize; n];

    for (idx, sys) in systems.iter().enumerate() {
        for &target in sys.before {
            if let Some(&t_idx) = slug_to_idx.get(target) {
                if t_idx == idx {
                    return Err(format!(
                        "system `{}` cannot list itself in `before`",
                        sys.slug
                    ));
                }
                if !adj[idx].contains(&t_idx) {
                    adj[idx].push(t_idx);
                    in_degree[t_idx] += 1;
                }
            }
        }
        for &dep in sys.after {
            if let Some(&d_idx) = slug_to_idx.get(dep) {
                if d_idx == idx {
                    return Err(format!(
                        "system `{}` cannot list itself in `after`",
                        sys.slug
                    ));
                }
                if !adj[d_idx].contains(&idx) {
                    adj[d_idx].push(idx);
                    in_degree[idx] += 1;
                }
            }
        }
    }

    let mut ready: BinaryHeap<Reverse<(&'static str, usize)>> = BinaryHeap::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse((systems[idx].slug, idx)));
        }
    }

    let mut sorted = Vec::with_capacity(n);
    while let Some(Reverse((_, idx))) = ready.pop() {
        let sys = systems[idx];
        sorted.push(ScheduledSystem {
            slug: sys.slug,
            slug_sym: arena.intern_symbol(sys.slug),
            phase: sys.phase,
            domain: sys.domain,
            run: sys.run,
        });
        for &next in &adj[idx] {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                ready.push(Reverse((systems[next].slug, next)));
            }
        }
    }

    if sorted.len() != n {
        return Err(format!(
            "dependency cycle detected in {:?} phase systems",
            systems[0].phase
        ));
    }

    Ok(sorted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_: &mut SystemCtx<'_>) {}

    #[test]
    fn topological_sort_respects_edges_and_breaks_ties_alphabetically() {
        let mut arena = Arena::default();
        let sys = [
            SystemDescriptor::new("zeta", noop),
            SystemDescriptor::new("alpha", noop).after(&["zeta"]),
            SystemDescriptor::new("beta", noop),
            SystemDescriptor::new("gamma", noop).before(&["beta"]),
        ];
        let schedule = SystemSchedule::build(&[], &sys, &mut arena).expect("valid DAG");
        let slugs: Vec<&str> = schedule.phases[SystemPhase::Gameplay as usize]
            .iter()
            .map(|s| s.slug)
            .collect();
        // Ready initially: gamma, zeta (beta waits on gamma; alpha waits on zeta).
        // Alphabetically: gamma -> unlocks beta; now ready: beta, zeta -> beta -> zeta -> alpha.
        assert_eq!(slugs, vec!["gamma", "beta", "zeta", "alpha"]);
    }

    #[test]
    fn topological_sort_rejects_cycles() {
        let mut arena = Arena::default();
        let sys = [
            SystemDescriptor::new("a", noop).after(&["b"]),
            SystemDescriptor::new("b", noop).after(&["a"]),
        ];
        assert!(SystemSchedule::build(&[], &sys, &mut arena).is_err());
    }
}
