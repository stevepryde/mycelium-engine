//! Public API imported by `game-logic` crates (`mycelium-api`).
//! Must never transitively depend on `wgpu`, `sgl-3d`, `sgl-2d`, `winit`, `rodio`, or `tokio` (`ARCH-2`).

extern crate self as mycelium_api;

pub mod builtins;
mod fx;
pub mod graphics;
pub mod input;
pub mod module;
pub mod spatial;
pub mod values;
mod water;

pub use bytemuck;
pub use glam;
pub use mycelium_macros::{ClientIntent, Component, Event, SchemaValue, Tune};
pub use mycelium_schema as schema;
pub use sgl_core;
pub use sgl_physics;

pub use builtins::{
    AnimationClipLayer3d, AnimationState3d, AudioEmitter3d, AudioSettings, AuditPlacement3d,
    BoneAttachment3d, BonePose3d, Camera3d, Collider3d, CollisionEvent3d, ColorGradingSection3d,
    CrushEvent3d, DirectionalLight3d, Environment3d, GameplayPause, MAX_ANIM_LAYERS, Mesh3d,
    Mover2d, Mover3d, NavAgent3d, NavLink3d, PlacementMode3d, PlaySoundEvent, PointSpotLight3d,
    Sprite2d, TEXT_ALIGN_CENTER, TEXT_ALIGN_LEFT, TEXT_ALIGN_RIGHT, Text2d, Transform2d,
    Transform3d, WorldTransform3d,
};
pub use fx::*;
pub use graphics::*;
pub use input::{MAX_AIM_PITCH_RAD, PlayerAim};
pub use module::{
    ChunkGenCtx, ChunkGenOutput, ClientIntent, Component, ComponentBinding, EntityBuilder, Event,
    LOGIC_ABI_VERSION, LOGIC_MODULE_MAGIC, LogicModuleHeader, LogicVTable, ProbeDescriptor,
    ProbeOutcome, ProcGenDescriptor, ProcMeshData, ProceduralModels, RayHit3d, ScatterPlacement,
    SimRole, SystemCtx, SystemDescriptor, SystemDomain, SystemPhase, TerrainSample, Tune,
    TunerBinding, WorldHost, builtin_component_bindings, builtin_event_schemas,
    builtin_tuner_bindings, engine_api_hash, rustc_version_hash,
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

    pub use crate::fx::*;
    pub use crate::graphics::*;
    pub use crate::{
        AnimationClipLayer3d, AnimationState3d, AssetId, AudioEmitter3d, AudioSettings,
        AuditPlacement3d, BlobId, BoneAttachment3d, BonePose3d, Camera3d, ChunkCoord, ChunkGenCtx,
        ChunkGenOutput, ClientIntent, Collider3d, CollisionEvent3d, ColorGradingSection3d,
        Component, CrushEvent3d, DirectionalLight3d, EntityFlags, EntityId, Environment3d, Event,
        GameplayPause, GroundHit3d, LAYER_ACTOR, LAYER_ALL, LAYER_SENSOR, LAYER_WINDOW_BLOCK_SHOT,
        LAYER_WORLD_SOLID, LineageId, MAX_AIM_PITCH_RAD, MAX_ANIM_LAYERS, Mesh3d, Mover2d, Mover3d,
        NavAgent3d, NavLink3d, OverlapHit3d, PlacementMode3d, PlaySoundEvent, PlayerAim,
        PodEntityId, PointSpotLight3d, ProbeDescriptor, ProbeOutcome, ProcGenDescriptor, RayHit3d,
        SchemaValue, SimRole, SphereCastHit3d, Sprite2d, SymbolId, SystemCtx, SystemDescriptor,
        SystemDomain, SystemPhase, TEXT_ALIGN_CENTER, TEXT_ALIGN_LEFT, TEXT_ALIGN_RIGHT, Text2d,
        Transform2d, Transform3d, Tune, WorldPos3d, WorldTransform3d, export_game,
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
    fn scene_effect_components_fit_and_preserve_authored_fields() {
        fn check<T: Component + PartialEq + core::fmt::Debug>(value: T) {
            assert!(core::mem::size_of::<T>() <= 512);
            let mut bytes = [0u8; 512];
            value.write_component_bytes(&mut bytes[..T::SCHEMA.size]);
            assert_eq!(T::read_component_bytes(&bytes[..T::SCHEMA.size]), value);
        }
        check(ParticlePool3d {
            color: Vec4::new(16., 4., 2., 0.7),
            reset_revision: 19,
            ..Default::default()
        });
        check(ParticleBurst3d {
            velocity: Vec3::X,
            count: 70,
            serial: 92,
            ..Default::default()
        });
        check(FogField3d {
            pattern: FogFieldPattern3d::Fireball as u32,
            seed: 44,
            phase: 2.5,
            ..Default::default()
        });
        check(RayEmission3d {
            target_asset: AssetId(27),
            color_b: Vec3::Y,
            phase: 9.,
            ..Default::default()
        });
        check(PlanarReflector3d {
            target_shader: AssetId(3),
            ..Default::default()
        });
        check(WaterField3d {
            impulses: [glam::Vec4::new(2., 3., 1., -0.4); 8],
            impulse_count: 8,
            impulse_serial: 123,
            ..Default::default()
        });
        check(WaterObstacle3d {
            half_extents: glam::Vec3::new(1., 2., 3.),
            active: true,
        });
        check(WaterCaustics3d {
            target_material: AssetId(4),
            ..Default::default()
        });
        check(WaterMedium3d {
            surface_asset: AssetId(5),
            use_water_field: true,
            ..Default::default()
        });
        check(Ocean3d {
            seconds: 42.,
            shader: AssetId(6),
            ..Default::default()
        });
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
            DynamicGiQuality3d::High as u32
        );
        // Verify Environment3d indoor helper and Tune round-trip.
        let env = Environment3d::indoor();
        let mut env_bytes = vec![0u8; <Environment3d as Tune>::SCHEMA.size];
        env.write_tune_bytes(&mut env_bytes);
        assert_eq!(Environment3d::read_tune_bytes(&env_bytes), env);

        // Verify Mesh3d::shadow_only, moving_structure, PointSpotLight3d, Decal3d, LiveSpecularProbe3d, Glow3d.
        let mesh = Mesh3d {
            visible: false,
            shadow_only: true,
            casts_shadow: true,
            moving_structure: true,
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
            "light3d",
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

    #[test]
    fn animation_state3d_and_bone_attachment_schema_roundtrip_and_helpers() {
        use crate::schema::{SymbolResolver, decode_component_json_patch};

        struct VecSymbols(Vec<String>);
        impl SymbolResolver for VecSymbols {
            fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
                id.0.checked_sub(1)
                    .and_then(|i| self.0.get(i as usize))
                    .map(String::as_str)
            }
            fn intern_symbol(&mut self, text: &str) -> SymbolId {
                if text.is_empty() {
                    return SymbolId::EMPTY;
                }
                if let Some(pos) = self.0.iter().position(|s| s == text) {
                    return SymbolId((pos + 1) as u32);
                }
                self.0.push(text.to_owned());
                SymbolId(self.0.len() as u32)
            }
        }

        // Stack-allocation budget (`ARCH-4`): both components fit well within 256 B (and 512 B).
        assert!(core::mem::size_of::<AnimationClipLayer3d>() <= 64);
        assert!(core::mem::size_of::<AnimationState3d>() <= 256);
        assert!(core::mem::size_of::<BoneAttachment3d>() <= 128);

        // Built-in registration check.
        let comp_slugs: Vec<&str> = crate::builtin_component_bindings()
            .iter()
            .map(|b| b.schema.slug)
            .collect();
        assert!(comp_slugs.contains(&"animation_state3d"));
        assert!(comp_slugs.contains(&"bone_attachment3d"));

        // JSON/RON string `clip: "Walk"` + `mask_root: "Spine"` + `Mesh3d.asset` path decoding.
        let mut syms = VecSymbols(Vec::new());
        let mut anim_bytes = vec![0u8; AnimationState3d::SCHEMA.size];
        AnimationState3d::default().write_component_bytes(&mut anim_bytes);
        let patch = json!({
            "playback_rate": 1.25,
            "spring_bones_enabled": true,
            "paused": false,
            "layers": [
                {
                    "clip_hash": 0,
                    "bone_mask": u64::MAX,
                    "clip": "Walk",
                    "mask_root": "",
                    "time": 0.25,
                    "speed": 1.0,
                    "weight": 1.0,
                    "fade_target": 1.0,
                    "fade_rate": 0.0,
                    "clip_index": 0,
                    "looping": true,
                    "additive": false,
                    "playing": true
                },
                {
                    "clip_hash": 0,
                    "bone_mask": u64::MAX,
                    "clip": "Wave",
                    "mask_root": "Spine",
                    "time": 0.0,
                    "speed": 1.0,
                    "weight": 0.5,
                    "fade_target": 1.0,
                    "fade_rate": 2.0,
                    "clip_index": 1,
                    "looping": false,
                    "additive": false,
                    "playing": true
                },
                encode_component_json(&AnimationState3d::SCHEMA, &anim_bytes, &syms)["layers"][2],
                encode_component_json(&AnimationState3d::SCHEMA, &anim_bytes, &syms)["layers"][3]
            ]
        });
        decode_component_json_patch(
            &AnimationState3d::SCHEMA,
            &patch,
            &mut anim_bytes,
            &mut syms,
        )
        .expect("decode AnimationState3d patch");
        let decoded = AnimationState3d::read_component_bytes(&anim_bytes);
        assert_eq!(syms.resolve_symbol(decoded.layers[0].clip), Some("Walk"));
        assert_eq!(syms.resolve_symbol(decoded.layers[1].clip), Some("Wave"));
        assert_eq!(
            syms.resolve_symbol(decoded.layers[1].mask_root),
            Some("Spine")
        );
        assert!((decoded.playback_rate - 1.25).abs() < 1e-6);

        let reencoded = encode_component_json(&AnimationState3d::SCHEMA, &anim_bytes, &syms);
        assert_eq!(reencoded["layers"][0]["clip"], json!("Walk"));
        assert_eq!(reencoded["layers"][1]["mask_root"], json!("Spine"));

        // Mesh3d AssetId path string decoding.
        let mut mesh_bytes = vec![0u8; Mesh3d::SCHEMA.size];
        Mesh3d::default().write_component_bytes(&mut mesh_bytes);
        decode_component_json_patch(
            &Mesh3d::SCHEMA,
            &json!({ "primitive_kind": 3, "asset": "assets/chars/bot.glb" }),
            &mut mesh_bytes,
            &mut syms,
        )
        .expect("decode Mesh3d asset path");
        let decoded_mesh = Mesh3d::read_component_bytes(&mesh_bytes);
        assert_eq!(decoded_mesh.primitive_kind, 3);
        assert_eq!(
            decoded_mesh.asset,
            AssetId::from_path("assets/chars/bot.glb")
        );

        // Deterministic `crossfade_to` and `step` helpers.
        let mut state = AnimationState3d::play_clip_name("Idle", true);
        assert_eq!(state.layers[0].weight, 1.0);
        assert!(state.layers[0].playing);
        state.crossfade_to(1, AnimationClipLayer3d::from_clip_name("Wave"), 0.5);
        assert_eq!(state.layers[0].fade_target, 0.0);
        assert!((state.layers[0].fade_rate - 2.0).abs() < 1e-5);
        assert_eq!(state.layers[1].weight, 0.0);
        assert_eq!(state.layers[1].fade_target, 1.0);
        state.step(0.25);
        assert!((state.layers[0].weight - 0.5).abs() < 1e-5);
        assert!((state.layers[1].weight - 0.5).abs() < 1e-5);
        assert!((state.layers[1].time - 0.25).abs() < 1e-5);
        state.step(0.25);
        assert_eq!(state.layers[0].weight, 0.0);
        assert!(!state.layers[0].playing);
        assert_eq!(state.layers[1].weight, 1.0);

        // BoneAttachment3d roundtrip.
        let parent = EntityId::new(42, 3).unwrap();
        let hand_sym = syms.intern_symbol("Hand");
        let att = BoneAttachment3d {
            parent_entity: PodEntityId::some(parent),
            bone_name: hand_sym,
            bone_index: -1,
            local_position: Vec3::new(0.0, 1.0, 0.0),
            local_rotation: Quat::IDENTITY,
            local_scale: Vec3::ONE,
        };
        let mut att_bytes = vec![0u8; BoneAttachment3d::SCHEMA.size];
        att.write_component_bytes(&mut att_bytes);
        assert_eq!(BoneAttachment3d::read_component_bytes(&att_bytes), att);
    }
}
