//! Shared cross-subsystem `AssetSource` resolving `AssetId` <-> canonical project paths,
//! virtual overrides, loose disk / `.mycelium/cache` files, and zero-copy `game.bundle` archives
//! with incremental hot-reload revisions (`PROJ-6`, `REN-7`, `ARCH-4`).

use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::SystemTime;

use mycelium_ecs::Arena;
use mycelium_schema::{AssetId, SymbolId, bundle::BundleReader, normalize_asset_path};
use rustc_hash::{FxHashMap, FxHashSet};

const KTX2_MAGIC: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

/// Monotonic per-asset version counter incremented whenever disk mtime or virtual bytes change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetRevision(pub u64);

/// Storage layer that fulfilled an [`AssetSource`] read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetOrigin {
    Virtual,
    LooseDisk,
    CompiledCache,
    Bundle,
}

/// Raw bytes returned by [`AssetSource::load_bytes`] without unnecessary copying for bundled or
/// virtual assets.
#[derive(Clone, Debug)]
pub enum AssetBytes<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
}

impl AssetBytes<'_> {
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec.as_slice(),
        }
    }

    #[must_use]
    pub fn into_owned(self) -> Vec<u8> {
        match self {
            Self::Borrowed(slice) => slice.to_vec(),
            Self::Owned(vec) => vec,
        }
    }
}

/// Errors produced by [`AssetSource`] lookups and decoders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssetSourceError {
    EmptyAssetId,
    UnknownAssetId(AssetId),
    NotFound { id: AssetId, path: String },
    Io { path: String, message: String },
    Decode { path: String, message: String },
}

impl fmt::Display for AssetSourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAssetId => write!(f, "empty AssetId::NONE"),
            Self::UnknownAssetId(id) => write!(f, "unknown AssetId({:#x})", id.0),
            Self::NotFound { id, path } => {
                write!(f, "asset `{path}` ({:#x}) not found", id.0)
            }
            Self::Io { path, message } => write!(f, "I/O error reading `{path}`: {message}"),
            Self::Decode { path, message } => write!(f, "failed decoding `{path}`: {message}"),
        }
    }
}

impl std::error::Error for AssetSourceError {}

struct VirtualEntry {
    bytes: Arc<[u8]>,
    revision: AssetRevision,
}

#[cfg(not(target_arch = "wasm32"))]
struct DiskMeta {
    resolved_path: PathBuf,
    last_mtime: Option<SystemTime>,
    revision: AssetRevision,
}

/// Shared asset loader and hot-reload revision tracker owned by `RenderBridge`.
///
/// Lookup priority: `virtual_files` -> loose disk (`project_root` / `.mycelium/cache`) -> `game.bundle`.
pub struct AssetSource {
    #[cfg(not(target_arch = "wasm32"))]
    project_root: Option<PathBuf>,
    bundle: Option<BundleReader>,
    /// Canonical relative path (e.g. `"assets/decals/puddle.png"`) per `AssetId`.
    id_to_path: FxHashMap<AssetId, String>,
    /// Optional bundle path redirection (e.g. `AssetId("assets/foo.png") -> "assets/foo.ktx2"`).
    bundle_aliases: FxHashMap<AssetId, String>,
    /// In-memory overrides for unit tests and `wasm32` dev hot-reload pushes.
    virtual_files: FxHashMap<AssetId, VirtualEntry>,
    #[cfg(not(target_arch = "wasm32"))]
    disk_meta: FxHashMap<AssetId, DiskMeta>,
    /// Explicit revision overrides (e.g. from `notify_paths_changed`).
    revisions: FxHashMap<AssetId, AssetRevision>,
    /// Dirty `AssetId`s accumulated since the last `drain_dirty()` drain.
    dirty: Vec<AssetId>,
    dirty_set: FxHashSet<AssetId>,
    /// Cursor into `world.arena()` symbol count + last symbol ID so `sync_arena_symbols` is `O(1)`
    /// steady-state while still catching post-rewind equal-length symbol replacement.
    synced_arena_symbols: usize,
    last_synced_symbol: Option<SymbolId>,
    next_revision: u64,
}

