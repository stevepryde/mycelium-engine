//! Component, event, and value schema descriptors, layout hashing, and canonical digests (`ECS-3`, `ECS-4`, `ECS-9`).

use serde::{Deserialize, Serialize};
use sgl_core::StateHasher;

use crate::ids::{ComponentFlags, fnv1a_64};

/// Allowed value-only `#[repr(C)]` field types (`ECS-3`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldKind {
    Bool,
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    Quat,
    Mat4,
    ChunkCoord,
    /// `Option<EntityId>` stored as 8-byte `PodEntityId` (`0` = `None`).
    EntityId,
    SymbolId,
    AssetId,
    BlobId,
    Array {
        elem: &'static FieldKind,
        len: usize,
        stride: usize,
    },
    Record {
        slug: &'static str,
        size: usize,
        fields: &'static [FieldDescriptor],
    },
    /// `#[repr(C, u32)]` enum with `u32` discriminant at offset 0 of the enum value.
    Enum {
        slug: &'static str,
        size: usize,
        variants: &'static [VariantDescriptor],
    },
}

impl FieldKind {
    /// Byte size of one value of this `FieldKind`.
    #[must_use]
    pub const fn byte_size(&self) -> usize {
        match *self {
            Self::Bool | Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 | Self::SymbolId => 4,
            Self::U64
            | Self::I64
            | Self::F64
            | Self::Vec2
            | Self::IVec2
            | Self::EntityId
            | Self::AssetId
            | Self::BlobId => 8,
            Self::Vec3 | Self::IVec3 | Self::ChunkCoord => 12,
            Self::Vec4 | Self::Quat => 16,
            Self::Mat4 => 64,
            Self::Array { len, stride, .. } => len * stride,
            Self::Record { size, .. } | Self::Enum { size, .. } => size,
        }
    }

