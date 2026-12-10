//! Core Pod-friendly identifiers, coordinate primitives, and bitflags.

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use glam::IVec3;
use serde::{Deserialize, Serialize};
use sgl_core::{CanonicalWrite, StateHasher};

/// Deterministic 64-bit FNV-1a hash used for stable component, event, and system slugs.
#[must_use]
pub const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Generational 64-bit entity identifier (`ECS-1`): lower 32 bits = slot index,
/// upper 32 bits = non-zero generation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct EntityId(NonZeroU64);

impl EntityId {
    /// Reserved MSB of the 32-bit slot index separating client-local presentation entities
    /// (`1 << 31`) from server-authoritative replicated entities (`NET-9`).
    pub const LOCAL_SLOT_BIT: u32 = 1 << 31;

    /// Construct an `EntityId` from a slot index and a non-zero generation.
    #[must_use]
    pub const fn new(slot: u32, generation: u32) -> Option<Self> {
        if generation == 0 {
            return None;
        }
        let raw = ((generation as u64) << 32) | (slot as u64);
        match NonZeroU64::new(raw) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Construct a client-local presentation `EntityId` with [`Self::LOCAL_SLOT_BIT`] set (`NET-9`).
    #[must_use]
    pub const fn new_local(local_index: u32, generation: u32) -> Option<Self> {
        if (local_index & Self::LOCAL_SLOT_BIT) != 0 {
            return None;
        }
        Self::new(local_index | Self::LOCAL_SLOT_BIT, generation)
    }

    /// Reconstruct from a raw `u64`. Returns `None` if `raw == 0` or generation bits are zero.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Option<Self> {
        if (raw >> 32) == 0 {
            return None;
        }
        match NonZeroU64::new(raw) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0.get()
    }

    #[must_use]
    pub const fn slot(self) -> u32 {
        (self.0.get() & 0xFFFF_FFFF) as u32
    }

    /// Whether this `EntityId` belongs to the client-local presentation namespace (`NET-9`).
    #[must_use]
    pub const fn is_local(self) -> bool {
        (self.slot() & Self::LOCAL_SLOT_BIT) != 0
    }

    /// Dense index within the server or client-local slot table (`slot & !LOCAL_SLOT_BIT`).
    #[must_use]
    pub const fn table_slot(self) -> u32 {
        self.slot() & !Self::LOCAL_SLOT_BIT
    }

    #[must_use]
    pub const fn generation(self) -> u32 {
        (self.0.get() >> 32) as u32
    }
}

impl fmt::Debug for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EntityId({}v{})", self.slot(), self.generation())
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}v{}", self.slot(), self.generation())
    }
}

impl CanonicalWrite for EntityId {
    fn canonical_write(&self, hasher: &mut StateHasher) {
        hasher.u64(self.raw());
    }
}

/// `bytemuck::Pod`-compatible optional `EntityId` (`0` = `None`, non-zero = `Some(EntityId)`).
#[derive(
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct PodEntityId(pub u64);

impl PodEntityId {
    pub const NONE: Self = Self(0);

    #[must_use]
    pub const fn some(id: EntityId) -> Self {
        Self(id.raw())
    }

    #[must_use]
    pub const fn from_option(opt: Option<EntityId>) -> Self {
        match opt {
            Some(id) => Self(id.raw()),
            None => Self::NONE,
        }
    }

    #[must_use]
    pub const fn get(self) -> Option<EntityId> {
        EntityId::from_raw(self.0)
    }

    #[must_use]
    pub const fn is_none(self) -> bool {
        self.get().is_none()
    }
}

impl fmt::Debug for PodEntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.get() {
            Some(id) => write!(f, "Some({id:?})"),
            None => write!(f, "None"),
        }
    }
}

/// Dense runtime component table ID assigned by the host (`ECS-5`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct ComponentId(pub u16);

impl ComponentId {
    pub const UNBOUND: Self = Self(u16::MAX);
}

/// Handle to an immutable UTF-8 string interned in the host `Arena` (`ECS-7`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct SymbolId(pub u32);

impl SymbolId {
    pub const EMPTY: Self = Self(0);
}

/// Normalize an asset path to canonical forward-slash project-relative form (`./` and leading `/` stripped, `\` -> `/`).
#[must_use]
pub fn normalize_asset_path(raw: &str) -> Cow<'_, str> {
    if raw.contains('\\') {
        let replaced = raw.replace('\\', "/");
        let mut s = replaced.as_str();
        loop {
            if let Some(rest) = s.strip_prefix("./") {
                s = rest;
            } else if let Some(rest) = s.strip_prefix('/') {
                s = rest;
            } else {
                break;
            }
        }
        Cow::Owned(s.to_string())
    } else {
        let mut s = raw;
        loop {
            if let Some(rest) = s.strip_prefix("./") {
                s = rest;
            } else if let Some(rest) = s.strip_prefix('/') {
                s = rest;
            } else {
                break;
            }
        }
        Cow::Borrowed(s)
    }
}

