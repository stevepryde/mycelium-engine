//! JSON <-> raw component byte reflection codec (rejecting `NaN`/`±Inf`) and
//! 3-way authored-vs-live schema migration engine (`ECS-3`, `HOT-3`, `D-8`).

use serde_json::{Map, Value as Json, json};

use crate::descriptor::{FieldDescriptor, FieldKind, SchemaDescriptor};
use crate::ids::{AssetId, EntityId, SymbolId};

/// Error produced when decoding or validating component bytes from JSON/RON data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecError {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for CodecError {}

/// Hooks allowing JSON/RON codecs to intern or resolve `SymbolId` and `AssetId` paths against the host `Arena`.
pub trait SymbolResolver {
    fn resolve_symbol(&self, id: SymbolId) -> Option<&str>;
    fn intern_symbol(&mut self, text: &str) -> SymbolId;

    fn resolve_asset_path(&self, _id: AssetId) -> Option<&str> {
        None
    }

    fn intern_asset_path(&mut self, path: &str) -> AssetId {
        let norm = crate::normalize_asset_path(path);
        if norm.is_empty() {
            return AssetId::NONE;
        }
        let _ = self.intern_symbol(&norm);
        AssetId::from_path(&norm)
    }
}

/// No-op symbol resolver that treats `SymbolId` as raw `u32` integers when no arena is bound.
pub struct RawSymbolResolver;

impl SymbolResolver for RawSymbolResolver {
    fn resolve_symbol(&self, _id: SymbolId) -> Option<&str> {
        None
    }

    fn intern_symbol(&mut self, _text: &str) -> SymbolId {
        SymbolId::EMPTY
    }
}

/// Encode a component's raw byte slice into a JSON object matching its `SchemaDescriptor`.
#[must_use]
pub fn encode_component_json(
    schema: &SchemaDescriptor,
    bytes: &[u8],
    symbols: &dyn SymbolResolver,
) -> Json {
    debug_assert_eq!(bytes.len(), schema.size);
    let mut map = Map::with_capacity(schema.fields.len());
    for field in schema.fields {
        let slice = &bytes[field.offset..field.offset + field.size];
        map.insert(
            field.name.to_string(),
            encode_field_json(field.kind, slice, symbols),
        );
    }
    Json::Object(map)
}

/// Patch a component's raw byte buffer (pre-initialized with defaults or existing live bytes)
/// from a JSON object of `{ field_name: value }` overrides. Rejects unknown fields and `NaN`/`±Inf`.
pub fn decode_component_json_patch(
    schema: &SchemaDescriptor,
    patch: &Json,
    out_bytes: &mut [u8],
    symbols: &mut dyn SymbolResolver,
) -> Result<(), CodecError> {
    if out_bytes.len() != schema.size {
        return Err(CodecError {
            path: schema.slug.to_string(),
            message: format!(
                "buffer size mismatch: expected {}, got {}",
                schema.size,
                out_bytes.len()
            ),
        });
    }
    let Some(obj) = patch.as_object() else {
        return Err(CodecError {
            path: schema.slug.to_string(),
            message: "expected a JSON object of component fields".to_string(),
        });
    };
    for (key, val) in obj {
        let Some(field) = schema.field(key) else {
            return Err(CodecError {
                path: format!("{}.{key}", schema.slug),
                message: format!("unknown field `{key}` on component `{}`", schema.slug),
            });
        };
        let dst = &mut out_bytes[field.offset..field.offset + field.size];
        decode_field_json(
            field.kind,
            val,
            dst,
            symbols,
            &format!("{}.{key}", schema.slug),
        )?;
    }
    Ok(())
}