    /// Short canonical tag string for schema introspection and layout hashing.
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match *self {
            Self::Bool => "bool",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Vec2 => "Vec2",
            Self::Vec3 => "Vec3",
            Self::Vec4 => "Vec4",
            Self::IVec2 => "IVec2",
            Self::IVec3 => "IVec3",
            Self::Quat => "Quat",
            Self::Mat4 => "Mat4",
            Self::ChunkCoord => "ChunkCoord",
            Self::EntityId => "EntityId",
            Self::SymbolId => "SymbolId",
            Self::AssetId => "AssetId",
            Self::BlobId => "BlobId",
            Self::Array { .. } => "Array",
            Self::Record { .. } => "Record",
            Self::Enum { .. } => "Enum",
        }
    }

    fn feed_hasher(&self, hasher: &mut blake3::Hasher) {
        hasher.update(self.tag().as_bytes());
        hasher.update(&(self.byte_size() as u64).to_le_bytes());
        match *self {
            Self::Array { elem, len, stride } => {
                hasher.update(&(len as u64).to_le_bytes());
                hasher.update(&(stride as u64).to_le_bytes());
                elem.feed_hasher(hasher);
            }
            Self::Record { slug, size, fields } => {
                hasher.update(slug.as_bytes());
                hasher.update(&(size as u64).to_le_bytes());
                hasher.update(&(fields.len() as u64).to_le_bytes());
                for f in fields {
                    f.feed_hasher(hasher);
                }
            }
            Self::Enum {
                slug,
                size,
                variants,
            } => {
                hasher.update(slug.as_bytes());
                hasher.update(&(size as u64).to_le_bytes());
                hasher.update(&(variants.len() as u64).to_le_bytes());
                for v in variants {
                    hasher.update(v.name.as_bytes());
                    hasher.update(&v.discriminant.to_le_bytes());
                    hasher.update(&(v.fields.len() as u64).to_le_bytes());
                    for f in v.fields {
                        f.feed_hasher(hasher);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Optional numeric slider metadata for `#[tune]` fields (`DIR-6`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TuneRange {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub unit: &'static str,
}

/// Serializable `TuneRange` used in JSON/MCP `SchemaInfo`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TuneRangeInfo {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub unit: String,
}

impl From<TuneRange> for TuneRangeInfo {
    fn from(r: TuneRange) -> Self {
        Self {
            min: r.min,
            max: r.max,
            step: r.step,
            unit: r.unit.to_string(),
        }
    }
}

/// One variant of a `#[repr(C, u32)]` schema enum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VariantDescriptor {
    pub name: &'static str,
    pub discriminant: u32,
    /// Fields inside this variant, with `offset` measured from the start of the enum value.
    pub fields: &'static [FieldDescriptor],
}

/// One field inside a `SchemaDescriptor`, nested `Record`, or `VariantDescriptor`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FieldDescriptor {
    pub name: &'static str,
    pub kind: FieldKind,
    pub offset: usize,
    pub size: usize,
    pub tune: Option<TuneRange>,
}

impl FieldDescriptor {
    fn feed_hasher(&self, hasher: &mut blake3::Hasher) {
        hasher.update(self.name.as_bytes());
        hasher.update(&[0]);
        hasher.update(&(self.offset as u64).to_le_bytes());
        hasher.update(&(self.size as u64).to_le_bytes());
        self.kind.feed_hasher(hasher);
    }
}

/// Static reflection descriptor for a component, event, or tuneable resource (`ECS-4`).
#[derive(Clone, Copy, Debug)]
pub struct SchemaDescriptor {
    pub slug: &'static str,
    pub slug_hash: u64,
    pub size: usize,
    pub align: usize,
    pub flags: ComponentFlags,
    pub fields: &'static [FieldDescriptor],
    /// Function writing the canonical zero-padded default value into a buffer of length `size`.
    pub write_default: fn(&mut [u8]),
    /// True when the type implements `bytemuck::Pod` and supports direct zero-copy slice casts.
    pub is_pod: bool,
}

impl SchemaDescriptor {
    #[must_use]
    pub const fn new(
        slug: &'static str,
        size: usize,
        align: usize,
        flags: ComponentFlags,
        fields: &'static [FieldDescriptor],
        write_default: fn(&mut [u8]),
        is_pod: bool,
    ) -> Self {
        Self {
            slug,
            slug_hash: fnv1a_64(slug.as_bytes()),
            size,
            align,
            flags,
            fields,
            write_default,
            is_pod,
        }
    }

    /// Compute the deterministic `BLAKE3` layout hash over field names, kinds, offsets, size, and alignment (`ECS-4`).
    #[must_use]
    pub fn layout_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"mycelium.schema.v1:");
        hasher.update(self.slug.as_bytes());
        hasher.update(&[0]);
        hasher.update(&(self.size as u64).to_le_bytes());
        hasher.update(&(self.align as u64).to_le_bytes());
        hasher.update(&(self.fields.len() as u64).to_le_bytes());
        for f in self.fields {
            f.feed_hasher(&mut hasher);
        }
        *hasher.finalize().as_bytes()
    }

    /// Produce a freshly initialized zero-padded default byte vector of length `self.size`.
    #[must_use]
    pub fn default_bytes(&self) -> Vec<u8> {
        let mut buf = vec![0u8; self.size];
        (self.write_default)(&mut buf);
        buf
    }

    /// Look up a field descriptor by name.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&'static FieldDescriptor> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Feed only declared field bytes (explicitly skipping struct padding bytes!) into a `StateHasher` (`ECS-9`).
    pub fn hash_canonical_bytes(&self, bytes: &[u8], hasher: &mut StateHasher) {
        debug_assert_eq!(bytes.len(), self.size);
        hasher.u64(self.slug_hash);
        for field in self.fields {
            let slice = &bytes[field.offset..field.offset + field.size];
            hash_field_canonical(field.kind, slice, hasher);
        }
    }

    /// Serializable JSON summary for `describe_schemas` (`AGT-4`).
    #[must_use]
    pub fn to_info(&self) -> SchemaInfo {
        SchemaInfo {
            slug: self.slug.to_string(),
            slug_hash: self.slug_hash,
            size: self.size,
            align: self.align,
            replicated: self.flags.contains(ComponentFlags::REPLICATED),
            predicted: self.flags.contains(ComponentFlags::PREDICTED),
            spatial: self.flags.contains(ComponentFlags::SPATIAL),
            tuneable: self.flags.contains(ComponentFlags::TUNEABLE),
            is_pod: self.is_pod,
            fields: self
                .fields
                .iter()
                .map(|f| FieldInfo {
                    name: f.name.to_string(),
                    kind: format_field_kind(f.kind),
                    offset: f.offset,
                    size: f.size,
                    tune: f.tune.map(TuneRangeInfo::from),
                })
                .collect(),
        }
    }
}

fn format_field_kind(kind: FieldKind) -> String {
    match kind {
        FieldKind::Array { elem, len, .. } => format!("[{}; {len}]", format_field_kind(*elem)),
        FieldKind::Record { slug, .. } | FieldKind::Enum { slug, .. } => slug.to_string(),
        other => other.tag().to_string(),
    }
}

fn hash_field_canonical(kind: FieldKind, bytes: &[u8], hasher: &mut StateHasher) {
    match kind {
        FieldKind::Bool => hasher.bool(bytes[0] != 0),
        FieldKind::U8 => hasher.u8(bytes[0]),
        FieldKind::I8 => hasher.u8(bytes[0]),
        FieldKind::U16 => hasher.u16(u16::from_le_bytes([bytes[0], bytes[1]])),
        FieldKind::I16 => hasher.u16(u16::from_le_bytes([bytes[0], bytes[1]])),
        FieldKind::U32 | FieldKind::SymbolId => {
            hasher.u32(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        FieldKind::I32 => {
            hasher.i32(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        FieldKind::F32 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let bits = if v == 0.0 { 0u32 } else { v.to_bits() };
            hasher.u32(bits);
        }
        FieldKind::U64 | FieldKind::EntityId | FieldKind::AssetId | FieldKind::BlobId => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            hasher.u64(u64::from_le_bytes(arr));
        }
        FieldKind::I64 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            hasher.i64(i64::from_le_bytes(arr));
        }
        FieldKind::F64 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            let v = f64::from_le_bytes(arr);
            let bits = if v == 0.0 { 0u64 } else { v.to_bits() };
            hasher.u64(bits);
        }
        FieldKind::Vec2 => {
            for chunk in bytes[..8].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::F32, chunk, hasher);
            }
        }
        FieldKind::Vec3 => {
            for chunk in bytes[..12].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::F32, chunk, hasher);
            }
        }
        FieldKind::Vec4 | FieldKind::Quat => {
            for chunk in bytes[..16].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::F32, chunk, hasher);
            }
        }
        FieldKind::Mat4 => {
            for chunk in bytes[..64].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::F32, chunk, hasher);
            }
        }
        FieldKind::IVec2 => {
            for chunk in bytes[..8].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::I32, chunk, hasher);
            }
        }
        FieldKind::IVec3 | FieldKind::ChunkCoord => {
            for chunk in bytes[..12].as_chunks::<4>().0 {
                hash_field_canonical(FieldKind::I32, chunk, hasher);
            }
        }
        FieldKind::Array { elem, len, stride } => {
            let elem_size = elem.byte_size();
            for i in 0..len {
                let start = i * stride;
                hash_field_canonical(*elem, &bytes[start..start + elem_size], hasher);
            }
        }
        FieldKind::Record { fields, .. } => {
            for f in fields {
                hash_field_canonical(f.kind, &bytes[f.offset..f.offset + f.size], hasher);
            }
        }
        FieldKind::Enum { variants, .. } => {
            let disc = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            hasher.u32(disc);
            if let Some(variant) = variants.iter().find(|v| v.discriminant == disc) {
                for f in variant.fields {
                    hash_field_canonical(f.kind, &bytes[f.offset..f.offset + f.size], hasher);
                }
            }
        }
    }
}

/// JSON-serializable schema description returned over MCP (`AGT-4`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SchemaInfo {
    pub slug: String,
    pub slug_hash: u64,
    pub size: usize,
    pub align: usize,
    pub replicated: bool,
    pub predicted: bool,
    pub spatial: bool,
    pub tuneable: bool,
    pub is_pod: bool,
    pub fields: Vec<FieldInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    pub kind: String,
    pub offset: usize,
    pub size: usize,
    pub tune: Option<TuneRangeInfo>,
}
