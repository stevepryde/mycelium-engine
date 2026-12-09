//! Public API imported by `game-logic` crates (`mycelium-api`).
//! Must never transitively depend on `wgpu`, `sgl-3d`, `sgl-2d`, `winit`, `rodio`, or `tokio` (`ARCH-2`).

extern crate self as mycelium_api;

pub mod builtins;
pub mod module;
pub mod spatial;
pub mod values;

pub use bytemuck;
pub use glam;
pub use mycelium_macros::{ClientIntent, Component, Event, SchemaValue, Tune};
pub use mycelium_schema as schema;
pub use sgl_core;
pub use sgl_physics;

pub use builtins::{
    AudioEmitter3d, Camera3d, Collider3d, CollisionEvent3d, DirectionalLight3d, Environment3d,
    Mesh3d, Mover2d, Mover3d, NavAgent3d, PointSpotLight3d, Sprite2d, Text2d, Transform2d,
    Transform3d, WorldTransform3d,
};
pub use module::{
    ChunkGenCtx, ChunkGenOutput, ClientIntent, Component, ComponentBinding, EntityBuilder, Event,
    LOGIC_ABI_VERSION, LOGIC_MODULE_MAGIC, LogicModuleHeader, LogicVTable, ProbeDescriptor,
    ProbeOutcome, ProcGenDescriptor, ProcMeshData, RayHit3d, ScatterPlacement, SimRole, SystemCtx,
    SystemDescriptor, SystemDomain, SystemPhase, TerrainSample, Tune, WorldHost,
    builtin_component_bindings, builtin_event_schemas, engine_api_hash, rustc_version_hash,
};
pub use mycelium_schema::{
    AssetId, BlobId, ChunkCoord, ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId,
    PodEntityId, SymbolId,
};
pub use spatial::{
    ChunkVisualMesh, EmptySpatialNavBackend, GroundHit3d, NavAgentProfile, NavIslandSummary,
    NavQueryBackend, SpatialQueryBackend, WorldPos3d,
};
pub use values::SchemaValueType;

pub mod prelude {
    pub use glam::{IVec2, IVec3, Mat4, Quat, Vec2, Vec3, Vec4};

    pub use crate::{
        AssetId, AudioEmitter3d, BlobId, Camera3d, ChunkCoord, ChunkGenCtx, ChunkGenOutput,
        ClientIntent, Collider3d, CollisionEvent3d, Component, DirectionalLight3d, EntityFlags,
        EntityId, Environment3d, Event, LineageId, Mesh3d, Mover2d, Mover3d, NavAgent3d,
        PodEntityId, PointSpotLight3d, ProbeDescriptor, ProbeOutcome, ProcGenDescriptor,
        SchemaValue, SimRole, Sprite2d, SymbolId, SystemCtx, SystemDescriptor, SystemDomain,
        SystemPhase, Text2d, Transform2d, Transform3d, Tune, WorldTransform3d, export_game,
    };
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::prelude::*;
    use crate::schema::{RawSymbolResolver, encode_component_json};

    #[derive(Clone, Copy, Debug, Default, PartialEq, SchemaValue)]
    #[repr(C)]
    struct DamageRange {
        pub min_dmg: f32,
        pub max_dmg: f32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    #[component(slug = "weapon_stats", replicated)]
    #[repr(C)]
    struct WeaponStats {
        #[tune(min = 0.1, max = 10.0, step = 0.1, unit = "s")]
        pub cooldown: f32,
        pub ammo: i32,
        pub owner: Option<EntityId>,
        pub range: DamageRange,
        pub jammed: bool,
    }

    impl Default for WeaponStats {
        fn default() -> Self {
            Self {
                cooldown: 0.75,
                ammo: 30,
                owner: None,
                range: DamageRange {
                    min_dmg: 10.0,
                    max_dmg: 22.5,
                },
                jammed: false,
            }
        }
    }

    fn dummy_system(_ctx: &mut SystemCtx<'_>) {}

    export_game!(
        components: [WeaponStats],
        events: [],
        tuners: [],
        systems: [SystemDescriptor::new("weapon_tick", dummy_system)],
        procgen: [],
        probes: [],
    );

    #[test]
    fn derive_component_roundtrips_bytes_and_json_and_vtable_validates() {
        let vtable = logic_vtable();
        assert!(
            vtable
                .header
                .verify_compatible(&crate::LogicModuleHeader::current())
                .is_ok()
        );
        assert_eq!(vtable.components.len(), 1);
        assert_eq!(vtable.systems.len(), 1);

        let owner = EntityId::new(9, 2).unwrap();
        let w = WeaponStats {
            cooldown: 1.25,
            ammo: 12,
            owner: Some(owner),
            range: DamageRange {
                min_dmg: 15.0,
                max_dmg: 30.0,
            },
            jammed: true,
        };
        let mut bytes = vec![0u8; WeaponStats::SCHEMA.size];
        w.write_component_bytes(&mut bytes);
        let decoded = WeaponStats::read_component_bytes(&bytes);
        assert_eq!(decoded, w);

        let json_val = encode_component_json(&WeaponStats::SCHEMA, &bytes, &RawSymbolResolver);
        assert_eq!(
            json_val,
            json!({
                "cooldown": 1.25,
                "ammo": 12,
                "owner": owner.raw(),
                "range": { "min_dmg": 15.0, "max_dmg": 30.0 },
                "jammed": true
            })
        );
    }

    #[test]
    fn world_transform3d_normalizes_and_computes_chunk_relative_offsets() {
        let mut t = WorldTransform3d {
            chunk: ChunkCoord::new(10_000, 0, -10_000),
            local_position: Vec3::new(35.5, -2.0, 10.0),
            ..Default::default()
        };
        t.normalize(32.0);
        assert_eq!(t.chunk, ChunkCoord::new(10_001, -1, -10_000));
        assert!((t.local_position.x - 3.5).abs() < 1e-5);
        assert!((t.local_position.y - 30.0).abs() < 1e-5);

        let rel = t.relative_to_chunk(ChunkCoord::new(10_000, 0, -10_000), 32.0);
        assert!((rel - Vec3::new(35.5, -2.0, 10.0)).length() < 1e-4);
    }
}
