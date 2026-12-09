//! Lighting, primary camera, environment, and cascaded DDGI extraction helpers (`REN-7`, `REN-10`).

use glam::{Vec3, camera};
use mycelium_api::{
    Camera3d, Component, DirectionalLight3d, Environment3d, PointSpotLight3d, Tune, WorldHost,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ComponentId, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::{
    BloomParameters, Camera, DirectionalLight, DirectionalShadow, DynamicGiVolume, Exposure, Fog,
    FrameEnvironment, FrameInput, HemisphereLight, Light, LightId, LightShape, Scene, Sky,
    perspective,
};

use crate::origin::{FloatingOriginTracker, PoseInterpolator, normalize_quat_or_identity};

const DEFAULT_DDGI_SPACINGS: [f32; 4] = [1.5, 4.5, 13.5, 40.5];
const DEFAULT_DDGI_PROBES: [u32; 3] = [12, 8, 12];

pub(crate) fn extract_primary_camera(
    world: &World,
    cam_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    origin: &FloatingOriginTracker,
    interpolator: &PoseInterpolator,
    viewport_size: [u32; 2],
    last_camera_pos: &mut Option<Vec3>,
) -> (Camera, u32, bool) {
    let aspect = (viewport_size[0].max(1) as f32) / (viewport_size[1].max(1) as f32);
    let mut best: Option<(i32, EntityId, Camera3d, WorldTransform3d)> = None;
    if let (Some(cam_cid), Some(wt_cid)) = (cam_cid, wt_cid) {
        let required = [cam_cid, wt_cid];
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            let cam_sz = Camera3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let cam =
                    Camera3d::read_component_bytes(&cols[0][row * cam_sz..(row + 1) * cam_sz]);
                if !cam.active {
                    continue;
                }
                let take = match best {
                    None => true,
                    Some((prio, prev_e, _, _)) => {
                        cam.priority > prio || (cam.priority == prio && entity < prev_e)
                    }
                };
                if take {
                    let wt = WorldTransform3d::read_component_bytes(
                        &cols[1][row * wt_sz..(row + 1) * wt_sz],
                    );
                    best = Some((cam.priority, entity, cam, wt));
                }
            }
        });
    }

    let Some((_, _, cam, wt)) = best else {
        let eye = Vec3::new(0.0, 2.0, 6.0);
        let view = camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let projection = perspective(60.0_f32.to_radians(), aspect, 0.1);
        return (
            Camera {
                view,
                projection,
                eye,
            },
            0,
            false,
        );
    };

    let eye = origin.relative_transform(&wt);
    let rot = normalize_quat_or_identity(wt.rotation);
    let forward = rot * Vec3::NEG_Z;
    let up = rot * Vec3::Y;
    let view = camera::rh::view::look_to_mat4(eye, forward, up);
    let near = cam.near.max(0.001);
    let projection = if cam.orthographic {
        let half_h = (cam.ortho_height * 0.5).max(0.01);
        let half_w = half_h * aspect;
        let far = cam.far.max(near + 0.1);
        camera::rh::proj::directx::orthographic(-half_w, half_w, -half_h, half_h, far, near)
    } else {
        let fov_rad = cam.fov_y_degrees.clamp(5.0, 170.0).to_radians();
        perspective(fov_rad, aspect, near)
    };

    let threshold = interpolator.teleport_threshold_metres;
    let jumped =
        last_camera_pos.is_some_and(|prev| prev.distance_squared(eye) > threshold * threshold);
    *last_camera_pos = Some(eye);

    (
        Camera {
            view,
            projection,
            eye,
        },
        cam.visibility_mask,
        cam.camera_cut || jumped,
    )
}

