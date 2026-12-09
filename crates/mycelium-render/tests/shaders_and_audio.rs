//! Tests for chunk-relative `AudioBridge` spatial attenuation (`CAP-4`) and
//! `ShaderRegistry` loop-budget / WGSL validation with hot-swap rollback (`REN-9`).

use glam::{Quat, Vec3};
use mycelium_api::{AudioEmitter3d, Camera3d, SimRole, WorldHost, WorldTransform3d};
use mycelium_ecs::World;
use mycelium_render::{AudioBridge, FloatingOriginTracker};
use mycelium_schema::{AssetId, ChunkCoord, EntityFlags, SymbolId};

#[test]
fn audio_bridge_computes_chunk_relative_attenuation_at_large_coordinates() {
    let mut world = World::new(1, 60, SimRole::Standalone);
    let far_chunk = ChunkCoord::new(25_000, 0, -25_000);

    let cam_e = world.reserve_entity();
    world.queue_spawn(cam_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            cam_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(1.0, 2.0, 3.0),
                rotation: Quat::IDENTITY,
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(cam_e, Camera3d::default()).unwrap();

    let clip_asset = AssetId(42);
    let emitter_e = world.reserve_entity();
    world.queue_spawn(emitter_e, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            emitter_e,
            WorldTransform3d {
                chunk: far_chunk,
                local_position: Vec3::new(6.0, 2.0, 3.0), // 5 m to the right (+X)
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            emitter_e,
            AudioEmitter3d {
                clip: clip_asset,
                volume: 1.0,
                range: 20.0,
                looping: true,
                playing: true,
            },
        )
        .unwrap();

    let mut audio = AudioBridge::new_headless();
    audio.load_clip(clip_asset, "torch", vec![1, 2, 3, 4]);
    let origin = FloatingOriginTracker::new(far_chunk, 32.0);
    audio.sync_from_world(&world, &origin);

    let mix = audio
        .emitter_mix(emitter_e)
        .expect("emitter must be tracked and mixed");
    assert!(
        mix.gain > 0.0 && mix.gain < 1.0,
        "expected distance attenuation at 5 m / 20 m range, got {}",
        mix.gain
    );
    assert!(
        mix.pan > 0.9,
        "expected emitter +5 m along +X to pan right, got {}",
        mix.pan
    );
    assert!(mix.right_gain > mix.left_gain);
}

#[cfg(feature = "render-3d")]
#[test]
fn shader_registry_accepts_valid_wgsl_and_rejects_loop_budget_while_preserving_active() {
    use mycelium_render::{RenderDevice, ShaderRegistry};
    use sgl_3d::{MaterialShader, Scene, asset::Material};

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping ShaderRegistry GPU test: no wgpu adapter available");
        return;
    };

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut registry = ShaderRegistry::new();
    let shader_asset = AssetId(7);

    let valid_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}

fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}

fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 4u; i += 1u) {
        out.base_color *= vec4<f32>(params.tint.rgb, 1.0);
    }
    return out;
}
"#;

    let first_id = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "valid_tint",
            valid_wgsl,
        )
        .expect("valid shader must compile");
    assert_eq!(registry.surface_shader_id(shader_asset), Some(first_id));

    // Attach to a material so we also verify bound materials stay valid on rejected reload.
    let mat_id = scene
        .add_materials(
            &gpu.device,
            &gpu.queue,
            &[Material {
                name: "shaded".into(),
                ..Default::default()
            }],
            &[],
        )
        .unwrap()[0];
    let mut mat_vals = scene.material(mat_id).unwrap();
    mat_vals.shader = Some(MaterialShader {
        shader: first_id,
        displacement_bound: 0.0,
    });
    scene.set_material(&gpu.queue, mat_id, mat_vals).unwrap();
    registry.bind_material_shader(shader_asset, mat_id);

    // Shader exceeding SGL3D's `SHADER_LOOP_BUDGET = 256`.
    let over_budget_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}

fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}

fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    for (var i: u32 = 0u; i < 300u; i += 1u) {
        out.base_color *= vec4<f32>(0.999, 0.999, 0.999, 1.0);
    }
    return out;
}
"#;

    let err = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "over_budget",
            over_budget_wgsl,
        )
        .expect_err("loop exceeding SHADER_LOOP_BUDGET must be rejected");
    assert_eq!(err.kind, "LoopBudget");
    assert_eq!(
        registry.surface_shader_id(shader_asset),
        Some(first_id),
        "failed reload must preserve previous active shader"
    );
    assert_eq!(
        scene.material(mat_id).unwrap().shader.map(|s| s.shader),
        Some(first_id)
    );

    // Syntax/type error returns Parse diagnostic with line/column while preserving active shader.
    let broken_wgsl = r#"
struct ShaderParams {
    tint: vec4<f32>,
}
fn material_vertex(v: MaterialVertex, ctx: VertexContext, params: ShaderParams) -> MaterialVertex {
    return v;
}
fn material_surface(s: MaterialSurface, ctx: SurfaceContext, params: ShaderParams) -> MaterialSurface {
    var out = s;
    out.nonexistent_field = 1.0;
    return out;
}
"#;
    let parse_err = registry
        .register_or_reload_surface_shader(
            &mut scene,
            &gpu.queue,
            shader_asset,
            "broken",
            broken_wgsl,
        )
        .expect_err("invalid field must fail");
    assert_eq!(parse_err.kind, "Parse");
    assert!(parse_err.line.is_some());
    assert_eq!(registry.surface_shader_id(shader_asset), Some(first_id));
}
