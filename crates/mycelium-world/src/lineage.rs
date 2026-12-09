//! Provenance registry mapping `LineageId` <-> `LineageRecord` (`WORLD-5`, `D-12`).

use mycelium_schema::{ChunkCoord, LineageId};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Exact authoring or procedural origin of an entity, static prop, or chunk surface (`WORLD-5`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OriginKind {
    /// Imperatively spawned gameplay entity without authored or procgen provenance.
    #[default]
    Dynamic,
    /// Instantiated from a `.prefab.ron` node (`key_path` identifies the node within the prefab).
    Prefab {
        file: String,
        prefab_slug: String,
        key_path: String,
    },
    /// Instantiated or modified by a `.region.ron` spatial stamp.
    RegionStamp {
        file: String,
        region_slug: String,
        stamp_key: String,
        target: String,
    },
    /// Emitted deterministically by a Layer-0 `ProcGenDescriptor` stage.
    ProcGen {
        stage_slug: String,
        chunk: ChunkCoord,
        rule_tag: String,
        instance_seed: u64,
    },
}

/// Complete provenance entry stored in [`LineageTable`] (`WORLD-5`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageRecord {
    pub id: LineageId,
    pub origin: OriginKind,
}

/// Host provenance table mapping dense `LineageId` handles to deduplicated [`LineageRecord`]s (`WORLD-5`).
#[derive(Clone, Debug)]
pub struct LineageTable {
    records: Vec<LineageRecord>,
    dedup: FxHashMap<OriginKind, LineageId>,
}

impl Default for LineageTable {
    fn default() -> Self {
        Self::new()
    }
}

impl LineageTable {
    /// Create a new table pre-seeded with `LineageId::DYNAMIC` (`0`) -> `OriginKind::Dynamic`.
    #[must_use]
    pub fn new() -> Self {
        let mut dedup = FxHashMap::default();
        dedup.insert(OriginKind::Dynamic, LineageId::DYNAMIC);
        let records = vec![LineageRecord {
            id: LineageId::DYNAMIC,
            origin: OriginKind::Dynamic,
        }];
        Self { records, dedup }
    }

    /// Register `origin` (or return the existing deduplicated `LineageId`).
    pub fn register(&mut self, origin: OriginKind) -> LineageId {
        if let Some(&id) = self.dedup.get(&origin) {
            return id;
        }
        let raw =
            u32::try_from(self.records.len()).expect("LineageTable exceeded u32::MAX entries");
        let id = LineageId(raw);
        self.records.push(LineageRecord {
            id,
            origin: origin.clone(),
        });
        self.dedup.insert(origin, id);
        id
    }

    /// Look up the full [`LineageRecord`] for `id`.
    #[inline]
    #[must_use]
    pub fn get(&self, id: LineageId) -> Option<&LineageRecord> {
        self.records.get(id.0 as usize)
    }

    /// Look up the [`OriginKind`] for `id`.
    #[inline]
    #[must_use]
    pub fn origin(&self, id: LineageId) -> Option<&OriginKind> {
        self.get(id).map(|r| &r.origin)
    }

    /// Total number of registered lineage records (including `LineageId::DYNAMIC`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Always `false` for a constructed table since `LineageId::DYNAMIC` is always present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Iterate all registered [`LineageRecord`]s in ID order.
    pub fn iter(&self) -> std::slice::Iter<'_, LineageRecord> {
        self.records.iter()
    }

    /// Clear all non-dynamic records, preserving `LineageId::DYNAMIC`.
    pub fn clear(&mut self) {
        self.records.truncate(1);
        self.dedup.clear();
        self.dedup.insert(OriginKind::Dynamic, LineageId::DYNAMIC);
    }
}