pub(crate) fn extract_directional_lights(
    world: &World,
    dl_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
) -> [Option<DirectionalLight>; 2] {
    let mut out = [None; 2];
    let (Some(dl_cid), Some(wt_cid)) = (dl_cid, wt_cid) else {
        return out;
    };
    let mut count = 0usize;
    let required = [dl_cid, wt_cid];
    world.for_each_read_pages(&required, &[], &mut |entities, cols| {
        let dl_sz = DirectionalLight3d::SCHEMA.size;
        let wt_sz = WorldTransform3d::SCHEMA.size;
        for row in 0..entities.len() {
            if count >= 2 {
                return;
            }
            let dl =
                DirectionalLight3d::read_component_bytes(&cols[0][row * dl_sz..(row + 1) * dl_sz]);
            if !dl.visible || dl.illuminance <= 0.0 {
                continue;
            }
            let wt =
                WorldTransform3d::read_component_bytes(&cols[1][row * wt_sz..(row + 1) * wt_sz]);
            let dir = normalize_quat_or_identity(wt.rotation) * Vec3::NEG_Z;
            let shadow = if dl.shadow_distance > 0.0 && dl.shadow_cascades > 0 {
                Some(DirectionalShadow {
                    distance: dl.shadow_distance.clamp(0.1, 8192.0),
                    cascades: dl.shadow_cascades.clamp(1, 4),
                })
            } else {
                None
            };
            out[count] = Some(DirectionalLight {
                direction: dir,
                color: dl.color.max(Vec3::ZERO).to_array(),
                illuminance: dl.illuminance.max(0.0),
                shadow,
                fog_energy: dl.fog_energy.max(0.0),
                ..DirectionalLight::default()
            });
            count += 1;
        }
    });
    out
}

pub(crate) fn extract_environment(world: &World, env_cid: Option<ComponentId>) -> Environment3d {
    let mut stack_buf = [0u8; 256];
    let size = <Environment3d as Tune>::SCHEMA.size;
    let mut env = if size <= stack_buf.len()
        && world.read_tuner_raw(
            <Environment3d as Tune>::SCHEMA.slug_hash,
            &mut stack_buf[..size],
        ) {
        Environment3d::read_tune_bytes(&stack_buf[..size])
    } else {
        Environment3d::default()
    };

    if let Some(cid) = env_cid {
        let mut found = false;
        world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
            if !found && !entities.is_empty() {
                env = <Environment3d as Component>::read_component_bytes(&cols[0][..size]);
                found = true;
            }
        });
    }
    env
}

pub(crate) fn sync_dynamic_gi_cascades(
    scene: &mut Scene,
    device: &wgpu::Device,
    eye: Vec3,
    enabled: bool,
    last_enabled: &mut bool,
    last_center: &mut Option<Vec3>,
) {
    if !enabled {
        if *last_enabled {
            let _ = scene.set_dynamic_gi_volumes(device, &[]);
            *last_enabled = false;
            *last_center = None;
        }
        return;
    }
    let moved_enough = last_center.is_none_or(|prev| prev.distance_squared(eye) >= 0.25);
    if *last_enabled && !moved_enough {
        return;
    }

    let mut cascades = [DynamicGiVolume {
        origin: Vec3::ZERO,
        spacing: Vec3::ONE,
        probes: DEFAULT_DDGI_PROBES,
    }; 4];
    for (i, spacing) in DEFAULT_DDGI_SPACINGS.into_iter().enumerate() {
        let half_extent = Vec3::new(
            spacing * ((DEFAULT_DDGI_PROBES[0] - 1) as f32) * 0.5,
            spacing * ((DEFAULT_DDGI_PROBES[1] - 1) as f32) * 0.5,
            spacing * ((DEFAULT_DDGI_PROBES[2] - 1) as f32) * 0.5,
        );
        let snapped = ((eye - half_extent) / spacing).round() * spacing;
        cascades[i] = DynamicGiVolume {
            origin: snapped,
            spacing: Vec3::splat(spacing),
            probes: DEFAULT_DDGI_PROBES,
        };
    }
    if scene.set_dynamic_gi_volumes(device, &cascades).is_ok() {
        *last_enabled = true;
        *last_center = Some(eye);
    }
}

