//! `.prefab.ron` AST types, entity flags resolution, and live instance tracking structs
//! (`WORLD-3`, `WORLD-4`).

use std::collections::BTreeMap;

use mycelium_schema::{EntityFlags, EntityId, LineageId};
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Error returned when loading, validating, or instantiating a `.prefab.ron` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabError {
    pub file: String,
    pub prefab_slug: String,
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for PrefabError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "prefab `{}` ({}) at `{}`: {}",
            self.prefab_slug, self.file, self.path, self.message
        )
    }
}

impl std::error::Error for PrefabError {}

/// Entity header flags authored inside a `.prefab.ron` node (`WORLD-3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefabFlags {
    #[serde(rename = "static", default)]
    pub is_static: Option<bool>,
    #[serde(default = "default_true")]
    pub visible: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub persistent: bool,
    #[serde(default)]
    pub local_only: bool,
}

impl Default for PrefabFlags {
    fn default() -> Self {
        Self {
            is_static: None,
            visible: true,
            enabled: true,
            persistent: false,
            local_only: false,
        }
    }
}

impl PrefabFlags {
    #[must_use]
    pub fn resolve_entity_flags(&self, has_mover: bool) -> EntityFlags {
        let is_static = self.is_static.unwrap_or(!has_mover);
        EntityFlags::NONE
            .with(EntityFlags::VISIBLE, self.visible)
            .with(EntityFlags::ENABLED, self.enabled)
            .with(EntityFlags::PERSISTENT, self.persistent)
            .with(EntityFlags::STATIC, is_static)
            .with(EntityFlags::LOCAL_ONLY, self.local_only)
    }
}

/// Child entity node inside a [`PrefabDef`] (`WORLD-3`, `WORLD-4`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrefabChildDef {
    pub key: String,
    #[serde(default)]
    pub prefab: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub flags: Option<PrefabFlags>,
    #[serde(default)]
    pub components: BTreeMap<String, ron::Value>,
    #[serde(default)]
    pub children: Vec<PrefabChildDef>,
}

/// Top-level `.prefab.ron` asset definition (`WORLD-3`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrefabDef {
    pub slug: String,
    #[serde(default)]
    pub inherit: Option<String>,
    #[serde(default)]
    pub flags: PrefabFlags,
    #[serde(default)]
    pub components: BTreeMap<String, ron::Value>,
    #[serde(default)]
    pub children: Vec<PrefabChildDef>,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedNode {
    pub key_path: String,
    pub name: Option<String>,
    pub flags: EntityFlags,
    pub components: BTreeMap<String, Vec<u8>>,
    pub children: Vec<ResolvedNode>,
}

/// Bookkeeping for one live instantiated prefab hierarchy (`WORLD-4`).
#[derive(Clone, Debug)]
pub struct PrefabLiveNode {
    pub entity: EntityId,
    pub lineage: LineageId,
    pub authored_components: BTreeMap<String, Vec<u8>>,
}

/// Tracked live instance of an authored prefab (`WORLD-4`).
#[derive(Clone, Debug)]
pub struct PrefabInstance {
    pub prefab_slug: String,
    pub root_entity: EntityId,
    pub nodes: BTreeMap<String, PrefabLiveNode>,
}

/// Summary of changes applied during [`crate::prefab::PrefabRegistry::reload_prefab_ron`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefabPatchReport {
    pub prefab_slug: String,
    pub instances_patched: usize,
    pub entities_updated: usize,
    pub entities_spawned: usize,
    pub entities_despawned: usize,
}