/// Encode a single field slice as JSON.
#[must_use]
pub fn encode_field_json(kind: FieldKind, bytes: &[u8], symbols: &dyn SymbolResolver) -> Json {
    match kind {
        FieldKind::Bool => Json::Bool(bytes[0] != 0),
        FieldKind::U8 => json!(bytes[0]),
        FieldKind::I8 => json!(bytes[0] as i8),
        FieldKind::U16 => json!(u16::from_le_bytes([bytes[0], bytes[1]])),
        FieldKind::I16 => json!(i16::from_le_bytes([bytes[0], bytes[1]])),
        FieldKind::U32 => json!(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        FieldKind::I32 => json!(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        FieldKind::F32 => json!(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        FieldKind::U64 | FieldKind::BlobId => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            json!(u64::from_le_bytes(arr))
        }
        FieldKind::AssetId => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            let id = AssetId(u64::from_le_bytes(arr));
            if let Some(path) = symbols.resolve_asset_path(id) {
                Json::String(path.to_string())
            } else {
                json!(id.0)
            }
        }
        FieldKind::I64 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            json!(i64::from_le_bytes(arr))
        }
        FieldKind::F64 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            json!(f64::from_le_bytes(arr))
        }
        FieldKind::EntityId => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            let raw = u64::from_le_bytes(arr);
            match EntityId::from_raw(raw) {
                Some(id) => json!(id.raw()),
                None => Json::Null,
            }
        }
        FieldKind::SymbolId => {
            let id = SymbolId(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
            if let Some(s) = symbols.resolve_symbol(id) {
                Json::String(s.to_string())
            } else {
                json!(id.0)
            }
        }
        FieldKind::Vec2 => read_f32_array(bytes, 2),
        FieldKind::Vec3 => read_f32_array(bytes, 3),
        FieldKind::Vec4 | FieldKind::Quat => read_f32_array(bytes, 4),
        FieldKind::Mat4 => read_f32_array(bytes, 16),
        FieldKind::IVec2 => read_i32_array(bytes, 2),
        FieldKind::IVec3 | FieldKind::ChunkCoord => read_i32_array(bytes, 3),
        FieldKind::Array { elem, len, stride } => {
            let elem_size = elem.byte_size();
            let mut items = Vec::with_capacity(len);
            for i in 0..len {
                let start = i * stride;
                items.push(encode_field_json(
                    *elem,
                    &bytes[start..start + elem_size],
                    symbols,
                ));
            }
            Json::Array(items)
        }
        FieldKind::Record { fields, .. } => {
            let mut map = Map::with_capacity(fields.len());
            for f in fields {
                map.insert(
                    f.name.to_string(),
                    encode_field_json(f.kind, &bytes[f.offset..f.offset + f.size], symbols),
                );
            }
            Json::Object(map)
        }
        FieldKind::Enum { variants, .. } => {
            let disc = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if let Some(v) = variants.iter().find(|v| v.discriminant == disc) {
                if v.fields.is_empty() {
                    Json::String(v.name.to_string())
                } else {
                    let mut payload = Map::with_capacity(v.fields.len());
                    for f in v.fields {
                        payload.insert(
                            f.name.to_string(),
                            encode_field_json(f.kind, &bytes[f.offset..f.offset + f.size], symbols),
                        );
                    }
                    let mut outer = Map::with_capacity(1);
                    outer.insert(v.name.to_string(), Json::Object(payload));
                    Json::Object(outer)
                }
            } else {
                json!({ "__discriminant": disc })
            }
        }
    }
}