impl Default for AssetSource {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetSource {
    #[must_use]
    pub fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            project_root: None,
            bundle: None,
            id_to_path: FxHashMap::default(),
            bundle_aliases: FxHashMap::default(),
            virtual_files: FxHashMap::default(),
            #[cfg(not(target_arch = "wasm32"))]
            disk_meta: FxHashMap::default(),
            revisions: FxHashMap::default(),
            dirty: Vec::new(),
            dirty_set: FxHashSet::default(),
            synced_arena_symbols: 0,
            last_synced_symbol: None,
            next_revision: 1,
        }
    }

    #[must_use]
    pub fn with_project_root(project_root: impl Into<PathBuf>) -> Self {
        let mut src = Self::new();
        src.set_project_root(project_root);
        src
    }

    pub fn set_project_root(&mut self, project_root: impl Into<PathBuf>) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let root = project_root.into();
            self.index_project_disk_assets(&root);
            self.project_root = Some(root);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = project_root.into();
        }
    }

    /// Attach a zero-copy `game.bundle` archive and index its paths, `"assets/"` aliases, and
    /// compiled `.ktx2` stem aliases (`.png`/`.jpg`/`.jpeg` -> `.ktx2`).
    pub fn set_bundle(&mut self, bundle: BundleReader) {
        self.bundle_aliases.clear();
        for entry in bundle.entries() {
            let norm = normalize_asset_path(&entry.path).into_owned();
            if norm.is_empty() {
                continue;
            }
            let id = AssetId::from_path(&norm);
            self.id_to_path.entry(id).or_insert_with(|| norm.clone());
            self.register_material_and_stem_aliases(&norm);

            // Also alias stripped `"assets/"` prefix (e.g. `"textures/foo.png"` -> `"assets/textures/foo.png"`).
            if let Some(stripped) = norm.strip_prefix("assets/") {
                let stripped_id = AssetId::from_path(stripped);
                if bundle.get(stripped).is_none() {
                    self.id_to_path
                        .entry(stripped_id)
                        .or_insert_with(|| stripped.to_string());
                    self.bundle_aliases.insert(stripped_id, entry.path.clone());
                }
            }

            // `.ktx2` stem aliasing for compiled textures whose raw `.png`/`.jpg`/`.jpeg` was omitted from bundle.
            if let Some(stem) = strip_suffix_ignore_ascii_case(&norm, ".ktx2") {
                for ext in ["png", "jpg", "jpeg"] {
                    let raw_path = format!("{stem}.{ext}");
                    if bundle.get(&raw_path).is_none() {
                        let raw_id = AssetId::from_path(&raw_path);
                        self.id_to_path
                            .entry(raw_id)
                            .or_insert_with(|| raw_path.clone());
                        self.bundle_aliases.insert(raw_id, entry.path.clone());

                        if let Some(stripped_raw) = raw_path.strip_prefix("assets/")
                            && bundle.get(stripped_raw).is_none()
                        {
                            let stripped_raw_id = AssetId::from_path(stripped_raw);
                            self.id_to_path
                                .entry(stripped_raw_id)
                                .or_insert_with(|| stripped_raw.to_string());
                            self.bundle_aliases
                                .insert(stripped_raw_id, entry.path.clone());
                        }
                    }
                }
            }
        }
        self.bundle = Some(bundle);
    }

    /// Insert or replace an in-memory virtual asset, bumping its revision and marking it dirty.
    pub fn insert_virtual(&mut self, path: &str, bytes: impl Into<Arc<[u8]>>) -> AssetId {
        let norm = normalize_asset_path(path);
        if norm.is_empty() {
            return AssetId::NONE;
        }
        let id = AssetId::from_path(&norm);
        let norm_owned = norm.into_owned();
        self.id_to_path
            .entry(id)
            .or_insert_with(|| norm_owned.clone());
        self.register_material_and_stem_aliases(&norm_owned);
        let rev = self.bump_revision(id);
        self.virtual_files.insert(
            id,
            VirtualEntry {
                bytes: bytes.into(),
                revision: rev,
            },
        );
        self.mark_dirty(id);
        self.mark_material_aliases_dirty(&norm_owned);
        id
    }

    /// Remove a previously inserted virtual override.
    pub fn remove_virtual(&mut self, path: &str) -> bool {
        let id = AssetId::from_path(path);
        if self.virtual_files.remove(&id).is_some() {
            self.bump_revision(id);
            self.mark_dirty(id);
            true
        } else {
            false
        }
    }

    /// Register a canonical project-relative path so its `AssetId` resolves without scanning disk.
    pub fn register_path(&mut self, path: &str) -> AssetId {
        let norm = normalize_asset_path(path);
        if norm.is_empty() {
            return AssetId::NONE;
        }
        let id = AssetId::from_path(&norm);
        if !self.id_to_path.contains_key(&id) {
            let owned = norm.into_owned();
            if let Some(stripped) = owned.strip_prefix("assets/") {
                let stripped_id = AssetId::from_path(stripped);
                self.id_to_path
                    .entry(stripped_id)
                    .or_insert_with(|| owned.clone());
            }
            self.register_material_and_stem_aliases(&owned);
            self.id_to_path.insert(id, owned);
        }
        id
    }

    /// Look up the canonical path registered for `id`.
    #[must_use]
    pub fn resolve_path(&self, id: AssetId) -> Option<&str> {
        self.id_to_path.get(&id).map(String::as_str)
    }

    /// Incrementally import asset-like strings (`'/'` or `'.'`) newly interned in `arena`.
    ///
    /// Executes one integer comparison and zero allocations in warmed steady state (`ARCH-4`).
    pub fn sync_arena_symbols(&mut self, arena: &Arena) {
        let total = arena.symbol_count();
        let last_sym = total
            .checked_sub(1)
            .and_then(|idx| arena.symbol_at(idx))
            .map(|(sym, _)| sym);
        if self.synced_arena_symbols == total && self.last_synced_symbol == last_sym {
            return;
        }
        if total < self.synced_arena_symbols || self.last_synced_symbol != last_sym {
            self.synced_arena_symbols = 0;
        }
        for idx in self.synced_arena_symbols..total {
            if let Some((_, text)) = arena.symbol_at(idx)
                && (text.contains('/') || text.contains('.'))
            {
                self.register_path(text);
            }
        }
        self.synced_arena_symbols = total;
        self.last_synced_symbol = last_sym;
    }

    /// Record external file-change notifications (from `mycelium-dev` / `EngineRuntime::reload_changed_files`).
    pub fn notify_paths_changed(&mut self, paths: &[String]) {
        for raw in paths {
            let norm = normalize_asset_path(raw);
            if norm.is_empty() {
                continue;
            }
            let norm_str = norm.as_ref();
            let id = AssetId::from_path(norm_str);
            self.id_to_path
                .entry(id)
                .or_insert_with(|| norm_str.to_string());
            self.register_material_and_stem_aliases(norm_str);
            self.bump_revision(id);
            self.mark_dirty(id);
            self.mark_material_aliases_dirty(norm_str);

            if let Some(stripped) = norm_str.strip_prefix("assets/") {
                let sid = AssetId::from_path(stripped);
                self.id_to_path
                    .entry(sid)
                    .or_insert_with(|| norm_str.to_string());
                self.bump_revision(sid);
                self.mark_dirty(sid);
            } else {
                let prefixed = format!("assets/{norm_str}");
                let pid = AssetId::from_path(&prefixed);
                if self.id_to_path.contains_key(&pid) {
                    self.bump_revision(pid);
                    self.mark_dirty(pid);
                }
            }
            if let Some(stem) = norm_str.strip_suffix(".ktx2") {
                for ext in ["png", "jpg", "jpeg"] {
                    let src_path = format!("{stem}.{ext}");
                    let src_id = AssetId::from_path(&src_path);
                    if self.id_to_path.contains_key(&src_id)
                        || self.bundle_aliases.contains_key(&src_id)
                    {
                        self.bump_revision(src_id);
                        self.mark_dirty(src_id);
                    }
                    if let Some(stripped) = src_path.strip_prefix("assets/") {
                        let sid = AssetId::from_path(stripped);
                        if self.id_to_path.contains_key(&sid)
                            || self.bundle_aliases.contains_key(&sid)
                        {
                            self.bump_revision(sid);
                            self.mark_dirty(sid);
                        }
                    }
                }
            }
        }
    }

    /// Poll tracked loose-disk file modification times and mark changed assets dirty.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_disk_mtimes(&mut self) {
        let mut changed = Vec::new();
        for (&id, meta) in &mut self.disk_meta {
            let current_mtime = std::fs::metadata(&meta.resolved_path)
                .ok()
                .and_then(|m| m.modified().ok());
            if current_mtime != meta.last_mtime {
                meta.last_mtime = current_mtime;
                changed.push(id);
            }
        }
        for id in changed {
            let rev = self.bump_revision(id);
            if let Some(meta) = self.disk_meta.get_mut(&id) {
                meta.revision = rev;
            }
            self.mark_dirty(id);
        }
    }

    /// Current monotonic revision for `id`.
    #[must_use]
    pub fn revision(&self, id: AssetId) -> AssetRevision {
        if let Some(v) = self.virtual_files.get(&id) {
            return v.revision;
        }
        if let Some(&r) = self.revisions.get(&id) {
            return r;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(meta) = self.disk_meta.get(&id) {
            return meta.revision;
        }
        AssetRevision(0)
    }

    /// Whether any assets were marked dirty since the last [`Self::drain_dirty`].
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Drain all dirty `AssetId`s while retaining internal buffer capacities (`ARCH-4`).
    pub fn drain_dirty(&mut self) -> std::vec::Drain<'_, AssetId> {
        self.dirty_set.clear();
        self.dirty.drain(..)
    }

    /// Return whether an asset exists at `rel_path` in virtual overlays, loose disk / cache, or `game.bundle`.
    #[must_use]
    pub fn exists_path(&self, rel_path: &str) -> bool {
        let norm = normalize_asset_path(rel_path);
        if norm.is_empty() {
            return false;
        }
        let norm_str = norm.as_ref();
        let id = AssetId::from_path(norm_str);
        if self.virtual_files.contains_key(&id) {
            return true;
        }
        if let Some(stripped) = norm_str.strip_prefix("assets/")
            && self
                .virtual_files
                .contains_key(&AssetId::from_path(stripped))
        {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(root) = &self.project_root
            && resolve_disk_path_with_origin(root, norm_str).is_some()
        {
            return true;
        }
        if let Some(bundle) = &self.bundle {
            if let Some(alias) = self.bundle_aliases.get(&id)
                && bundle.get(alias).is_some()
            {
                return true;
            }
            if bundle.get(norm_str).is_some() {
                return true;
            }
            if !norm_str.starts_with("assets/") {
                let prefixed = format!("assets/{norm_str}");
                if bundle.get(&prefixed).is_some() {
                    return true;
                }
            }
        }
        false
    }

    /// Load raw bytes for `id` with priority: `virtual_files` -> loose disk -> `game.bundle`.
    pub fn load_bytes(&mut self, id: AssetId) -> Result<AssetBytes<'_>, AssetSourceError> {
        self.load_bytes_with_origin(id).map(|(bytes, _)| bytes)
    }

    /// Load raw bytes and storage [`AssetOrigin`] for `id`.
    pub fn load_bytes_with_origin(
        &mut self,
        id: AssetId,
    ) -> Result<(AssetBytes<'_>, AssetOrigin), AssetSourceError> {
        if id.is_none() {
            return Err(AssetSourceError::EmptyAssetId);
        }
        if self.virtual_files.contains_key(&id) {
            let entry = &self.virtual_files[&id];
            return Ok((AssetBytes::Borrowed(&entry.bytes), AssetOrigin::Virtual));
        }

        let Some(rel_path) = self.id_to_path.get(&id).cloned() else {
            return Err(AssetSourceError::UnknownAssetId(id));
        };

        // Check virtual entry under the canonical path if `id` was an alias (e.g. material slug).
        let canonical_id = AssetId::from_path(&rel_path);
        if canonical_id != id && self.virtual_files.contains_key(&canonical_id) {
            let entry = &self.virtual_files[&canonical_id];
            return Ok((AssetBytes::Borrowed(&entry.bytes), AssetOrigin::Virtual));
        }

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(root) = &self.project_root
            && let Some((disk_path, origin)) = resolve_disk_path_with_origin(root, &rel_path)
        {
            let mtime = std::fs::metadata(&disk_path)
                .ok()
                .and_then(|m| m.modified().ok());
            let bytes = std::fs::read(&disk_path).map_err(|e| AssetSourceError::Io {
                path: disk_path.display().to_string(),
                message: e.to_string(),
            })?;
            let rev = self.revisions.get(&id).copied().unwrap_or(AssetRevision(1));
            self.disk_meta.insert(
                id,
                DiskMeta {
                    resolved_path: disk_path,
                    last_mtime: mtime,
                    revision: rev,
                },
            );
            return Ok((AssetBytes::Owned(bytes), origin));
        }

        if let Some(bundle) = &self.bundle {
            if let Some(alias) = self.bundle_aliases.get(&id)
                && let Some(slice) = bundle.get(alias)
            {
                return Ok((AssetBytes::Borrowed(slice), AssetOrigin::Bundle));
            }
            if let Some(slice) = bundle.get(&rel_path) {
                return Ok((AssetBytes::Borrowed(slice), AssetOrigin::Bundle));
            }
            if !rel_path.starts_with("assets/") {
                let prefixed = format!("assets/{rel_path}");
                if let Some(slice) = bundle.get(&prefixed) {
                    return Ok((AssetBytes::Borrowed(slice), AssetOrigin::Bundle));
                }
            }
        }

        Err(AssetSourceError::NotFound { id, path: rel_path })
    }

    /// Load raw bytes and storage [`AssetOrigin`] by project-relative path.
    pub fn load_bytes_by_path(
        &mut self,
        rel_path: &str,
    ) -> Result<(AssetBytes<'_>, AssetOrigin), AssetSourceError> {
        let id = self.register_path(rel_path);
        self.load_bytes_with_origin(id)
    }

    /// Load and validate a UTF-8 text asset (e.g. `.wgsl` shader or `.ron` descriptor).
    pub fn load_utf8(&mut self, id: AssetId) -> Result<String, AssetSourceError> {
        let path_for_err = self
            .id_to_path
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("AssetId({:#x})", id.0));
        let bytes = self.load_bytes(id)?;
        std::str::from_utf8(bytes.as_slice())
            .map(str::to_owned)
            .map_err(|e| AssetSourceError::Decode {
                path: path_for_err,
                message: format!("invalid UTF-8: {e}"),
            })
    }

    /// Load and decode an image asset (`.png`, `.jpg`, `.jpeg`, or uncompressed RGBA8 `.ktx2`) to `RgbaImage`.
    pub fn load_rgba8_image(&mut self, id: AssetId) -> Result<image::RgbaImage, AssetSourceError> {
        let path_for_err = self
            .id_to_path
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("AssetId({:#x})", id.0));
        let bytes = self.load_bytes(id)?;
        decode_rgba8_bytes(bytes.as_slice(), &path_for_err)
    }

    /// Load and decode an image asset into `sgl_3d::asset::Image` (supporting PNG/JPEG,
    /// uncompressed RGBA8 KTX2 from `mycelium-dev`, and block-compressed BC7/ETC2/ASTC KTX2).
    #[cfg(feature = "render-3d")]
    pub fn load_sgl3d_image(
        &mut self,
        id: AssetId,
    ) -> Result<sgl_3d::asset::Image, AssetSourceError> {
        self.load_sgl3d_image_with_origin(id).map(|(img, _, _)| img)
    }

    /// Load and decode an image asset into `sgl_3d::asset::Image`, returning its [`AssetOrigin`]
    /// and whether the source payload was KTX2-encoded.
    #[cfg(feature = "render-3d")]
    pub fn load_sgl3d_image_with_origin(
        &mut self,
        id: AssetId,
    ) -> Result<(sgl_3d::asset::Image, AssetOrigin, bool), AssetSourceError> {
        let path_for_err = self
            .id_to_path
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("AssetId({:#x})", id.0));
        let (bytes, origin) = self.load_bytes_with_origin(id)?;
        let is_ktx2 = bytes.as_slice().starts_with(&KTX2_MAGIC);
        let img = decode_sgl3d_image_bytes(bytes.as_slice(), &path_for_err)?;
        Ok((img, origin, is_ktx2))
    }

    fn register_material_and_stem_aliases(&mut self, norm: &str) {
        if let Some(prefix) = strip_suffix_ignore_ascii_case(norm, ".mat.ron") {
            let inner = prefix.strip_prefix("assets/").unwrap_or(prefix);
            if let Some(slug) = inner.strip_prefix("materials/")
                && !slug.is_empty()
            {
                let slug_id = AssetId::from_path(slug);
                self.id_to_path
                    .entry(slug_id)
                    .or_insert_with(|| norm.to_string());
                let mat_slug = format!("materials/{slug}");
                let mat_slug_id = AssetId::from_path(&mat_slug);
                self.id_to_path
                    .entry(mat_slug_id)
                    .or_insert_with(|| norm.to_string());
            }
            if !norm.starts_with("assets/") {
                let full = format!("assets/{norm}");
                let full_id = AssetId::from_path(&full);
                self.id_to_path
                    .entry(full_id)
                    .or_insert_with(|| norm.to_string());
            }
            return;
        }

        // Register texture kit stems (e.g. `"assets/textures/brick_albedo.png"` -> `"assets/textures/brick"`).
        for ext in [".ktx2", ".png", ".jpg", ".jpeg"] {
            if let Some(without_ext) = strip_suffix_ignore_ascii_case(norm, ext) {
                for suffix in [
                    "_albedo",
                    "_basecolor",
                    "_normal",
                    "_nrm",
                    "_orm",
                    "_arm",
                    "_emissive",
                ] {
                    if let Some(stem) = strip_suffix_ignore_ascii_case(without_ext, suffix)
                        && !stem.is_empty()
                    {
                        let stem_id = AssetId::from_path(stem);
                        self.id_to_path
                            .entry(stem_id)
                            .or_insert_with(|| stem.to_string());
                        if let Some(stripped) = stem.strip_prefix("assets/") {
                            let stripped_id = AssetId::from_path(stripped);
                            self.id_to_path
                                .entry(stripped_id)
                                .or_insert_with(|| stem.to_string());
                        }
                    }
                }
                break;
            }
        }
    }

    fn mark_material_aliases_dirty(&mut self, norm: &str) {
        if let Some(prefix) = strip_suffix_ignore_ascii_case(norm, ".mat.ron") {
            let inner = prefix.strip_prefix("assets/").unwrap_or(prefix);
            if let Some(slug) = inner.strip_prefix("materials/")
                && !slug.is_empty()
            {
                let slug_id = AssetId::from_path(slug);
                self.bump_revision(slug_id);
                self.mark_dirty(slug_id);
                let mat_slug = format!("materials/{slug}");
                let mat_slug_id = AssetId::from_path(&mat_slug);
                self.bump_revision(mat_slug_id);
                self.mark_dirty(mat_slug_id);
            }
            return;
        }

        // Also dirty stem-discovered texture kits when any sibling map arrives or changes on disk.
        for ext in [".ktx2", ".png", ".jpg", ".jpeg"] {
            if let Some(without_ext) = strip_suffix_ignore_ascii_case(norm, ext) {
                for suffix in [
                    "_albedo",
                    "_basecolor",
                    "_normal",
                    "_nrm",
                    "_orm",
                    "_arm",
                    "_emissive",
                ] {
                    if let Some(stem) = strip_suffix_ignore_ascii_case(without_ext, suffix)
                        && !stem.is_empty()
                    {
                        let stem_id = AssetId::from_path(stem);
                        self.bump_revision(stem_id);
                        self.mark_dirty(stem_id);
                        if let Some(stripped) = stem.strip_prefix("assets/") {
                            let stripped_id = AssetId::from_path(stripped);
                            self.bump_revision(stripped_id);
                            self.mark_dirty(stripped_id);
                        }
                    }
                }
                break;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn index_project_disk_assets(&mut self, root: &Path) {
        let scan_roots = [
            (root.join("assets"), "assets"),
            (root.join(".mycelium/cache/assets"), "assets"),
        ];
        for (base_dir, prefix) in scan_roots {
            if !base_dir.is_dir() {
                continue;
            }
            let mut stack = vec![base_dir.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    let path = entry.path();
                    if ft.is_dir() {
                        stack.push(path);
                    } else if ft.is_file()
                        && let Ok(rel) = path.strip_prefix(&base_dir)
                    {
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        let full_rel = format!("{prefix}/{rel_str}");
                        self.register_path(&full_rel);
                        if let Some(stem) = strip_suffix_ignore_ascii_case(&full_rel, ".ktx2") {
                            for ext in ["png", "jpg", "jpeg"] {
                                let raw = format!("{stem}.{ext}");
                                self.register_path(&raw);
                            }
                        }
                    }
                }
            }
        }
    }

    fn bump_revision(&mut self, id: AssetId) -> AssetRevision {
        let rev = AssetRevision(self.next_revision);
        self.next_revision = self.next_revision.saturating_add(1);
        self.revisions.insert(id, rev);
        rev
    }

    fn mark_dirty(&mut self, id: AssetId) {
        if self.dirty_set.insert(id) {
            self.dirty.push(id);
        }
    }
}

fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if s[split..].eq_ignore_ascii_case(suffix) {
        Some(&s[..split])
    } else {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_disk_path_with_origin(root: &Path, rel: &str) -> Option<(PathBuf, AssetOrigin)> {
    let direct = root.join(rel);
    if direct.is_file() {
        return Some((direct, AssetOrigin::LooseDisk));
    }
    if !rel.starts_with("assets/") {
        let under_assets = root.join("assets").join(rel);
        if under_assets.is_file() {
            return Some((under_assets, AssetOrigin::LooseDisk));
        }
    }
    let cache_root = root.join(".mycelium/cache");
    let cache_direct = cache_root.join(rel);
    if cache_direct.is_file() {
        return Some((cache_direct, AssetOrigin::CompiledCache));
    }
    if !rel.starts_with("assets/") {
        let cache_assets = cache_root.join("assets").join(rel);
        if cache_assets.is_file() {
            return Some((cache_assets, AssetOrigin::CompiledCache));
        }
    }

    // Stem aliasing for `.png`/`.jpg`/`.jpeg` -> `.mycelium/cache/.../*.ktx2`.
    for ext in [".png", ".jpg", ".jpeg"] {
        if let Some(stem) = strip_suffix_ignore_ascii_case(rel, ext) {
            let ktx_rel = format!("{stem}.ktx2");
            let c1 = cache_root.join(&ktx_rel);
            if c1.is_file() {
                return Some((c1, AssetOrigin::CompiledCache));
            }
            if !ktx_rel.starts_with("assets/") {
                let c2 = cache_root.join("assets").join(&ktx_rel);
                if c2.is_file() {
                    return Some((c2, AssetOrigin::CompiledCache));
                }
            }
            let r1 = root.join(&ktx_rel);
            if r1.is_file() {
                return Some((r1, AssetOrigin::LooseDisk));
            }
            if !ktx_rel.starts_with("assets/") {
                let r2 = root.join("assets").join(&ktx_rel);
                if r2.is_file() {
                    return Some((r2, AssetOrigin::LooseDisk));
                }
            }
        }
    }
    None
}

fn decode_uncompressed_ktx2_level0(
    bytes: &[u8],
    path: &str,
) -> Result<Option<image::RgbaImage>, AssetSourceError> {
    let reader = ktx2::Reader::new(bytes).map_err(|e| AssetSourceError::Decode {
        path: path.to_string(),
        message: format!("invalid KTX2: {e}"),
    })?;
    let header = reader.header();
    let is_rgba8 = matches!(
        header.format,
        Some(ktx2::Format::R8G8B8A8_SRGB | ktx2::Format::R8G8B8A8_UNORM)
    );
    if !is_rgba8 {
        return Ok(None);
    }
    if header.supercompression_scheme.is_some() {
        return Err(AssetSourceError::Decode {
            path: path.to_string(),
            message: "supercompressed RGBA8 KTX2 is not supported".to_string(),
        });
    }
    let width = header.pixel_width;
    let height = header.pixel_height.max(1);
    let level0 = reader
        .levels()
        .next()
        .ok_or_else(|| AssetSourceError::Decode {
            path: path.to_string(),
            message: "KTX2 contains no mip levels".to_string(),
        })?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| AssetSourceError::Decode {
            path: path.to_string(),
            message: "KTX2 dimensions overflow".to_string(),
        })?;
    if level0.data.len() < expected {
        return Err(AssetSourceError::Decode {
            path: path.to_string(),
            message: format!(
                "KTX2 level 0 truncated: expected {expected} bytes, got {}",
                level0.data.len()
            ),
        });
    }
    let img = image::RgbaImage::from_raw(width, height, level0.data[..expected].to_vec())
        .ok_or_else(|| AssetSourceError::Decode {
            path: path.to_string(),
            message: "failed to construct RgbaImage from KTX2 level 0".to_string(),
        })?;
    Ok(Some(img))
}

fn decode_rgba8_bytes(bytes: &[u8], path: &str) -> Result<image::RgbaImage, AssetSourceError> {
    if bytes.starts_with(&KTX2_MAGIC) {
        if let Some(img) = decode_uncompressed_ktx2_level0(bytes, path)? {
            return Ok(img);
        }
        return Err(AssetSourceError::Decode {
            path: path.to_string(),
            message:
                "block-compressed KTX2 cannot be decoded to CPU RgbaImage without RGBA8 source"
                    .to_string(),
        });
    }
    let dyn_img = image::load_from_memory(bytes).map_err(|e| AssetSourceError::Decode {
        path: path.to_string(),
        message: format!("image decode failed: {e}"),
    })?;
    Ok(dyn_img.into_rgba8())
}

#[cfg(feature = "render-3d")]
fn decode_sgl3d_image_bytes(
    bytes: &[u8],
    path: &str,
) -> Result<sgl_3d::asset::Image, AssetSourceError> {
    if bytes.starts_with(&KTX2_MAGIC) {
        if let Some(img) = decode_uncompressed_ktx2_level0(bytes, path)? {
            return Ok(sgl_3d::asset::Image::Rgba8(img));
        }
        let compressed = sgl_3d::asset::CompressedImage::from_ktx2(bytes).map_err(|e| {
            AssetSourceError::Decode {
                path: path.to_string(),
                message: format!("KTX2 compressed image decode failed: {e}"),
            }
        })?;
        return Ok(sgl_3d::asset::Image::Compressed(compressed));
    }
    let rgba = decode_rgba8_bytes(bytes, path)?;
    Ok(sgl_3d::asset::Image::Rgba8(rgba))
}
