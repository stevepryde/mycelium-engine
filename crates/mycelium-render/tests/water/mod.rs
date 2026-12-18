use super::*;
use mycelium_api::{
    GraphicsSettings3d, Ocean3d, PlanarReflector3d, WaterCaustics3d, WaterField3d, WaterMedium3d,
    WaterObstacle3d,
};
use mycelium_schema::EntityId;

fn spawn(world: &mut World, p: Vec3) -> EntityId {
    let id = world.reserve_entity();
    world.queue_spawn(id, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
    world.flush_commands();
    world
        .insert_component(
            id,
            WorldTransform3d {
                local_position: p,
                ..Default::default()
            },
        )
        .unwrap();
    id
}

fn render(bridge: &mut RenderBridge, world: &World) {
    bridge.render_offscreen_rgba8(world, 64, 64, 1.).unwrap();
    let errors = bridge.render_status().compile_errors;
    assert!(errors.is_empty(), "{errors:?}");
}

fn sample(bridge: &RenderBridge, field: sgl_3d::ShaderResourceId) -> f32 {
    let gpu = &bridge.device;
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("wave sample"),
        size: 16,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let (tx, rx) = std::sync::mpsc::channel();
    bridge
        .scene
        .sample_water(
            field,
            &[[6., 6.]],
            &mut encoder,
            &buffer,
            move |_, result| tx.send(result.unwrap()[0].height).unwrap(),
        )
        .unwrap();
    gpu.queue.submit([encoder.finish()]);
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    rx.recv().unwrap()
}

#[test]
fn transmitting_basin_rebinds_after_field_and_material_replacement() {
    let mut bridge = RenderBridge::new_headless(64, 64, 32.).unwrap();
    let mut world = World::new(10, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0., 1., 4.));
    world.set_tuner(GraphicsSettings3d::medium());
    let path = "assets/water.glb";
    let top = bridge
        .assets
        .insert_virtual(path, build_rigid_quad_glb([0., 0.3, 0.6, 1.], 2.));
    let floor = bridge.assets.insert_virtual(
        "assets/floor.glb",
        build_rigid_quad_glb([0.4, 0.4, 0.4, 1.], 2.),
    );
    let shader = AssetId::from_path("shaders/basin.wgsl");
    let source = r#"// mycelium: (reflective_blend:true, transmission:1.5, ior:1.33, displacement_bound:0.5, resources:["water_field"])
struct ShaderParams { unused:vec4f }
fn material_vertex(v:MaterialVertex,ctx:VertexContext,p:ShaderParams)->MaterialVertex {
 var out=v;
 out.position.z+=shader_vertex_0(ctx,0u).x;
 return out;
}
fn material_surface(s:MaterialSurface,ctx:SurfaceContext,p:ShaderParams)->MaterialSurface{return s;}"#;
    bridge
        .shaders
        .register_or_reload_surface_shader(
            &mut bridge.scene,
            &bridge.device.queue,
            shader,
            "basin",
            source,
        )
        .unwrap();
    for (asset, y, shader) in [(top, 0., shader), (floor, -1., AssetId::NONE)] {
        let id = spawn(&mut world, Vec3::ZERO);
        world
            .insert_component(
                id,
                WorldTransform3d {
                    local_position: Vec3::new(0., y, 2.),
                    rotation: Quat::from_rotation_x(-FRAC_PI_2),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                id,
                Mesh3d {
                    asset,
                    shader,
                    primitive_kind: 3,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let basin = spawn(&mut world, Vec3::ZERO);
    world
        .insert_component(
            basin,
            PlanarReflector3d {
                target_asset: top,
                target_shader: shader,
                ..Default::default()
            },
        )
        .unwrap();
    let mut waves = WaterField3d {
        resolution: 32,
        impulse_count: 1,
        impulse_serial: 1,
        impulses: [glam::Vec4::new(6., 6., 2., 0.2); 8],
        ..Default::default()
    };
    world.insert_component(basin, waves).unwrap();
    world
        .insert_component(
            basin,
            WaterMedium3d {
                surface_shader: shader,
                use_water_field: true,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            basin,
            WaterCaustics3d {
                target_material: floor,
                ..Default::default()
            },
        )
        .unwrap();
    render(&mut bridge, &world);
    let first = bridge.scene.water_medium().unwrap();
    let m = bridge.scene.material(first.surface).unwrap();
    assert_eq!((m.transmission, m.ior), (1., 1.33));
    let plane = m.planar_reflector.unwrap();
    assert!(
        bridge
            .primary_view
            .planar_reflections(&bridge.device.device)
            .iter()
            .any(|r| r.reflector == plane)
    );
    let field = first.field.unwrap();
    assert!(sample(&bridge, field) > 0.);
    waves.reset_revision += 1;
    waves.foam = true;
    world.insert_component(basin, waves).unwrap();
    render(&mut bridge, &world);
    assert_eq!(sample(&bridge, field), 0.);
    waves.impulse_serial += 1;
    world.insert_component(basin, waves).unwrap();
    bridge.move_origin(Vec3::new(32., 0., 0.)).unwrap();
    bridge.origin.render_origin_chunk = ChunkCoord::new(1, 0, 0);
    render(&mut bridge, &world);
    let shifted = bridge.scene.water_medium().unwrap();
    assert_eq!(shifted.bounds[0], Vec3::new(-48., -2., -16.));
    assert_eq!(shifted.field, Some(field));
    assert!(sample(&bridge, field) > 0.);
    assert_eq!(bridge.scene.planar_reflector(plane).unwrap().origin.x, -32.);
    world
        .insert_component(basin, WaterObstacle3d::default())
        .unwrap();
    render(&mut bridge, &world);
    let rebuilt = bridge.scene.water_medium().unwrap();
    assert_ne!(rebuilt.field, Some(field));
    assert_eq!(sample(&bridge, rebuilt.field.unwrap()), 0.);
    assert!(matches!(
        bridge.scene.reset_water(field),
        Err(sgl_3d::SceneError::UnknownShaderResource)
    ));
    bridge
        .assets
        .insert_virtual(path, build_rigid_quad_glb([0.2, 0.5, 0.7, 1.], 2.));
    render(&mut bridge, &world);
    let replaced = bridge.scene.water_medium().unwrap();
    assert_ne!(replaced.surface, first.surface);
    assert!(bridge.scene.material(first.surface).is_err());
    assert_eq!(
        bridge
            .scene
            .material(replaced.surface)
            .unwrap()
            .planar_reflector,
        Some(plane)
    );
    // Raise the basin through the camera height. The same reflector and field must move with the top.
    world
        .insert_component(
            basin,
            WorldTransform3d {
                local_position: Vec3::new(0., 1.25, 0.),
                ..Default::default()
            },
        )
        .unwrap();
    render(&mut bridge, &world);
    assert_eq!(bridge.scene.planar_reflector(plane).unwrap().origin.y, 1.25);
    assert_eq!(bridge.scene.water_medium().unwrap().bounds[1].y, 1.25);
    world.queue_despawn(basin);
    world.flush_commands();
    render(&mut bridge, &world);
    assert!(bridge.scene.water_medium().is_none());
    assert!(bridge.scene.planar_reflector(plane).is_err());
    let m = bridge.scene.material(replaced.surface).unwrap();
    assert!(m.shader.is_none() && m.planar_reflector.is_none());
    assert_eq!(m.alpha, sgl_3d::AlphaMode::Opaque);
    assert_eq!(m.transmission, 0.);
    assert!(matches!(
        bridge.scene.reset_water(replaced.field.unwrap()),
        Err(sgl_3d::SceneError::UnknownShaderResource)
    ));
}

#[test]
fn ocean_patches_and_combined_inputs_retire_when_disabled() {
    let mut bridge = RenderBridge::new_headless(64, 64, 32.).unwrap();
    let mut world = World::new(10, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0., 2., 4.));
    world.set_tuner(GraphicsSettings3d::medium());
    let shader = AssetId::from_path("shaders/sea.wgsl");
    let source = r#"// mycelium: (resources:["ocean","water_field"])
struct ShaderParams { unused:vec4f }
fn material_vertex(v:MaterialVertex,ctx:VertexContext,p:ShaderParams)->MaterialVertex {
 var out=v;
 out.position+=shader_vertex_0(ctx,v.position,v.uv.x).displacement;
 out.position.y+=shader_vertex_1(ctx,0u).x;
 return out;
}
fn material_surface(s:MaterialSurface,ctx:SurfaceContext,p:ShaderParams)->MaterialSurface{return s;}"#;
    bridge
        .shaders
        .register_or_reload_surface_shader(
            &mut bridge.scene,
            &bridge.device.queue,
            shader,
            "sea",
            source,
        )
        .unwrap();
    let sea = spawn(&mut world, Vec3::ZERO);
    world
        .insert_component(sea, WaterField3d::default())
        .unwrap();
    let mut ocean = Ocean3d {
        shader,
        ..Default::default()
    };
    world.insert_component(sea, ocean).unwrap();
    render(&mut bridge, &world);
    let active = bridge.shaders.surface_shader_id(shader).unwrap();
    ocean.seconds = 3.;
    world.insert_component(sea, ocean).unwrap();
    render(&mut bridge, &world);
    assert_eq!(bridge.shaders.surface_shader_id(shader), Some(active));
    assert!(
        bridge.render_status().drawn_sections.is_some_and(|n| n > 1),
        "ocean patches must reach the camera"
    );
    world.set_tuner(GraphicsSettings3d::low());
    render(&mut bridge, &world);
    assert!(bridge.scene.shader_parameters_layout(active).is_err());
    assert!(bridge.shaders.surface_shader_id(shader).is_none());
    world.set_tuner(GraphicsSettings3d::medium());
    render(&mut bridge, &world);
    assert!(bridge.shaders.surface_shader_id(shader).is_some());
    world.queue_despawn(sea);
    world.flush_commands();
    render(&mut bridge, &world);
    assert!(bridge.shaders.surface_shader_id(shader).is_none());
}

#[test]
fn water_shore_in_place_obstacles_and_planar_clip_margin() {
    let mut bridge = RenderBridge::new_headless(64, 64, 32.).unwrap();
    let mut world = World::new(12, 60, SimRole::Standalone);
    spawn_lit_scene_with_camera(&mut world, ChunkCoord::ZERO, Vec3::new(0., 2., 4.));
    world.set_tuner(GraphicsSettings3d::medium());
    let shader = AssetId::from_path("shaders/shore_basin.wgsl");
    let source = r#"// mycelium: (displacement_bound: 0.5, reflective_blend: true, transmission: 0.9, ior: 1.33, resources:["water_field","water_shore"])
struct ShaderParams { unused:vec4f }
fn material_vertex(v:MaterialVertex,ctx:VertexContext,p:ShaderParams)->MaterialVertex {
    var out = v;
    out.position.y += shader_vertex_0(ctx, 0u).x;
    return out;
}
fn material_surface(s:MaterialSurface,ctx:SurfaceContext,p:ShaderParams)->MaterialSurface {
    let shore = shader_input_1(vec2u(0u, 0u)).x;
    var out = s;
    out.roughness = clamp(0.1 + shore * 0.01, 0.05, 1.0);
    return out;
}"#;
    bridge
        .shaders
        .register_or_reload_surface_shader(
            &mut bridge.scene,
            &bridge.device.queue,
            shader,
            "shore_basin",
            source,
        )
        .unwrap();
    let basin = spawn(&mut world, Vec3::ZERO);
    world
        .insert_component(
            basin,
            WaterField3d {
                resolution: 16,
                extent: 16.,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            basin,
            PlanarReflector3d {
                target_shader: shader,
                clip_margin: 0.25,
                ..Default::default()
            },
        )
        .unwrap();
    let obs = spawn(&mut world, Vec3::new(-4., 0., -4.));
    world
        .insert_component(
            obs,
            mycelium_api::WaterObstacle3d {
                half_extents: Vec3::new(2., 2., 2.),
                active: true,
            },
        )
        .unwrap();
    render(&mut bridge, &world);
    let active_shader = bridge.shaders.surface_shader_id(shader).unwrap();

    // Moving the obstacle updates the mask in-place via `set_water_obstacles`, preserving the active shader!
    world
        .insert_component(
            obs,
            WorldTransform3d {
                local_position: Vec3::new(4., 0., 4.),
                ..Default::default()
            },
        )
        .unwrap();
    render(&mut bridge, &world);
    assert_eq!(
        bridge.shaders.surface_shader_id(shader),
        Some(active_shader),
        "in-place obstacle update should keep the water_field and water_shore handles alive"
    );
}