/// Content-addressed or path-interned asset handle (`ECS-3`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct AssetId(pub u64);

impl AssetId {
    pub const NONE: Self = Self(0);

    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// Deterministically hash a canonicalized project-relative asset path at compile time or runtime.
    /// Strips leading `./` and `/` prefixes, maps `\` to `/`, and returns [`Self::NONE`] if empty.
    #[must_use]
    pub const fn from_path(path: &str) -> Self {
        let bytes = path.as_bytes();
        let mut start = 0;
        while start < bytes.len() {
            let b = bytes[start];
            if b == b'/' || b == b'\\' {
                start += 1;
            } else if b == b'.'
                && start + 1 < bytes.len()
                && (bytes[start + 1] == b'/' || bytes[start + 1] == b'\\')
            {
                start += 2;
            } else {
                break;
            }
        }
        if start >= bytes.len() {
            return Self::NONE;
        }
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut i = start;
        while i < bytes.len() {
            let b = if bytes[i] == b'\\' { b'/' } else { bytes[i] };
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            i += 1;
        }
        Self(hash)
    }
}

/// Handle to an immutable byte or typed slice stored in the host CoW `Arena` (`ECS-7`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct BlobId(pub u64);

impl BlobId {
    pub const EMPTY: Self = Self(0);
}

/// Provenance handle indexing into the world's `LineageTable` (`WORLD-5`).
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Pod,
    Zeroable,
    Serialize,
    Deserialize,
)]
#[repr(transparent)]
pub struct LineageId(pub u32);

impl LineageId {
    pub const DYNAMIC: Self = Self(0);
}

/// 3D integer chunk coordinate (`WORLD-1`, default `32 m` edge length).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable, Serialize, Deserialize,
)]
#[repr(C)]
pub struct ChunkCoord {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl ChunkCoord {
    pub const ZERO: Self = Self { x: 0, y: 0, z: 0 };

    #[must_use]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    #[must_use]
    pub const fn to_ivec3(self) -> IVec3 {
        IVec3::new(self.x, self.y, self.z)
    }

    #[must_use]
    pub const fn from_ivec3(v: IVec3) -> Self {
        Self {
            x: v.x,
            y: v.y,
            z: v.z,
        }
    }
}

impl Ord for ChunkCoord {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.y, self.z, self.x).cmp(&(other.y, other.z, other.x))
    }
}

impl PartialOrd for ChunkCoord {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Built-in entity lifecycle/mobility flags (`ECS-2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Pod, Zeroable, Serialize, Deserialize)]
#[repr(transparent)]
pub struct EntityFlags(pub u16);

impl EntityFlags {
    pub const NONE: Self = Self(0);
    pub const VISIBLE: Self = Self(1 << 0);
    pub const ENABLED: Self = Self(1 << 1);
    pub const PERSISTENT: Self = Self(1 << 2);
    pub const STATIC: Self = Self(1 << 3);
    pub const LOCAL_ONLY: Self = Self(1 << 4);

    pub const DEFAULT_ACTOR: Self = Self(Self::VISIBLE.0 | Self::ENABLED.0);
    pub const DEFAULT_STATIC: Self = Self(Self::VISIBLE.0 | Self::ENABLED.0 | Self::STATIC.0);

    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    #[must_use]
    pub const fn with(self, flag: Self, enabled: bool) -> Self {
        if enabled {
            Self(self.0 | flag.0)
        } else {
            Self(self.0 & !flag.0)
        }
    }
}

impl Default for EntityFlags {
    fn default() -> Self {
        Self::DEFAULT_ACTOR
    }
}

/// Schema-level flags controlling replication, prediction, spatial indexing, and tuning (`ECS-4`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Pod, Zeroable, Serialize, Deserialize,
)]
#[repr(transparent)]
pub struct ComponentFlags(pub u16);

impl ComponentFlags {
    pub const NONE: Self = Self(0);
    pub const REPLICATED: Self = Self(1 << 0);
    pub const PREDICTED: Self = Self(1 << 1);
    pub const SPATIAL: Self = Self(1 << 2);
    pub const TUNEABLE: Self = Self(1 << 3);

    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