/// Decode a single field from JSON into `dst`.
pub fn decode_field_json(
    kind: FieldKind,
    val: &Json,
    dst: &mut [u8],
    symbols: &mut dyn SymbolResolver,
    path: &str,
) -> Result<(), CodecError> {
    let err = |msg: &str| CodecError {
        path: path.to_string(),
        message: msg.to_string(),
    };
    match kind {
        FieldKind::Bool => {
            let b = val.as_bool().ok_or_else(|| err("expected bool"))?;
            dst[0] = u8::from(b);
        }
        FieldKind::U8 => {
            let n = val
                .as_u64()
                .and_then(|v| u8::try_from(v).ok())
                .ok_or_else(|| err("expected u8"))?;
            dst[0] = n;
        }
        FieldKind::I8 => {
            let n = val
                .as_i64()
                .and_then(|v| i8::try_from(v).ok())
                .ok_or_else(|| err("expected i8"))?;
            dst[0] = n as u8;
        }
        FieldKind::U16 => {
            let n = val
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .ok_or_else(|| err("expected u16"))?;
            dst[..2].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::I16 => {
            let n = val
                .as_i64()
                .and_then(|v| i16::try_from(v).ok())
                .ok_or_else(|| err("expected i16"))?;
            dst[..2].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::U32 => {
            let n = val
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| err("expected u32"))?;
            dst[..4].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::I32 => {
            let n = val
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| err("expected i32"))?;
            dst[..4].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::U64 | FieldKind::BlobId => {
            let n = val.as_u64().ok_or_else(|| err("expected u64"))?;
            dst[..8].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::AssetId => {
            let id = if let Some(s) = val.as_str() {
                if s.is_empty() || s.eq_ignore_ascii_case("none") {
                    AssetId::NONE
                } else {
                    symbols.intern_asset_path(s)
                }
            } else if let Some(raw) = val.as_u64() {
                AssetId(raw)
            } else if val.is_null() {
                AssetId::NONE
            } else {
                return Err(err("expected asset path string or AssetId u64"));
            };
            dst[..8].copy_from_slice(&id.0.to_le_bytes());
        }
        FieldKind::I64 => {
            let n = val.as_i64().ok_or_else(|| err("expected i64"))?;
            dst[..8].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::F32 => {
            let n = parse_finite_f64(val, path)? as f32;
            if !n.is_finite() {
                return Err(err("f32 overflow (non-finite)"));
            }
            dst[..4].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::F64 => {
            let n = parse_finite_f64(val, path)?;
            dst[..8].copy_from_slice(&n.to_le_bytes());
        }
        FieldKind::EntityId => {
            if val.is_null() {
                dst[..8].fill(0);
            } else {
                let raw = val
                    .as_u64()
                    .ok_or_else(|| err("expected EntityId u64 or null"))?;
                if raw != 0 && EntityId::from_raw(raw).is_none() {
                    return Err(err("invalid EntityId generation 0"));
                }
                dst[..8].copy_from_slice(&raw.to_le_bytes());
            }
        }
        FieldKind::SymbolId => {
            let id = if let Some(s) = val.as_str() {
                symbols.intern_symbol(s)
            } else if let Some(raw) = val.as_u64().and_then(|v| u32::try_from(v).ok()) {
                SymbolId(raw)
            } else {
                return Err(err("expected string or SymbolId u32"));
            };
            dst[..4].copy_from_slice(&id.0.to_le_bytes());
        }
        FieldKind::Vec2 => write_f32_array(val, dst, 2, path)?,
        FieldKind::Vec3 => write_f32_array(val, dst, 3, path)?,
        FieldKind::Vec4 | FieldKind::Quat => write_f32_array(val, dst, 4, path)?,
        FieldKind::Mat4 => write_f32_array(val, dst, 16, path)?,
        FieldKind::IVec2 => write_i32_array(val, dst, 2, path)?,
        FieldKind::IVec3 | FieldKind::ChunkCoord => write_i32_array(val, dst, 3, path)?,
        FieldKind::Array { elem, len, stride } => {
            let arr = val.as_array().ok_or_else(|| err("expected array"))?;
            if arr.len() != len {
                return Err(CodecError {
                    path: path.to_string(),
                    message: format!("expected array of length {len}, got {}", arr.len()),
                });
            }
            let elem_size = elem.byte_size();
            for (i, item) in arr.iter().enumerate() {
                let start = i * stride;
                decode_field_json(
                    *elem,
                    item,
                    &mut dst[start..start + elem_size],
                    symbols,
                    &format!("{path}[{i}]"),
                )?;
            }
        }
        FieldKind::Record { fields, .. } => {
            let obj = val
                .as_object()
                .ok_or_else(|| err("expected record object"))?;
            for (k, v) in obj {
                let Some(f) = fields.iter().find(|f| f.name == k) else {
                    return Err(CodecError {
                        path: format!("{path}.{k}"),
                        message: format!("unknown record field `{k}`"),
                    });
                };
                decode_field_json(
                    f.kind,
                    v,
                    &mut dst[f.offset..f.offset + f.size],
                    symbols,
                    &format!("{path}.{k}"),
                )?;
            }
        }
        FieldKind::Enum { variants, .. } => {
            if let Some(unit_name) = val.as_str() {
                let Some(v) = variants.iter().find(|v| v.name == unit_name) else {
                    return Err(err(&format!("unknown enum variant `{unit_name}`")));
                };
                if !v.fields.is_empty() {
                    return Err(err(&format!(
                        "enum variant `{unit_name}` requires payload fields"
                    )));
                }
                dst.fill(0);
                dst[..4].copy_from_slice(&v.discriminant.to_le_bytes());
            } else if let Some(obj) = val.as_object() {
                if obj.len() != 1 {
                    return Err(err("expected single-key enum variant object"));
                }
                let (vname, payload) = obj.iter().next().expect("checked len == 1");
                let Some(v) = variants.iter().find(|v| v.name == vname) else {
                    return Err(err(&format!("unknown enum variant `{vname}`")));
                };
                let pobj = payload
                    .as_object()
                    .ok_or_else(|| err("expected object payload for enum variant"))?;
                dst.fill(0);
                dst[..4].copy_from_slice(&v.discriminant.to_le_bytes());
                for f in v.fields {
                    if let Some(fv) = pobj.get(f.name) {
                        decode_field_json(
                            f.kind,
                            fv,
                            &mut dst[f.offset..f.offset + f.size],
                            symbols,
                            &format!("{path}.{vname}.{}", f.name),
                        )?;
                    }
                }
            } else {
                return Err(err("expected enum variant string or single-key object"));
            }
        }
    }
    Ok(())
}

fn parse_finite_f64(val: &Json, path: &str) -> Result<f64, CodecError> {
    let n = val.as_f64().ok_or_else(|| CodecError {
        path: path.to_string(),
        message: "expected finite number".to_string(),
    })?;
    if !n.is_finite() {
        return Err(CodecError {
            path: path.to_string(),
            message: "non-finite float (NaN/Inf) rejected".to_string(),
        });
    }
    Ok(n)
}

fn read_f32_array(bytes: &[u8], count: usize) -> Json {
    let mut vals = Vec::with_capacity(count);
    for i in 0..count {
        let start = i * 4;
        let f = f32::from_le_bytes([
            bytes[start],
            bytes[start + 1],
            bytes[start + 2],
            bytes[start + 3],
        ]);
        vals.push(json!(f));
    }
    Json::Array(vals)
}

fn read_i32_array(bytes: &[u8], count: usize) -> Json {
    let mut vals = Vec::with_capacity(count);
    for i in 0..count {
        let start = i * 4;
        let n = i32::from_le_bytes([
            bytes[start],
            bytes[start + 1],
            bytes[start + 2],
            bytes[start + 3],
        ]);
        vals.push(json!(n));
    }
    Json::Array(vals)
}

fn write_f32_array(val: &Json, dst: &mut [u8], count: usize, path: &str) -> Result<(), CodecError> {
    let arr = val.as_array().ok_or_else(|| CodecError {
        path: path.to_string(),
        message: format!("expected float array of length {count}"),
    })?;
    if arr.len() != count {
        return Err(CodecError {
            path: path.to_string(),
            message: format!("expected length {count}, got {}", arr.len()),
        });
    }
    for (i, item) in arr.iter().enumerate() {
        let f = parse_finite_f64(item, path)? as f32;
        if !f.is_finite() {
            return Err(CodecError {
                path: path.to_string(),
                message: "f32 overflow".to_string(),
            });
        }
        dst[i * 4..i * 4 + 4].copy_from_slice(&f.to_le_bytes());
    }
    Ok(())
}

fn write_i32_array(val: &Json, dst: &mut [u8], count: usize, path: &str) -> Result<(), CodecError> {
    let arr = val.as_array().ok_or_else(|| CodecError {
        path: path.to_string(),
        message: format!("expected int array of length {count}"),
    })?;
    if arr.len() != count {
        return Err(CodecError {
            path: path.to_string(),
            message: format!("expected length {count}, got {}", arr.len()),
        });
    }
    for (i, item) in arr.iter().enumerate() {
        let n = item
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| CodecError {
                path: path.to_string(),
                message: "expected i32 element".to_string(),
            })?;
        dst[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
    }
    Ok(())
}

/// How one field maps from an old `SchemaDescriptor` to a new `SchemaDescriptor` (`HOT-3`, `D-8`).
#[derive(Clone, Copy, Debug)]
pub enum FieldMigrationOp {
    /// Identical `FieldKind`: copy `size` bytes if mutated from `old_authored`, else take `new_authored`.
    CopyExact {
        old_offset: usize,
        new_offset: usize,
        size: usize,
    },
    /// Lossless numeric widening (`i32 -> i64`, `f32 -> f64`, `i32 -> f64`, `u32 -> u64`).
    Widen {
        old_offset: usize,
        old_kind: FieldKind,
        new_offset: usize,
        new_kind: FieldKind,
    },
    /// New field or incompatible type change: take `new_authored` (prefab override or new schema default).
    TakeNewDefault {
        new_offset: usize,
        size: usize,
        type_changed_from: Option<&'static str>,
    },
}

/// Precomputed 3-way row migration plan between two versions of a component (`HOT-3`).
#[derive(Clone, Debug)]
pub struct MigrationPlan {
    pub slug: &'static str,
    pub old_size: usize,
    pub new_size: usize,
    pub old_default: Vec<u8>,
    pub new_default: Vec<u8>,
    pub ops: Vec<FieldMigrationOp>,
    pub notices: Vec<String>,
}

impl MigrationPlan {
    /// Compute the 3-way migration plan from `old` to `new`.
    #[must_use]
    pub fn compute(old: &SchemaDescriptor, new: &SchemaDescriptor) -> Self {
        let mut ops = Vec::with_capacity(new.fields.len());
        let mut notices = Vec::new();
        let old_default = old.default_bytes();
        let new_default = new.default_bytes();

        for nf in new.fields {
            if let Some(of) = old.field(nf.name) {
                if field_kinds_identical(of.kind, nf.kind) && of.size == nf.size {
                    ops.push(FieldMigrationOp::CopyExact {
                        old_offset: of.offset,
                        new_offset: nf.offset,
                        size: nf.size,
                    });
                } else if can_widen(of.kind, nf.kind) {
                    ops.push(FieldMigrationOp::Widen {
                        old_offset: of.offset,
                        old_kind: of.kind,
                        new_offset: nf.offset,
                        new_kind: nf.kind,
                    });
                } else {
                    notices.push(format!(
                        "{}.{}: incompatible type change ({} -> {}); resetting to default",
                        new.slug,
                        nf.name,
                        of.kind.tag(),
                        nf.kind.tag()
                    ));
                    ops.push(FieldMigrationOp::TakeNewDefault {
                        new_offset: nf.offset,
                        size: nf.size,
                        type_changed_from: Some(of.kind.tag()),
                    });
                }
            } else {
                ops.push(FieldMigrationOp::TakeNewDefault {
                    new_offset: nf.offset,
                    size: nf.size,
                    type_changed_from: None,
                });
            }
        }

        Self {
            slug: new.slug,
            old_size: old.size,
            new_size: new.size,
            old_default,
            new_default,
            ops,
            notices,
        }
    }

    /// Migrate a single entity's component bytes using the 3-way authored-vs-live rule (`D-8`):
    /// - `old_live`: current live bytes on the entity (`len == old_size`)
    /// - `old_authored`: optional previous authored bytes (`None` falls back to `self.old_default`)
    /// - `new_authored`: optional new authored bytes (`None` uses `self.new_default`)
    /// - `out_new`: output slice (`len == new_size`, pre-filled from `new_authored` or `new_default`)
    pub fn migrate_row(
        &self,
        old_live: &[u8],
        old_authored: Option<&[u8]>,
        new_authored: Option<&[u8]>,
        out_new: &mut [u8],
    ) {
        debug_assert_eq!(old_live.len(), self.old_size);
        debug_assert!(old_authored.is_none_or(|a| a.len() == self.old_size));
        debug_assert_eq!(out_new.len(), self.new_size);
        let target_base = new_authored.unwrap_or(&self.new_default);
        debug_assert_eq!(target_base.len(), self.new_size);
        let eff_old_authored = old_authored.or(Some(self.old_default.as_slice()));
        out_new.copy_from_slice(target_base);

        for op in &self.ops {
            match *op {
                FieldMigrationOp::CopyExact {
                    old_offset,
                    new_offset,
                    size,
                } => {
                    let live_slice = &old_live[old_offset..old_offset + size];
                    let untouched = eff_old_authored
                        .is_some_and(|auth| &auth[old_offset..old_offset + size] == live_slice);
                    if !untouched {
                        out_new[new_offset..new_offset + size].copy_from_slice(live_slice);
                    }
                }
                FieldMigrationOp::Widen {
                    old_offset,
                    old_kind,
                    new_offset,
                    new_kind,
                } => {
                    let old_size = old_kind.byte_size();
                    let new_size = new_kind.byte_size();
                    let live_slice = &old_live[old_offset..old_offset + old_size];
                    let untouched = eff_old_authored
                        .is_some_and(|auth| &auth[old_offset..old_offset + old_size] == live_slice);
                    if !untouched {
                        widen_bytes(
                            old_kind,
                            live_slice,
                            new_kind,
                            &mut out_new[new_offset..new_offset + new_size],
                        );
                    }
                }
                FieldMigrationOp::TakeNewDefault { .. } => {
                    // Already filled from `target_base` (`new_authored` or `new_default`).
                }
            }
        }
    }
}

fn field_kinds_identical(a: FieldKind, b: FieldKind) -> bool {
    a == b
}

const fn can_widen(from: FieldKind, to: FieldKind) -> bool {
    matches!(
        (from, to),
        (
            FieldKind::I8 | FieldKind::I16 | FieldKind::I32,
            FieldKind::I64
        ) | (FieldKind::I8 | FieldKind::I16, FieldKind::I32)
            | (
                FieldKind::U8 | FieldKind::U16 | FieldKind::U32,
                FieldKind::U64
            )
            | (FieldKind::U8 | FieldKind::U16, FieldKind::U32)
            | (FieldKind::F32, FieldKind::F64)
            | (
                FieldKind::I8 | FieldKind::I16 | FieldKind::I32,
                FieldKind::F64
            )
            | (FieldKind::I8 | FieldKind::I16, FieldKind::F32)
    )
}

fn widen_bytes(from: FieldKind, src: &[u8], to: FieldKind, dst: &mut [u8]) {
    match (from, to) {
        (FieldKind::I8, FieldKind::I32) => {
            dst.copy_from_slice(&i32::from(src[0] as i8).to_le_bytes());
        }
        (FieldKind::I16, FieldKind::I32) => {
            let v = i16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&i32::from(v).to_le_bytes());
        }
        (FieldKind::I8, FieldKind::I64) => {
            dst.copy_from_slice(&i64::from(src[0] as i8).to_le_bytes());
        }
        (FieldKind::I16, FieldKind::I64) => {
            let v = i16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&i64::from(v).to_le_bytes());
        }
        (FieldKind::I32, FieldKind::I64) => {
            let v = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            dst.copy_from_slice(&i64::from(v).to_le_bytes());
        }
        (FieldKind::U8, FieldKind::U32) => {
            dst.copy_from_slice(&u32::from(src[0]).to_le_bytes());
        }
        (FieldKind::U16, FieldKind::U32) => {
            let v = u16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&u32::from(v).to_le_bytes());
        }
        (FieldKind::U8, FieldKind::U64) => {
            dst.copy_from_slice(&u64::from(src[0]).to_le_bytes());
        }
        (FieldKind::U16, FieldKind::U64) => {
            let v = u16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&u64::from(v).to_le_bytes());
        }
        (FieldKind::U32, FieldKind::U64) => {
            let v = u32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            dst.copy_from_slice(&u64::from(v).to_le_bytes());
        }
        (FieldKind::F32, FieldKind::F64) => {
            let v = f32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            dst.copy_from_slice(&f64::from(v).to_le_bytes());
        }
        (FieldKind::I8, FieldKind::F32) => {
            dst.copy_from_slice(&f32::from(src[0] as i8).to_le_bytes());
        }
        (FieldKind::I16, FieldKind::F32) => {
            let v = i16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&f32::from(v).to_le_bytes());
        }
        (FieldKind::I8, FieldKind::F64) => {
            dst.copy_from_slice(&f64::from(src[0] as i8).to_le_bytes());
        }
        (FieldKind::I16, FieldKind::F64) => {
            let v = i16::from_le_bytes([src[0], src[1]]);
            dst.copy_from_slice(&f64::from(v).to_le_bytes());
        }
        (FieldKind::I32, FieldKind::F64) => {
            let v = i32::from_le_bytes([src[0], src[1], src[2], src[3]]);
            dst.copy_from_slice(&f64::from(v).to_le_bytes());
        }
        _ => {}
    }
}

