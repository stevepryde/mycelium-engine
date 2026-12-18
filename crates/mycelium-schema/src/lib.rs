//! Value-only `#[repr(C)]` component schemas, layout hashes, JSON reflection codecs,
//! and 3-way live reload field migration (`mycelium-schema`).

pub mod bundle;
pub mod codec;
pub mod descriptor;
pub mod ids;
pub mod input;

pub use bundle::{
    BUNDLE_ALIGNMENT, BUNDLE_FILENAME, BUNDLE_MAGIC, BUNDLE_VERSION, BundleEntry, BundleReader,
};
pub use codec::{
    CodecError, FieldMigrationOp, MigrationPlan, RawSymbolResolver, SymbolResolver,
    decode_component_json_patch, decode_field_json, encode_component_json, encode_field_json,
    validate_finite_bytes,
};
pub use descriptor::{
    FieldDescriptor, FieldInfo, FieldKind, SchemaDescriptor, SchemaInfo, TuneRange, TuneRangeInfo,
    VariantDescriptor,
};
pub use ids::{
    AssetId, BlobId, ChunkCoord, ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId,
    PodEntityId, SymbolId, fnv1a_64, normalize_asset_path,
};
pub use input::{
    AxisDir, GamepadAxisToken, GamepadButtonToken, InputBinding, InputConfig, KeyToken,
    MouseButtonToken, default_action_bindings, validate_action_bindings,
};

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sgl_core::StateHasher;

    use super::*;

    fn health_v1_default(buf: &mut [u8]) {
        buf.fill(0);
        buf[0..4].copy_from_slice(&100_i32.to_le_bytes());
        buf[4] = 1; // alive = true (bytes 5..8 are padding!)
    }

    static HEALTH_V1_FIELDS: &[FieldDescriptor] = &[
        FieldDescriptor {
            name: "hp",
            kind: FieldKind::I32,
            offset: 0,
            size: 4,
            tune: None,
        },
        FieldDescriptor {
            name: "alive",
            kind: FieldKind::Bool,
            offset: 4,
            size: 1,
            tune: None,
        },
    ];

    static HEALTH_V1: SchemaDescriptor = SchemaDescriptor::new(
        "health",
        8,
        4,
        ComponentFlags::REPLICATED,
        HEALTH_V1_FIELDS,
        health_v1_default,
        false,
    );

    fn health_v2_default(buf: &mut [u8]) {
        buf.fill(0);
        buf[0..8].copy_from_slice(&150_i64.to_le_bytes()); // widened hp default 150
        buf[8..12].copy_from_slice(&25.0_f32.to_le_bytes()); // added armor default 25.0
        buf[12] = 1;
    }

    static HEALTH_V2_FIELDS: &[FieldDescriptor] = &[
        FieldDescriptor {
            name: "hp",
            kind: FieldKind::I64,
            offset: 0,
            size: 8,
            tune: None,
        },
        FieldDescriptor {
            name: "armor",
            kind: FieldKind::F32,
            offset: 8,
            size: 4,
            tune: Some(TuneRange {
                min: 0.0,
                max: 200.0,
                step: 1.0,
                unit: "",
            }),
        },
        FieldDescriptor {
            name: "alive",
            kind: FieldKind::Bool,
            offset: 12,
            size: 1,
            tune: None,
        },
    ];

    static HEALTH_V2: SchemaDescriptor = SchemaDescriptor::new(
        "health",
        16,
        8,
        ComponentFlags::REPLICATED,
        HEALTH_V2_FIELDS,
        health_v2_default,
        false,
    );

    #[test]
    fn entity_id_generational_encoding() {
        assert!(EntityId::new(0, 0).is_none());
        let id = EntityId::new(42, 7).expect("non-zero generation");
        assert_eq!(id.slot(), 42);
        assert_eq!(id.generation(), 7);
        assert_eq!(EntityId::from_raw(id.raw()), Some(id));

        let pod = PodEntityId::some(id);
        assert_eq!(pod.get(), Some(id));
        assert!(PodEntityId::NONE.is_none());
    }

    #[test]
    fn canonical_digest_skips_padding_and_normalizes_neg_zero() {
        let mut a = HEALTH_V1.default_bytes();
        let mut b = HEALTH_V1.default_bytes();
        // Dirty uninitialized padding bytes 5..8 in `b`.
        b[5] = 0xAA;
        b[6] = 0xBB;
        b[7] = 0xCC;

        let mut ha = StateHasher::new();
        let mut hb = StateHasher::new();
        HEALTH_V1.hash_canonical_bytes(&a, &mut ha);
        HEALTH_V1.hash_canonical_bytes(&b, &mut hb);
        let da = ha.finish();
        assert_eq!(da, hb.finish());

        // Mutating an actual declared field changes the digest.
        a[0..4].copy_from_slice(&99_i32.to_le_bytes());
        let mut hc = StateHasher::new();
        HEALTH_V1.hash_canonical_bytes(&a, &mut hc);
        assert_ne!(da, hc.finish());
    }

    #[test]
    fn json_codec_roundtrip_and_nan_rejection() {
        let mut raw = HEALTH_V2.default_bytes();
        let mut syms = RawSymbolResolver;
        decode_component_json_patch(
            &HEALTH_V2,
            &json!({ "hp": 80, "armor": 12.5, "alive": false }),
            &mut raw,
            &mut syms,
        )
        .expect("valid patch");
        let encoded = encode_component_json(&HEALTH_V2, &raw, &syms);
        assert_eq!(encoded, json!({ "hp": 80, "armor": 12.5, "alive": false }));

        // Corrupt armor with NaN bytes and verify `validate_finite_bytes` traps it.
        raw[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(validate_finite_bytes(&HEALTH_V2, &raw).is_err());
    }

    #[test]
    fn three_way_migration_preserves_mutated_and_updates_untouched() {
        let plan = MigrationPlan::compute(&HEALTH_V1, &HEALTH_V2);
        let old_authored = HEALTH_V1.default_bytes(); // hp = 100, alive = true
        let new_authored = HEALTH_V2.default_bytes(); // hp = 150, armor = 25.0, alive = true

        // Entity A never took damage (still holds old_authored hp = 100): moves to new authored 150!
        let mut out_a = vec![0u8; HEALTH_V2.size];
        plan.migrate_row(
            &old_authored,
            Some(&old_authored),
            Some(&new_authored),
            &mut out_a,
        );
        let syms = RawSymbolResolver;
        assert_eq!(
            encode_component_json(&HEALTH_V2, &out_a, &syms),
            json!({ "hp": 150, "armor": 25.0, "alive": true })
        );

        // Entity B took damage during gameplay (hp = 37): keeps widened 37_i64 and gains armor = 25.0!
        let mut live_b = old_authored.clone();
        live_b[0..4].copy_from_slice(&37_i32.to_le_bytes());
        let mut out_b = vec![0u8; HEALTH_V2.size];
        plan.migrate_row(
            &live_b,
            Some(&old_authored),
            Some(&new_authored),
            &mut out_b,
        );
        assert_eq!(
            encode_component_json(&HEALTH_V2, &out_b, &syms),
            json!({ "hp": 37, "armor": 25.0, "alive": true })
        );

        // Imperatively spawned entities (`old_authored == None`) fall back to `plan.old_default`:
        // untouched default hp=100 upgrades to 150, while gameplay-mutated hp=37 is preserved!
        let mut out_imp_untouched = vec![0u8; HEALTH_V2.size];
        plan.migrate_row(&old_authored, None, None, &mut out_imp_untouched);
        assert_eq!(
            encode_component_json(&HEALTH_V2, &out_imp_untouched, &syms),
            json!({ "hp": 150, "armor": 25.0, "alive": true })
        );

        let mut out_imp_mutated = vec![0u8; HEALTH_V2.size];
        plan.migrate_row(&live_b, None, None, &mut out_imp_mutated);
        assert_eq!(
            encode_component_json(&HEALTH_V2, &out_imp_mutated, &syms),
            json!({ "hp": 37, "armor": 25.0, "alive": true })
        );
    }

    #[test]
    fn asset_id_const_path_normalization_and_codec_roundtrip() {
        const A: AssetId = AssetId::from_path("assets/textures/grime.png");
        const B: AssetId = AssetId::from_path("./assets/textures/grime.png");
        const C: AssetId = AssetId::from_path("/assets\\textures\\grime.png");
        const EMPTY1: AssetId = AssetId::from_path("");
        const EMPTY2: AssetId = AssetId::from_path("./");
        assert_eq!(A, B);
        assert_eq!(A, C);
        assert!(!A.is_none());
        assert_eq!(EMPTY1, AssetId::NONE);
        assert_eq!(EMPTY2, AssetId::NONE);
        assert_eq!(
            normalize_asset_path("./assets\\textures\\grime.png").as_ref(),
            "assets/textures/grime.png"
        );

        struct MapResolver {
            paths: std::collections::HashMap<AssetId, String>,
        }
        impl SymbolResolver for MapResolver {
            fn resolve_symbol(&self, _id: SymbolId) -> Option<&str> {
                None
            }
            fn intern_symbol(&mut self, text: &str) -> SymbolId {
                self.paths
                    .insert(AssetId::from_path(text), text.to_string());
                SymbolId(1)
            }
            fn resolve_asset_path(&self, id: AssetId) -> Option<&str> {
                self.paths.get(&id).map(String::as_str)
            }
        }

        let mut resolver = MapResolver {
            paths: std::collections::HashMap::new(),
        };
        let mut buf = [0u8; 8];
        decode_field_json(
            FieldKind::AssetId,
            &json!("./assets\\textures\\grime.png"),
            &mut buf,
            &mut resolver,
            "decal.base_color_map",
        )
        .expect("decode path string");
        assert_eq!(AssetId(u64::from_le_bytes(buf)), A);
        assert_eq!(
            encode_field_json(FieldKind::AssetId, &buf, &resolver),
            json!("assets/textures/grime.png")
        );

        // Numeric u64 and `"none"` also decode cleanly.
        decode_field_json(
            FieldKind::AssetId,
            &json!("none"),
            &mut buf,
            &mut resolver,
            "decal.base_color_map",
        )
        .expect("decode none");
        assert_eq!(AssetId(u64::from_le_bytes(buf)), AssetId::NONE);

        decode_field_json(
            FieldKind::AssetId,
            &json!(12345u64),
            &mut buf,
            &mut resolver,
            "decal.base_color_map",
        )
        .expect("decode raw u64");
        assert_eq!(AssetId(u64::from_le_bytes(buf)), AssetId(12345));
        assert_eq!(
            encode_field_json(FieldKind::AssetId, &buf, &resolver),
            json!(12345u64)
        );
    }

    #[test]
    fn bundle_reader_zero_copy_arc_lookup_and_hash_verify() {
        let payload = b"hello shared bundle";
        let hash = *blake3::hash(payload).as_bytes();
        let path = "assets/hello.txt";
        let mut out = Vec::new();
        out.extend_from_slice(BUNDLE_MAGIC);
        out.extend_from_slice(&BUNDLE_VERSION.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        let data_offset = 128u64;
        out.extend_from_slice(&data_offset.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        out.extend_from_slice(&hash);
        out.resize(data_offset as usize, 0);
        out.extend_from_slice(payload);
        out.resize(192, 0);

        let arc: std::sync::Arc<[u8]> = std::sync::Arc::from(out);
        let reader = BundleReader::from_arc(std::sync::Arc::clone(&arc)).expect("parse bundle");
        assert!(std::sync::Arc::ptr_eq(reader.as_arc(), &arc));
        assert_eq!(reader.get_str(path).unwrap(), Some("hello shared bundle"));
        reader.verify_hashes().expect("valid hashes");
    }
}

/// Optional RON header shared by the runtime and offline WGSL validator.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SurfaceOptions {
    pub displacement_bound: f32,
    pub reflective_blend: bool,
    pub transmission: f32,
    pub ior: f32,
    pub ray_alpha_cutoff: Option<f32>,
    pub resources: Vec<String>,
}

impl SurfaceOptions {
    pub const PREFIX: &'static str = "// mycelium:";
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.displacement_bound.is_finite() || self.displacement_bound < 0. {
            return Err("displacement_bound must be finite and nonnegative");
        }
        if !self.transmission.is_finite()
            || !self.ior.is_finite()
            || (self.ior != 0. && self.ior < 1.)
        {
            return Err("transmission must be finite and ior must be zero or at least one");
        }
        if let Some(cutoff) = self.ray_alpha_cutoff
            && (!cutoff.is_finite() || !(0.0..=1.0).contains(&cutoff))
        {
            return Err("ray_alpha_cutoff must be finite and in 0..=1");
        }
        for (index, resource) in self.resources.iter().enumerate() {
            if !matches!(resource.as_str(), "water_field" | "water_shore" | "ocean")
                || self.resources[..index].contains(resource)
            {
                return Err("resources may name water_field, water_shore, and ocean once each");
            }
        }
        Ok(())
    }
}
