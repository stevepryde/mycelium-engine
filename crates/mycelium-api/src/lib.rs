//! Public API imported by `game-logic` crates (`mycelium-api`).
//! Must never transitively depend on `wgpu`, `sgl-3d`, `sgl-2d`, `winit`, `rodio`, or `tokio` (`ARCH-2`).

extern crate self as mycelium_api;

pub mod builtins;
pub mod graphics;
pub mod input;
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
    AudioEmitter3d, Camera3d, Collider3d, CollisionEvent3d, ColorGradingSection3d, CrushEvent3d,
    DirectionalLight3d, Environment3d, Mesh3d, Mover2d, Mover3d, NavAgent3d, PointSpotLight3d,
    Sprite2d, Text2d, Transform2d, Transform3d, WorldTransform3d,
};
pub use graphics::*;
pub use input::{MAX_AIM_PITCH_RAD, PlayerAim};
pub use module::{
    ChunkGenCtx, ChunkGenOutput, ClientIntent, Component, ComponentBinding, EntityBuilder, Event,
    LOGIC_ABI_VERSION, LOGIC_MODULE_MAGIC, LogicModuleHeader, LogicVTable, ProbeDescriptor,
    ProbeOutcome, ProcGenDescriptor, ProcMeshData, RayHit3d, ScatterPlacement, SimRole, SystemCtx,
    SystemDescriptor, SystemDomain, SystemPhase, TerrainSample, Tune, TunerBinding, WorldHost,
    builtin_component_bindings, builtin_event_schemas, builtin_tuner_bindings, engine_api_hash,
    rustc_version_hash,
};
pub use mycelium_schema::{
    AssetId, BlobId, ChunkCoord, ComponentFlags, ComponentId, EntityFlags, EntityId, LineageId,
    PodEntityId, SymbolId,
};
pub use spatial::{
    ChunkVisualMesh, EmptySpatialNavBackend, GroundHit3d, LAYER_ACTOR, LAYER_ALL, LAYER_SENSOR,
    LAYER_WINDOW_BLOCK_SHOT, LAYER_WORLD_SOLID, NavAgentProfile, NavIslandSummary, NavQueryBackend,
    OverlapHit3d, SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
pub use values::SchemaValueType;

pub mod prelude {
    pub use glam::{IVec2, IVec3, Mat4, Quat, Vec2, Vec3, Vec4};

    pub use crate::graphics::*;
    pub use crate::{
        AssetId, AudioEmitter3d, BlobId, Camera3d, ChunkCoord, ChunkGenCtx, ChunkGenOutput,
        ClientIntent, Collider3d, CollisionEvent3d, ColorGradingSection3d, Component, CrushEvent3d,
        DirectionalLight3d, EntityFlags, EntityId, Environment3d, Event, GroundHit3d, LAYER_ACTOR,
        LAYER_ALL, LAYER_SENSOR, LAYER_WINDOW_BLOCK_SHOT, LAYER_WORLD_SOLID, LineageId,
        MAX_AIM_PITCH_RAD, Mesh3d, Mover2d, Mover3d, NavAgent3d, OverlapHit3d, PlayerAim,
        PodEntityId, PointSpotLight3d, ProbeDescriptor, ProbeOutcome, ProcGenDescriptor, RayHit3d,
        SchemaValue, SimRole, SphereCastHit3d, Sprite2d, SymbolId, SystemCtx, SystemDescriptor,
        SystemDomain, SystemPhase, Text2d, Transform2d, Transform3d, Tune, WorldPos3d,
        WorldTransform3d, export_game,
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

    #[test]
    fn sgl017_components_and_tuners_fit_stack_budget_and_roundtrip() {
        assert!(core::mem::size_of::<GraphicsSettings3d>() <= 512);
        assert!(core::mem::size_of::<Environment3d>() <= 512);
        assert!(core::mem::size_of::<PointSpotLight3d>() <= 512);
        assert!(core::mem::size_of::<Mesh3d>() <= 512);
        assert!(core::mem::size_of::<Decal3d>() <= 512);
        assert!(core::mem::size_of::<LiveSpecularProbe3d>() <= 512);
        assert!(core::mem::size_of::<Glow3d>() <= 512);

        // Verify GraphicsSettings3d presets and non-replicated flag.
        assert!(
            !<GraphicsSettings3d as Component>::SCHEMA
                .flags
                .contains(crate::ComponentFlags::REPLICATED)
        );
        assert_eq!(GraphicsSettings3d::default(), GraphicsSettings3d::high());
        assert_eq!(GraphicsSettings3d::low().preset, RenderPreset3d::Low as u32);
        assert_eq!(
            GraphicsSettings3d::ultra().dynamic_gi,
            DynamicGiQuality3d::Ultra as u32
        );
        assert_eq!(
            GraphicsSettings3d::medium().reflection_method,
            ReflectionMethod3d::Crystal as u32
        );

        // Verify Environment3d indoor_tight helper and Tune round-trip.
        let env = Environment3d::indoor_tight([0.40, 0.95, 2.20, 8.0], 10, 6);
        let mut env_bytes = vec![0u8; <Environment3d as Tune>::SCHEMA.size];
        env.write_tune_bytes(&mut env_bytes);
        assert_eq!(Environment3d::read_tune_bytes(&env_bytes), env);

        // Verify Mesh3d::shadow_only, PointSpotLight3d, Decal3d, LiveSpecularProbe3d, Glow3d.
        let mesh = Mesh3d {
            visible: false,
            shadow_only: true,
            casts_shadow: true,
            ..Default::default()
        };
        let mut mesh_bytes = vec![0u8; Mesh3d::SCHEMA.size];
        mesh.write_component_bytes(&mut mesh_bytes);
        assert_eq!(Mesh3d::read_component_bytes(&mesh_bytes), mesh);

        let decal = Decal3d {
            base_color_map: AssetId::from_path("assets/decals/scorch.png"),
            normal_fade: 0.5,
            ..Default::default()
        };
        let mut decal_bytes = vec![0u8; Decal3d::SCHEMA.size];
        decal.write_component_bytes(&mut decal_bytes);
        assert_eq!(Decal3d::read_component_bytes(&decal_bytes), decal);

        let probe = LiveSpecularProbe3d::default();
        let mut probe_bytes = vec![0u8; LiveSpecularProbe3d::SCHEMA.size];
        probe.write_component_bytes(&mut probe_bytes);
        assert_eq!(
            LiveSpecularProbe3d::read_component_bytes(&probe_bytes),
            probe
        );

        let glow = Glow3d {
            shape: GlowShape3d::TaperedPlume as u32,
            ..Default::default()
        };
        let mut glow_bytes = vec![0u8; Glow3d::SCHEMA.size];
        glow.write_component_bytes(&mut glow_bytes);
        assert_eq!(Glow3d::read_component_bytes(&glow_bytes), glow);

        // Ensure all 4 new components + 2 built-in tuners are registered.
        let comp_slugs: Vec<&str> = crate::builtin_component_bindings()
            .iter()
            .map(|b| b.schema.slug)
            .collect();
        for slug in [
            "graphics_settings3d",
            "decal3d",
            "live_specular_probe3d",
            "glow3d",
            "point_spot_light3d",
        ] {
            assert!(
                comp_slugs.contains(&slug),
                "missing builtin component {slug}"
            );
        }
        let tuner_slugs: Vec<&str> = crate::builtin_tuner_bindings()
            .iter()
            .map(|b| b.schema.slug)
            .collect();
        assert!(tuner_slugs.contains(&"environment3d"));
        assert!(tuner_slugs.contains(&"graphics_settings3d"));
    }
}