/// Validate that all float fields inside `bytes` are finite (`!NaN && !Inf`).
pub fn validate_finite_bytes(schema: &SchemaDescriptor, bytes: &[u8]) -> Result<(), CodecError> {
    if bytes.len() != schema.size {
        return Err(CodecError {
            path: schema.slug.to_string(),
            message: "component byte slice length mismatch".to_string(),
        });
    }
    for f in schema.fields {
        check_field_finite(
            f,
            &bytes[f.offset..f.offset + f.size],
            &format!("{}.{}", schema.slug, f.name),
        )?;
    }
    Ok(())
}

fn check_field_finite(field: &FieldDescriptor, bytes: &[u8], path: &str) -> Result<(), CodecError> {
    check_kind_finite(field.kind, bytes, path)
}

fn check_kind_finite(kind: FieldKind, bytes: &[u8], path: &str) -> Result<(), CodecError> {
    match kind {
        FieldKind::F32 => {
            let v = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if !v.is_finite() {
                return Err(CodecError {
                    path: path.to_string(),
                    message: "non-finite f32 value".to_string(),
                });
            }
        }
        FieldKind::F64 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes[..8]);
            if !f64::from_le_bytes(arr).is_finite() {
                return Err(CodecError {
                    path: path.to_string(),
                    message: "non-finite f64 value".to_string(),
                });
            }
        }
        FieldKind::Vec2 => check_f32_slice_finite(&bytes[..8], path)?,
        FieldKind::Vec3 => check_f32_slice_finite(&bytes[..12], path)?,
        FieldKind::Vec4 | FieldKind::Quat => check_f32_slice_finite(&bytes[..16], path)?,
        FieldKind::Mat4 => check_f32_slice_finite(&bytes[..64], path)?,
        FieldKind::Array { elem, len, stride } => {
            let elem_size = elem.byte_size();
            for i in 0..len {
                let start = i * stride;
                check_kind_finite(*elem, &bytes[start..start + elem_size], path)?;
            }
        }
        FieldKind::Record { fields, .. } => {
            for f in fields {
                check_field_finite(f, &bytes[f.offset..f.offset + f.size], path)?;
            }
        }
        FieldKind::Enum { variants, .. } => {
            let disc = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            if let Some(v) = variants.iter().find(|v| v.discriminant == disc) {
                for f in v.fields {
                    check_field_finite(f, &bytes[f.offset..f.offset + f.size], path)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_f32_slice_finite(bytes: &[u8], path: &str) -> Result<(), CodecError> {
    for chunk in bytes.as_chunks::<4>().0 {
        let v = f32::from_le_bytes(*chunk);
        if !v.is_finite() {
            return Err(CodecError {
                path: path.to_string(),
                message: "non-finite float vector component".to_string(),
            });
        }
    }
    Ok(())
}