pub(crate) fn to_sgl_light(
    comp: &PointSpotLight3d,
    wt: &WorldTransform3d,
    origin: &FloatingOriginTracker,
) -> Light {
    let position = origin.relative_transform(wt);
    let rot = normalize_quat_or_identity(wt.rotation);
    let direction = rot * Vec3::NEG_Z;
    let width_axis = rot * Vec3::X;
    let shape = match comp.shape {
        1 => {
            let outer = comp.outer_angle_deg.to_radians().clamp(0.02, 1.55);
            let inner = comp.inner_angle_deg.to_radians().clamp(0.0, outer);
            LightShape::Spot {
                direction,
                inner_angle: inner,
                outer_angle: outer,
                radius: comp.radius.max(0.0),
            }
        }
        2 => LightShape::Rect {
            direction,
            width_axis,
            width: comp.radius.max(0.1),
            height: comp.radius.max(0.1),
        },
        _ => LightShape::Point {
            radius: comp.radius.max(0.0),
        },
    };
    Light {
        position,
        shape,
        color: comp.color.max(Vec3::ZERO).to_array(),
        intensity: if comp.visible {
            comp.intensity.max(0.0)
        } else {
            0.0
        },
        range: comp.range.max(0.05),
        casts_shadow: comp.casts_shadow,
        ..Light::default()
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackedLight {
    pub light_id: LightId,
    pub last_light: Light,
    pub seen_mark: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_point_spot_lights(
    world: &World,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    origin: &FloatingOriginTracker,
    light_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    tracked: &mut FxHashMap<EntityId, TrackedLight>,
    stale_entities: &mut Vec<EntityId>,
    mark: u64,
) -> Result<(), String> {
    let mut out_err: Option<String> = None;
    if let (Some(light_cid), Some(wt_cid)) = (light_cid, wt_cid) {
        let required = [light_cid, wt_cid];
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            if out_err.is_some() {
                return;
            }
            let l_sz = PointSpotLight3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let comp =
                    PointSpotLight3d::read_component_bytes(&cols[0][row * l_sz..(row + 1) * l_sz]);
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );
                let sgl_light = to_sgl_light(&comp, &wt, origin);
                if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    if entry.last_light != sgl_light {
                        if let Err(err) = scene.set_light(queue, entry.light_id, sgl_light) {
                            out_err = Some(format!("set_light failed: {err}"));
                            return;
                        }
                        entry.last_light = sgl_light;
                    }
                } else {
                    match scene.add_light(device, queue, sgl_light) {
                        Ok(light_id) => {
                            tracked.insert(
                                entity,
                                TrackedLight {
                                    light_id,
                                    last_light: sgl_light,
                                    seen_mark: mark,
                                },
                            );
                        }
                        Err(err) => {
                            out_err = Some(format!("add_light failed: {err}"));
                            return;
                        }
                    }
                }
            }
        });
    }
    if let Some(err) = out_err {
        return Err(err);
    }

    stale_entities.clear();
    for (&entity, entry) in tracked.iter() {
        if entry.seen_mark != mark {
            stale_entities.push(entity);
        }
    }
    for &entity in stale_entities.iter() {
        if let Some(entry) = tracked.remove(&entity) {
            let _ = scene.remove_light(entry.light_id);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_frame_input(
    world: &World,
    dir_light_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    camera: Camera,
    visibility_mask: u32,
    camera_cut: bool,
    elapsed_seconds: f64,
    frame_time_ms: f32,
    env: &Environment3d,
) -> FrameInput {
    let mut input = FrameInput::new(camera);
    input.camera_cut = camera_cut;
    input.elapsed_seconds = elapsed_seconds;
    input.frame_time_ms = frame_time_ms;
    input.visibility_mask = visibility_mask;
    input.directional_lights = extract_directional_lights(world, dir_light_cid, wt_cid);
    input.hemisphere_light = HemisphereLight {
        sky_color: env.sky_color.max(Vec3::ZERO).to_array(),
        ground_color: env.ground_color.max(Vec3::ZERO).to_array(),
        intensity: env.ambient_intensity.max(0.0),
    };
    input.environment = if env.procedural_sky {
        FrameEnvironment::Sky(Sky::default())
    } else {
        FrameEnvironment::None
    };
    input.atmosphere = env.fog_density > 0.0;
    input.fog = Fog {
        density: env.fog_density.max(0.0),
        albedo: env.fog_color.clamp(Vec3::ZERO, Vec3::ONE).to_array(),
        ..Fog::default()
    };
    input.bloom = BloomParameters {
        intensity: env.bloom_strength.clamp(0.0, 1.0),
    };
    input.exposure = Exposure {
        stops: env.exposure_ev100 - 10.0,
        automatic: None,
    };
    input
}

pub(crate) fn material_override_for(mesh: &mycelium_api::Mesh3d) -> sgl_3d::MaterialOverride {
    if mesh.base_color == glam::Vec4::ONE && mesh.emissive == Vec3::ZERO {
        sgl_3d::MaterialOverride::default()
    } else {
        sgl_3d::MaterialOverride {
            tint: [
                mesh.base_color.x.max(0.0),
                mesh.base_color.y.max(0.0),
                mesh.base_color.z.max(0.0),
            ],
            alpha: mesh.base_color.w.clamp(0.0, 1.0),
            emissive: mesh.emissive.max(Vec3::ZERO).to_array(),
        }
    }
}
