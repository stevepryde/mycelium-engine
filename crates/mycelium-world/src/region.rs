//! `.region.ron` spatial index and incremental `O(affected_chunks)` reload diffs (`PG-2`, `PG-4`).

use std::collections::{BTreeMap, BTreeSet};

use mycelium_schema::ChunkCoord;
use rustc_hash::FxHashMap;

pub use crate::region_types::{
    ChunkRange, RegionDef, RegionError, RegionStamp, StampOp, StampShape,
};

/// Loaded `.region.ron` paired with its source file path and precomputed per-stamp chunk ranges.
#[derive(Clone, Debug)]
pub struct LoadedRegion {
    pub file: String,
    pub def: RegionDef,
    pub stamp_ranges: Vec<ChunkRange>,
}

/// Spatial index of loaded `.region.ron` modifiers supporting `O(affected_chunks)` reload diffs (`PG-2`, `PG-4`).
#[derive(Clone, Debug, Default)]
pub struct RegionRegistry {
    regions: BTreeMap<String, LoadedRegion>,
    chunk_index: FxHashMap<ChunkCoord, Vec<String>>,
}

impl RegionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a `.region.ron` file for the first time (or replace it), returning all overlapped [`ChunkCoord`]s.
    pub fn load_region_ron(
        &mut self,
        file: &str,
        ron_str: &str,
        chunk_size: f32,
    ) -> Result<Vec<ChunkCoord>, RegionError> {
        self.reload_region_ron(file, ron_str, chunk_size)
    }

    /// Reload a `.region.ron` file and return ONLY the [`ChunkCoord`]s overlapped by added, removed,
    /// or modified stamps (`O(affected_chunks)`, `PG-4`).
    pub fn reload_region_ron(
        &mut self,
        file: &str,
        ron_str: &str,
        chunk_size: f32,
    ) -> Result<Vec<ChunkCoord>, RegionError> {
        let mut def: RegionDef = ron::from_str(ron_str).map_err(|err| RegionError {
            file: file.to_string(),
            message: format!(
                "{}:{}: {}",
                err.span.start.line, err.span.start.col, err.code
            ),
        })?;
        if def.slug.is_empty() {
            def.slug = file
                .rsplit('/')
                .next()
                .unwrap_or(file)
                .trim_end_matches(".region.ron")
                .trim_end_matches(".ron")
                .to_string();
        }

        let new_ranges: Vec<ChunkRange> = def
            .stamps
            .iter()
            .map(|s| s.chunk_range(chunk_size))
            .collect();

        let mut affected = BTreeSet::new();

        if let Some(old) = self.regions.get(&def.slug) {
            let old_by_key: FxHashMap<&str, (&RegionStamp, ChunkRange)> = old
                .def
                .stamps
                .iter()
                .zip(old.stamp_ranges.iter().copied())
                .map(|(s, r)| (s.key.as_str(), (s, r)))
                .collect();
            let new_by_key: FxHashMap<&str, (&RegionStamp, ChunkRange)> = def
                .stamps
                .iter()
                .zip(new_ranges.iter().copied())
                .map(|(s, r)| (s.key.as_str(), (s, r)))
                .collect();

            let mut tmp = Vec::new();
            for (key, (old_stamp, old_range)) in &old_by_key {
                match new_by_key.get(key) {
                    Some((new_stamp, _)) if *new_stamp == *old_stamp => {}
                    Some((_, new_range)) => {
                        tmp.clear();
                        old_range.collect_chunks(&mut tmp);
                        affected.extend(tmp.iter().copied());
                        tmp.clear();
                        new_range.collect_chunks(&mut tmp);
                        affected.extend(tmp.iter().copied());
                    }
                    None => {
                        tmp.clear();
                        old_range.collect_chunks(&mut tmp);
                        affected.extend(tmp.iter().copied());
                    }
                }
            }
            for (key, (_, new_range)) in &new_by_key {
                if !old_by_key.contains_key(key) {
                    tmp.clear();
                    new_range.collect_chunks(&mut tmp);
                    affected.extend(tmp.iter().copied());
                }
            }
        } else {
            let mut tmp = Vec::new();
            for range in &new_ranges {
                tmp.clear();
                range.collect_chunks(&mut tmp);
                affected.extend(tmp.iter().copied());
            }
        }

        self.remove_from_index(&def.slug);
        let slug = def.slug.clone();
        self.regions.insert(
            slug.clone(),
            LoadedRegion {
                file: file.to_string(),
                def,
                stamp_ranges: new_ranges,
            },
        );
        self.add_to_index(&slug);

        Ok(affected.into_iter().collect())
    }

    #[must_use]
    pub fn get(&self, slug: &str) -> Option<&LoadedRegion> {
        self.regions.get(slug)
    }

    /// Iterate all loaded `(slug, region)` entries in deterministic order (`AGT-4`).
    pub fn entries(&self) -> impl Iterator<Item = (&str, &LoadedRegion)> {
        self.regions
            .iter()
            .map(|(slug, region)| (slug.as_str(), region))
    }

    /// Collect all overlapping `(region, stamp)` pairs for `chunk` sorted deterministically by
    /// `(stamp.priority, region.def.slug, stamp.key)` (`PG-2`).
    #[must_use]
    pub fn stamps_for_chunk(&self, chunk: ChunkCoord) -> Vec<(&LoadedRegion, &RegionStamp)> {
        let Some(slugs) = self.chunk_index.get(&chunk) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for slug in slugs {
            if let Some(region) = self.regions.get(slug) {
                for (stamp, range) in region.def.stamps.iter().zip(&region.stamp_ranges) {
                    if range.contains(chunk) {
                        out.push((region, stamp));
                    }
                }
            }
        }
        out.sort_by(|(ra, sa), (rb, sb)| {
            sa.priority
                .cmp(&sb.priority)
                .then_with(|| ra.def.slug.cmp(&rb.def.slug))
                .then_with(|| sa.key.cmp(&sb.key))
        });
        out
    }

    fn remove_from_index(&mut self, slug: &str) {
        let Some(old) = self.regions.get(slug) else {
            return;
        };
        let mut tmp = Vec::new();
        for range in &old.stamp_ranges {
            tmp.clear();
            range.collect_chunks(&mut tmp);
            for chunk in &tmp {
                if let Some(list) = self.chunk_index.get_mut(chunk) {
                    list.retain(|s| s != slug);
                    if list.is_empty() {
                        self.chunk_index.remove(chunk);
                    }
                }
            }
        }
    }

    fn add_to_index(&mut self, slug: &str) {
        let Some(region) = self.regions.get(slug) else {
            return;
        };
        let mut tmp = Vec::new();
        for range in &region.stamp_ranges {
            tmp.clear();
            range.collect_chunks(&mut tmp);
            for &chunk in &tmp {
                let list = self.chunk_index.entry(chunk).or_default();
                if !list.iter().any(|s| s == slug) {
                    list.push(slug.to_string());
                }
            }
        }
    }
}
