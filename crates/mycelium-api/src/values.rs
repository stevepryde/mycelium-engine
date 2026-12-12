//! Safe byte-slice encoders/decoders for `#[repr(C)]` component fields (`ECS-3`).

use glam::{IVec2, IVec3, Mat4, Quat, Vec2, Vec3, Vec4};
use mycelium_schema::{AssetId, BlobId, ChunkCoord, EntityId, FieldKind, PodEntityId, SymbolId};

/// Trait implemented by all allowed `#[repr(C)]` component/event field types (`ECS-3`).
pub trait SchemaValueType: Copy + Send + Sync + 'static {
    const FIELD_KIND: FieldKind;

    fn read_le(bytes: &[u8]) -> Self;
    fn write_le(&self, bytes: &mut [u8]);
}

impl SchemaValueType for bool {
    const FIELD_KIND: FieldKind = FieldKind::Bool;

    #[inline]
    fn read_le(bytes: &[u8]) -> Self {
        bytes[0] != 0
    }

    #[inline]
    fn write_le(&self, bytes: &mut [u8]) {
        bytes[0] = u8::from(*self);
    }
}

macro_rules! impl_int_schema_value {
    ($ty:ty, $kind:ident, $sz:literal) => {
        impl SchemaValueType for $ty {
            const FIELD_KIND: FieldKind = FieldKind::$kind;

            #[inline]
            fn read_le(bytes: &[u8]) -> Self {
                let mut arr = [0u8; $sz];
                arr.copy_from_slice(&bytes[..$sz]);
                <$ty>::from_le_bytes(arr)
            }

            #[inline]
            fn write_le(&self, bytes: &mut [u8]) {
                bytes[..$sz].copy_from_slice(&self.to_le_bytes());
            }
        }
    };
}

impl_int_schema_value!(u8, U8, 1);
impl_int_schema_value!(i8, I8, 1);
impl_int_schema_value!(u16, U16, 2);
impl_int_schema_value!(i16, I16, 2);
impl_int_schema_value!(u32, U32, 4);
impl_int_schema_value!(i32, I32, 4);
impl_int_schema_value!(u64, U64, 8);
impl_int_schema_value!(i64, I64, 8);
impl_int_schema_value!(f32, F32, 4);
impl_int_schema_value!(f64, F64, 8);

macro_rules! impl_pod_schema_value {
    ($ty:ty, $kind:ident) => {
        impl SchemaValueType for $ty {
            const FIELD_KIND: FieldKind = FieldKind::$kind;

            #[inline]
            fn read_le(bytes: &[u8]) -> Self {
                bytemuck::pod_read_unaligned(&bytes[..core::mem::size_of::<$ty>()])
            }

            #[inline]
            fn write_le(&self, bytes: &mut [u8]) {
                bytes[..core::mem::size_of::<$ty>()].copy_from_slice(bytemuck::bytes_of(self));
            }
        }
    };
}

impl_pod_schema_value!(Vec2, Vec2);
impl_pod_schema_value!(Vec3, Vec3);
impl_pod_schema_value!(Vec4, Vec4);
impl_pod_schema_value!(IVec2, IVec2);
impl_pod_schema_value!(IVec3, IVec3);
impl_pod_schema_value!(Quat, Quat);
impl_pod_schema_value!(Mat4, Mat4);
impl_pod_schema_value!(ChunkCoord, ChunkCoord);
impl_pod_schema_value!(PodEntityId, EntityId);
impl_pod_schema_value!(SymbolId, SymbolId);
impl_pod_schema_value!(AssetId, AssetId);
impl_pod_schema_value!(BlobId, BlobId);

impl SchemaValueType for Option<EntityId> {
    const FIELD_KIND: FieldKind = FieldKind::EntityId;

    #[inline]
    fn read_le(bytes: &[u8]) -> Self {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(&bytes[..8]);
        EntityId::from_raw(u64::from_le_bytes(arr))
    }

    #[inline]
    fn write_le(&self, bytes: &mut [u8]) {
        let raw = self.map_or(0u64, EntityId::raw);
        bytes[..8].copy_from_slice(&raw.to_le_bytes());
    }
}

impl<T: SchemaValueType + Default, const N: usize> SchemaValueType for [T; N] {
    const FIELD_KIND: FieldKind = FieldKind::Array {
        elem: &T::FIELD_KIND,
        len: N,
        stride: core::mem::size_of::<T>(),
    };

    #[inline]
    fn read_le(bytes: &[u8]) -> Self {
        let stride = core::mem::size_of::<T>();
        core::array::from_fn(|i| T::read_le(&bytes[i * stride..(i + 1) * stride]))
    }

    #[inline]
    fn write_le(&self, bytes: &mut [u8]) {
        let stride = core::mem::size_of::<T>();
        for (i, item) in self.iter().enumerate() {
            item.write_le(&mut bytes[i * stride..(i + 1) * stride]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SchemaValueType, Vec3};

    #[test]
    fn reads_vector_from_unaligned_field_bytes() {
        // Byte buffers need not inherit the alignment of the original component.
        // A one-byte prefix here makes the field unaligned on every allocation.
        #[repr(align(16))]
        struct Record([u8; 13]);
        let record = Record([
            0xff, 0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0xc0, 0x00, 0x00, 0x00, 0x3f,
        ]);
        assert_eq!(Vec3::read_le(&record.0[1..]), Vec3::new(1.0, -2.0, 0.5));
    }
}
