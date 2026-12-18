//! Lighting, primary camera, environment, `GraphicsSettings3d`, and cascaded DDGI helpers (`REN-7`, `REN-8`, `REN-10`).

use glam::{Vec3, camera};
use mycelium_api::{
    AgxLook3d, AmbientOcclusionQuality3d, AnisotropicFiltering3d, Antialiasing3d, BloomMode3d,
    Camera3d, CausticsQuality3d, ColorGradingSection3d, Component, ContactShadows3d,
    DepthOfFieldQuality3d, DirectionalLight3d, DynamicGiQuality3d, Environment3d, FogQuality3d,
    FsrQuality3d, GraphicsSettings3d, MotionBlurQuality3d, OceanQuality3d, PlanarReflections3d,
    PointSpotLight3d, RayTracedShadowQuality3d, ReflectionMethod3d, RenderPreset3d,
    SceneResolution3d, ScreenSpaceReflections3d, ShadowQuality3d, Sharpening3d, SmaaQuality3d,
    SoftShadows3d, ToneMapping3d, Tune, Upscaling3d, WorldHost, WorldSpaceReflections3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ComponentId, EntityFlags, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::settings::{
    AmbientOcclusionQuality, AnisotropicFiltering, Antialiasing, Bloom, CausticsQuality,
    ContactShadows, DepthOfField, DynamicGiQuality, FogQuality, FsrQuality, MotionBlur,
    OceanQuality, PlanarReflections, RayTracedShadowQuality, ReflectionMethod, RenderPreset,
    SceneResolution, ScreenSpaceReflections, Settings, ShadowQuality, Sharpening, SmaaQuality,
    SoftShadows, Upscaling, WorldSpaceReflections,
};
use sgl_3d::{
    AgxLook, AutoExposure, Backdrop, BloomParameters, Camera, ColorGrading, ColorGradingGlobal,
    ColorGradingSection, DecalImageId, DirectionalLight, DirectionalShadow, DynamicGiVolume,
    EnvironmentLight, Exposure, Fog, FrameEnvironment, FrameInput, HemisphereLight, Light,
    LightCookie, LightId, LightShape, LocalExposure, Mist, Scene, Sky, ToneMapping, perspective,
};

use crate::asset_source::AssetSource;
use crate::decal_atlas::DecalAtlasRegistry;
use crate::origin::{FloatingOriginTracker, PoseInterpolator, normalize_quat_or_identity};

/// Cached cascaded DDGI configuration used to skip redundant GPU uploads (`ARCH-4`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CachedDdgiConfig {
    pub count: usize,
    pub cascades: [DynamicGiVolume; 4],
}

impl Default for CachedDdgiConfig {
    fn default() -> Self {
        Self {
            count: 0,
            cascades: [DynamicGiVolume {
                origin: Vec3::ZERO,
                spacing: Vec3::ONE,
                probes: [2, 2, 2],
            }; 4],
        }
    }
}

/// Convert Mycelium's portable [`GraphicsSettings3d`] into `sgl_3d::settings::Settings` on the stack (`ARCH-4`).
#[must_use]
pub fn graphics_settings_to_sgl(gs: &GraphicsSettings3d) -> Settings {
    Settings {
        preset: match RenderPreset3d::from_u32(gs.preset) {
            RenderPreset3d::High => RenderPreset::High,
            RenderPreset3d::Medium => RenderPreset::Medium,
            RenderPreset3d::Low => RenderPreset::Low,
        },
        scene_resolution: match SceneResolution3d::from_u32(gs.scene_resolution) {
            SceneResolution3d::Preset => SceneResolution::Preset,
            SceneResolution3d::Hd => SceneResolution::Hd,
            SceneResolution3d::FullHd => SceneResolution::FullHd,
            SceneResolution3d::Full => SceneResolution::Full,
            SceneResolution3d::ThreeQuarter => SceneResolution::ThreeQuarter,
            SceneResolution3d::Half => SceneResolution::Half,
        },
        upscaling: match Upscaling3d::from_u32(gs.upscaling) {
            Upscaling3d::Off => Upscaling::Off,
            Upscaling3d::On => Upscaling::On,
        },
        antialiasing: match Antialiasing3d::from_u32(gs.antialiasing) {
            Antialiasing3d::Preset => Antialiasing::Preset,
            Antialiasing3d::Off => Antialiasing::Off,
            Antialiasing3d::Smaa => Antialiasing::Smaa,
            Antialiasing3d::Taa => Antialiasing::Taa,
            Antialiasing3d::Fsr3 => Antialiasing::Fsr3,
        },
        ocean: match OceanQuality3d::from_u32(gs.ocean) {
            OceanQuality3d::Off => OceanQuality::Off,
            OceanQuality3d::Low => OceanQuality::Low,
            OceanQuality3d::Medium => OceanQuality::Medium,
            OceanQuality3d::High => OceanQuality::High,
        },
        fsr_quality: match FsrQuality3d::from_u32(gs.fsr_quality) {
            FsrQuality3d::Preset => FsrQuality::Preset,
            FsrQuality3d::NativeAa => FsrQuality::NativeAa,
            FsrQuality3d::Quality => FsrQuality::Quality,
            FsrQuality3d::Balanced => FsrQuality::Balanced,
            FsrQuality3d::Performance => FsrQuality::Performance,
            FsrQuality3d::UltraPerformance => FsrQuality::UltraPerformance,
        },
        sharpening: match Sharpening3d::from_u32(gs.sharpening) {
            Sharpening3d::Preset => Sharpening::Preset,
            Sharpening3d::Off => Sharpening::Off,
            Sharpening3d::On => Sharpening::On,
        },
        sharpness: if gs.sharpness.is_finite() {
            gs.sharpness.clamp(0.0, 1.0)
        } else {
            0.0
        },
        smaa_quality: match SmaaQuality3d::from_u32(gs.smaa_quality) {
            SmaaQuality3d::Low => SmaaQuality::Low,
            SmaaQuality3d::Medium => SmaaQuality::Medium,
            SmaaQuality3d::High => SmaaQuality::High,
            SmaaQuality3d::Ultra => SmaaQuality::Ultra,
        },
        anisotropic_filtering: match AnisotropicFiltering3d::from_u32(gs.anisotropic_filtering) {
            AnisotropicFiltering3d::Preset => AnisotropicFiltering::Preset,
            AnisotropicFiltering3d::Off => AnisotropicFiltering::Off,
            AnisotropicFiltering3d::X2 => AnisotropicFiltering::X2,
            AnisotropicFiltering3d::X4 => AnisotropicFiltering::X4,
            AnisotropicFiltering3d::X8 => AnisotropicFiltering::X8,
            AnisotropicFiltering3d::X16 => AnisotropicFiltering::X16,
        },
        bloom: match BloomMode3d::from_u32(gs.bloom) {
            BloomMode3d::Preset => Bloom::Preset,
            BloomMode3d::Off => Bloom::Off,
            BloomMode3d::On => Bloom::On,
        },
        tone_mapping: match ToneMapping3d::from_u32(gs.tone_mapping) {
            ToneMapping3d::KhronosPbrNeutral => ToneMapping::KhronosPbrNeutral,
            ToneMapping3d::AcesFilmic => ToneMapping::AcesFilmic,
            ToneMapping3d::Agx => ToneMapping::Agx,
        },
        shadow_quality: match ShadowQuality3d::from_u32(gs.shadow_quality) {
            ShadowQuality3d::Preset => ShadowQuality::Preset,
            ShadowQuality3d::Low => ShadowQuality::Low,
            ShadowQuality3d::High => ShadowQuality::High,
        },
        soft_shadows: match SoftShadows3d::from_u32(gs.soft_shadows) {
            SoftShadows3d::Preset => SoftShadows::Preset,
            SoftShadows3d::Off => SoftShadows::Off,
            SoftShadows3d::On => SoftShadows::On,
        },
        ambient_occlusion: match AmbientOcclusionQuality3d::from_u32(gs.ambient_occlusion) {
            AmbientOcclusionQuality3d::Preset => AmbientOcclusionQuality::Preset,
            AmbientOcclusionQuality3d::Off => AmbientOcclusionQuality::Off,
            AmbientOcclusionQuality3d::Low => AmbientOcclusionQuality::Low,
            AmbientOcclusionQuality3d::Medium => AmbientOcclusionQuality::Medium,
            AmbientOcclusionQuality3d::High => AmbientOcclusionQuality::High,
            AmbientOcclusionQuality3d::Ultra => AmbientOcclusionQuality::Ultra,
        },
        screen_space_reflections: match ScreenSpaceReflections3d::from_u32(
            gs.screen_space_reflections,
        ) {
            ScreenSpaceReflections3d::Preset => ScreenSpaceReflections::Preset,
            ScreenSpaceReflections3d::Off => ScreenSpaceReflections::Off,
            ScreenSpaceReflections3d::Half => ScreenSpaceReflections::Half,
            ScreenSpaceReflections3d::Full => ScreenSpaceReflections::Full,
        },
        reflection_method: match ReflectionMethod3d::from_u32(gs.reflection_method) {
            ReflectionMethod3d::Crystal => ReflectionMethod::Crystal,
            ReflectionMethod3d::Velvet => ReflectionMethod::Velvet,
        },
        world_space_reflections: match WorldSpaceReflections3d::from_u32(gs.world_space_reflections)
        {
            WorldSpaceReflections3d::Off => WorldSpaceReflections::Off,
            WorldSpaceReflections3d::Moving => WorldSpaceReflections::Moving,
            WorldSpaceReflections3d::All => WorldSpaceReflections::All,
        },
        planar_reflections: match PlanarReflections3d::from_u32(gs.planar_reflections) {
            PlanarReflections3d::Off => PlanarReflections::Off,
            PlanarReflections3d::Quarter => PlanarReflections::Quarter,
            PlanarReflections3d::Half => PlanarReflections::Half,
            PlanarReflections3d::Full => PlanarReflections::Full,
        },
        water_caustics: match CausticsQuality3d::from_u32(gs.water_caustics) {
            CausticsQuality3d::Off => CausticsQuality::Off,
            CausticsQuality3d::Low => CausticsQuality::Low,
            CausticsQuality3d::High => CausticsQuality::High,
        },
        hardware_ray_tracing: gs.hardware_ray_tracing,
        ray_traced_shadows: gs.ray_traced_shadows,
        ray_traced_shadow_quality: match RayTracedShadowQuality3d::from_u32(
            gs.ray_traced_shadow_quality,
        ) {
            RayTracedShadowQuality3d::Preset => RayTracedShadowQuality::Preset,
            RayTracedShadowQuality3d::Low => RayTracedShadowQuality::Low,
            RayTracedShadowQuality3d::High => RayTracedShadowQuality::High,
        },
        contact_shadows: match ContactShadows3d::from_u32(gs.contact_shadows) {
            ContactShadows3d::Off => ContactShadows::Off,
            ContactShadows3d::Short => ContactShadows::Short,
            ContactShadows3d::Medium => ContactShadows::Medium,
            ContactShadows3d::Long => ContactShadows::Long,
        },
        occlusion_culling: gs.occlusion_culling,
        atmosphere: gs.atmosphere,
        fog_quality: match FogQuality3d::from_u32(gs.fog_quality) {
            FogQuality3d::Preset => FogQuality::Preset,
            FogQuality3d::Low => FogQuality::Low,
            FogQuality3d::High => FogQuality::High,
        },
        fog_fields: gs.fog_fields,
        dynamic_gi: match DynamicGiQuality3d::from_u32(gs.dynamic_gi) {
            DynamicGiQuality3d::Preset => DynamicGiQuality::Preset,
            DynamicGiQuality3d::Off => DynamicGiQuality::Off,
            DynamicGiQuality3d::Low => DynamicGiQuality::Low,
            DynamicGiQuality3d::High => DynamicGiQuality::High,
            DynamicGiQuality3d::Ultra => DynamicGiQuality::Ultra,
        },
        fog_filter: gs.fog_filter,
        volume_paths: gs.volume_paths,
        heat_distortion: gs.heat_distortion,
        depth_of_field: match DepthOfFieldQuality3d::from_u32(gs.depth_of_field) {
            DepthOfFieldQuality3d::Off => DepthOfField::Off,
            DepthOfFieldQuality3d::Low => DepthOfField::Low,
            DepthOfFieldQuality3d::Medium => DepthOfField::Medium,
            DepthOfFieldQuality3d::High => DepthOfField::High,
        },
        motion_blur: match MotionBlurQuality3d::from_u32(gs.motion_blur) {
            MotionBlurQuality3d::Off => MotionBlur::Off,
            MotionBlurQuality3d::Reduced => MotionBlur::Reduced,
            MotionBlurQuality3d::Full => MotionBlur::Full,
        },
    }
}

/// Whether a change between two `Settings` affects render targets or shadow atlas sizing
/// (requiring `View::resize`).
#[must_use]
pub(crate) fn sizing_changed(a: &Settings, b: &Settings) -> bool {
    a.preset != b.preset
        || a.scene_resolution != b.scene_resolution
        || a.antialiasing != b.antialiasing
        || a.fsr_quality != b.fsr_quality
        || a.shadow_quality != b.shadow_quality
}

pub(crate) fn primary_camera(
    world: &World,
    cam_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
) -> Option<(EntityId, Camera3d, WorldTransform3d)> {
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

    best.map(|(_, entity, camera, wt)| (entity, camera, wt))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_primary_camera(
    world: &World,
    cam_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    origin: &FloatingOriginTracker,
    interpolator: &PoseInterpolator,
    alpha: f32,
    viewport_size: [u32; 2],
    camera_poses: &mut FxHashMap<EntityId, (WorldTransform3d, WorldTransform3d)>,
    last_camera_pos: &mut Option<Vec3>,
) -> (Camera, u32, bool) {
    let aspect = (viewport_size[0].max(1) as f32) / (viewport_size[1].max(1) as f32);
    let best = primary_camera(world, cam_cid, wt_cid);
    let Some((entity, cam, wt)) = best else {
        if !camera_poses.is_empty() {
            camera_poses.retain(|eid, _| world.entities().is_alive(*eid));
        }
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

    let is_static = world
        .entities()
        .get(entity)
        .is_some_and(|s| s.flags.contains(EntityFlags::STATIC));
    let (eye, rot, interp_cut) = if is_static {
        camera_poses.remove(&entity);
        (
            origin.relative_transform(&wt),
            normalize_quat_or_identity(wt.rotation),
            false,
        )
    } else {
        let (prev_wt, curr_wt) = camera_poses.entry(entity).or_insert((wt, wt));
        *curr_wt = wt;
        let interp = interpolator.interpolate(
            prev_wt,
            &wt,
            origin.render_origin_chunk,
            origin.chunk_size,
            alpha,
        );
        (
            interp.position,
            normalize_quat_or_identity(interp.rotation),
            interp.camera_cut,
        )
    };
    camera_poses.retain(|eid, _| world.entities().is_alive(*eid));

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
        cam.camera_cut || interp_cut || jumped,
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
    let mut stack_buf = [0u8; core::mem::size_of::<Environment3d>()];
    let size = <Environment3d as Tune>::SCHEMA.size;
    let mut env = if world.read_tuner_raw(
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

/// Extract authored [`GraphicsSettings3d`] from tuner or entity component, or `None` if neither is set.
pub(crate) fn extract_graphics_settings(
    world: &World,
    gs_cid: Option<ComponentId>,
) -> Option<GraphicsSettings3d> {
    let mut stack_buf = [0u8; core::mem::size_of::<GraphicsSettings3d>()];
    let size = <GraphicsSettings3d as Tune>::SCHEMA.size;
    let mut out = if world.read_tuner_raw(
        <GraphicsSettings3d as Tune>::SCHEMA.slug_hash,
        &mut stack_buf[..size],
    ) {
        Some(GraphicsSettings3d::read_tune_bytes(&stack_buf[..size]))
    } else {
        None
    };

    if let Some(cid) = gs_cid {
        let mut found = false;
        world.for_each_read_pages(&[cid], &[], &mut |entities, cols| {
            if !found && !entities.is_empty() {
                out = Some(<GraphicsSettings3d as Component>::read_component_bytes(
                    &cols[0][..size],
                ));
                found = true;
            }
        });
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_dynamic_gi_cascades(
    scene: &mut Scene,
    device: &wgpu::Device,
    eye: Vec3,
    origin: &FloatingOriginTracker,
    env: &Environment3d,
    settings: &Settings,
    last: &mut CachedDdgiConfig,
) {
    let enabled = env.dynamic_gi
        && scene.ray_data() != sgl_3d::RayData::Disabled
        && env.ddgi_cascade_count > 0
        && settings.dynamic_gi != DynamicGiQuality::Off;
    if !enabled {
        if last.count > 0 {
            let _ = scene.set_dynamic_gi_volumes(device, &[]);
            *last = CachedDdgiConfig::default();
        }
        return;
    }

    let requested_count = (env.ddgi_cascade_count as usize).min(4);
    let render_origin_world_offset =
        origin.render_origin_chunk.to_ivec3().as_vec3() * origin.chunk_size;
    let anchor = if env.ddgi_follow_camera {
        eye
    } else {
        env.ddgi_fixed_center - render_origin_world_offset
    };

    let coarse_bounds = if env.ddgi_coarse_fixed
        && env.ddgi_coarse_min.is_finite()
        && env.ddgi_coarse_max.is_finite()
        && (env.ddgi_coarse_max - env.ddgi_coarse_min).min_element() > 0.5
    {
        const TARGET_COARSE_SPACING: f32 = 1.75;
        let raw_extent = env.ddgi_coarse_max - env.ddgi_coarse_min;
        let inset = Vec3::splat(0.35).min(raw_extent * 0.2);
        let c_origin = (env.ddgi_coarse_min + inset) - render_origin_world_offset;
        let c_extent = (raw_extent - 2.0 * inset).max(Vec3::splat(0.5));
        let max_p = env.ddgi_coarse_probes.map(|n| n.clamp(2, 64));
        let mut c_probes = [2u32; 3];
        let mut c_spacing = Vec3::ONE;
        for axis in 0..3 {
            c_probes[axis] =
                ((c_extent[axis] / TARGET_COARSE_SPACING).ceil() as u32 + 1).clamp(2, max_p[axis]);
            c_spacing[axis] = c_extent[axis] / ((c_probes[axis] - 1) as f32);
        }
        Some(DynamicGiVolume {
            origin: c_origin,
            spacing: c_spacing,
            probes: c_probes,
        })
    } else {
        None
    };

    let inner_slots = if coarse_bounds.is_some() {
        requested_count.saturating_sub(1)
    } else {
        requested_count
    };
    let min_p = if requested_count > 1 { 5 } else { 2 };
    let probes = [
        env.ddgi_probes_xz.clamp(min_p, 64),
        env.ddgi_probes_y.clamp(min_p, 64),
        env.ddgi_probes_xz.clamp(min_p, 64),
    ];

    let mut cascades = [DynamicGiVolume {
        origin: Vec3::ZERO,
        spacing: Vec3::ONE,
        probes,
    }; 4];
    let mut out_count = 0usize;
    let mut prev_longest = 0.05f32;
    let coarse_longest = coarse_bounds.map_or(f32::INFINITY, |c| c.spacing.max_element());

    for i in 0..inner_slots {
        let raw_xz = env.ddgi_spacings[i];
        let mut sxz = if raw_xz.is_finite() {
            raw_xz.max(0.05)
        } else {
            prev_longest
        };
        let raw_y = env.ddgi_spacings_y[i];
        let mut sy = if raw_y.is_finite() && raw_y > 0.0 {
            raw_y.max(0.05)
        } else {
            sxz
        };
        if sxz.max(sy) < prev_longest {
            if sxz >= sy {
                sxz = prev_longest;
            } else {
                sy = prev_longest;
            }
        }
        let spacing = Vec3::new(sxz, sy, sxz);
        let longest = spacing.max_element();
        if longest >= coarse_longest {
            continue;
        }
        prev_longest = longest;
        let half_extent = spacing * Vec3::from_array(probes.map(|n| (n - 1) as f32)) * 0.5;
        // Pass origins unsnapped so SGL snaps probes to its lattice while keeping
        // continuous `InstalledVolume::fade` across cascade handovers.
        cascades[out_count] = DynamicGiVolume {
            origin: anchor - half_extent,
            spacing,
            probes,
        };
        out_count += 1;
    }

    if let Some(coarse) = coarse_bounds
        && out_count < 4
    {
        cascades[out_count] = coarse;
        out_count += 1;
    }

    let stationary = last.count == out_count
        && cascades[..out_count]
            .iter()
            .zip(&last.cascades[..out_count])
            .all(|(a, b)| {
                a.probes == b.probes
                    && a.spacing == b.spacing
                    && (a.origin - b.origin).abs().cmple(Vec3::splat(1e-4)).all()
            });
    if stationary {
        return;
    }

    let new_cfg = CachedDdgiConfig {
        count: out_count,
        cascades,
    };

    if scene
        .set_dynamic_gi_volumes(device, &cascades[..out_count])
        .is_ok()
    {
        *last = new_cfg;
    }
}

pub(crate) fn to_sgl_light(
    comp: &PointSpotLight3d,
    wt: &WorldTransform3d,
    origin: &FloatingOriginTracker,
    cookie_image: Option<DecalImageId>,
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
            width: comp.rect_size.x.max(0.01),
            height: comp.rect_size.y.max(0.01),
        },
        _ => LightShape::Point {
            radius: comp.radius.max(0.0),
        },
    };
    let cookie = if comp.shape == 1 {
        cookie_image.map(|image| LightCookie {
            image,
            up: rot * Vec3::Y,
        })
    } else {
        None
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
        specular: comp.specular.max(0.0),
        fog_energy: comp.fog_energy.max(0.0),
        casts_shadow: comp.casts_shadow,
        shadow_opacity: comp.shadow_opacity.clamp(0.0, 1.0),
        cookie,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackedLight {
    pub light_id: LightId,
    pub last_wt: WorldTransform3d,
    pub last_comp: PointSpotLight3d,
    pub last_cookie: Option<DecalImageId>,
    pub seen_mark: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_point_spot_lights(
    world: &World,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    origin: &FloatingOriginTracker,
    decal_atlas: &mut DecalAtlasRegistry,
    assets: &mut AssetSource,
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
                let cookie_image = if comp.shape == 1 && !comp.cookie.is_none() {
                    decal_atlas.resolve_or_load(scene, assets, comp.cookie)
                } else {
                    None
                };

                if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    if entry.last_wt != wt
                        || entry.last_comp != comp
                        || entry.last_cookie != cookie_image
                    {
                        let sgl_light = to_sgl_light(&comp, &wt, origin, cookie_image);
                        if let Err(err) = scene.set_light(queue, entry.light_id, sgl_light) {
                            out_err = Some(format!("set_light failed: {err}"));
                            return;
                        }
                        entry.last_wt = wt;
                        entry.last_comp = comp;
                        entry.last_cookie = cookie_image;
                    }
                } else {
                    let sgl_light = to_sgl_light(&comp, &wt, origin, cookie_image);
                    match scene.add_light(device, queue, sgl_light) {
                        Ok(light_id) => {
                            tracked.insert(
                                entity,
                                TrackedLight {
                                    light_id,
                                    last_wt: wt,
                                    last_comp: comp,
                                    last_cookie: cookie_image,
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

#[inline]
fn to_sgl_cg_section(sec: &ColorGradingSection3d) -> ColorGradingSection {
    ColorGradingSection {
        saturation: sec.saturation.max(0.0),
        contrast: sec.contrast.max(0.0),
        gamma: sec.gamma.max(1e-4),
        gain: sec.gain,
        lift: sec.lift,
    }
}

/// Build an `sgl_3d::FrameInput` from `world` directional lights and [`Environment3d`] with zero heap allocations.
#[allow(clippy::too_many_arguments)]
pub fn build_frame_input(
    world: &World,
    dir_light_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    origin: &FloatingOriginTracker,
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
        intensity: env.hemisphere_intensity.max(0.0),
    };
    input.environment = if env.procedural_sky {
        FrameEnvironment::Sky(Sky::default())
    } else {
        FrameEnvironment::None
    };
    input.backdrop = if env.procedural_sky {
        Backdrop::Environment {
            yaw: env.backdrop_yaw_rad,
            brightness: env.backdrop_brightness.max(0.0),
        }
    } else {
        Backdrop::Color(env.backdrop_color.max(Vec3::ZERO).to_array())
    };
    input.diffuse_environment = EnvironmentLight {
        yaw: env.backdrop_yaw_rad,
        intensity: env.diffuse_env_intensity.max(0.0),
    };
    input.reflection_environment = EnvironmentLight {
        yaw: env.backdrop_yaw_rad,
        intensity: env.reflection_env_intensity.max(0.0),
    };
    input.atmosphere = env.atmosphere;
    input.fog = Fog {
        density: env.fog_density.max(0.0),
        albedo: env.fog_albedo.clamp(Vec3::ZERO, Vec3::ONE).to_array(),
        anisotropy: env.fog_anisotropy.clamp(-0.9, 0.9),
        ambient: env.fog_ambient.clamp(0.0, 1.0),
        height: env.fog_height - (origin.render_origin_chunk.y as f32 * origin.chunk_size),
        height_falloff: env.fog_height_falloff.max(0.0),
        length: env.fog_length.max(0.1),
        start: env.fog_start.max(0.0),
        sky_affect: env.fog_sky_affect.clamp(0.0, 1.0),
    };
    input.mist = Mist {
        thin_color: env.mist_thin_color.max(Vec3::ZERO).to_array(),
        dense_color: env.mist_dense_color.max(Vec3::ZERO).to_array(),
        opacity: env.mist_opacity.clamp(0.0, 1.0),
        width: env.mist_width.max(0.01),
        height: env.mist_height.max(0.01),
        drift: env.mist_drift.to_array(),
    };
    input.bloom = BloomParameters {
        intensity: env.bloom_intensity.clamp(0.0, 1.0),
    };
    input.exposure = Exposure {
        stops: env.exposure_stops,
        automatic: env.auto_exposure.then(|| AutoExposure {
            speed_brighten: env.auto_exposure_speed_brighten.max(0.0),
            speed_darken: env.auto_exposure_speed_darken.max(0.0),
            correction_min: env.auto_exposure_min_stops,
            correction_max: env.auto_exposure_max_stops,
            ..AutoExposure::default()
        }),
    };
    input.local_exposure = LocalExposure {
        highlight_contrast: env.local_exposure_highlight_contrast.clamp(0.0, 1.0),
        shadow_contrast: env.local_exposure_shadow_contrast.clamp(0.0, 1.0),
    };
    input.color_grading = ColorGrading {
        global: ColorGradingGlobal {
            temperature: env.cg_temperature,
            tint: env.cg_tint,
            hue: env.cg_hue,
            post_saturation: env.cg_post_saturation.max(0.0),
            midtones_start: env.cg_midtones_start.max(0.0),
            midtones_end: env.cg_midtones_end.max(env.cg_midtones_start.max(0.0)),
        },
        shadows: to_sgl_cg_section(&env.cg_shadows),
        midtones: to_sgl_cg_section(&env.cg_midtones),
        highlights: to_sgl_cg_section(&env.cg_highlights),
        agx_look: match AgxLook3d::from_u32(env.cg_agx_look) {
            AgxLook3d::None => AgxLook::None,
            AgxLook3d::Punchy => AgxLook::Punchy,
            AgxLook3d::Golden => AgxLook::Golden,
        },
    };
    input.ambient_occlusion_radius = env.ambient_occlusion_radius.clamp(0.01, 10_000.0);
    input.shadow_softness = if env.shadow_softness.is_finite() {
        env.shadow_softness.max(0.0)
    } else {
        1.0
    };
    input
}

pub(crate) fn material_override_for(mesh: &mycelium_api::Mesh3d) -> sgl_3d::MaterialOverride {
    if mesh.base_color == glam::Vec4::ONE && mesh.emissive == Vec3::ZERO && mesh.emits_into_gi {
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
            emits_into_gi: mesh.emits_into_gi,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderBridge;

    #[test]
    fn water_profiles_resolve_without_view_resize() {
        use CausticsQuality as Light;
        use OceanQuality as Sea;
        for (profile, ocean, caustics, fog) in [
            (GraphicsSettings3d::low(), Sea::Off, Light::Off, false),
            (GraphicsSettings3d::medium(), Sea::Low, Light::Low, true),
            (GraphicsSettings3d::high(), Sea::Medium, Light::Low, true),
            (GraphicsSettings3d::ultra(), Sea::High, Light::High, true),
        ] {
            let s = graphics_settings_to_sgl(&profile);
            assert_eq!(
                (s.ocean, s.water_caustics, s.fog_fields),
                (ocean, caustics, fog)
            );
            let disabled = Settings {
                ocean: Sea::Off,
                water_caustics: Light::Off,
                fog_fields: false,
                ..s
            };
            assert!(!sizing_changed(&s, &disabled));
        }
    }

    #[test]
    fn three_tier_presets_and_preset_quality_variants_map_to_sgl() {
        assert_eq!(
            graphics_settings_to_sgl(&GraphicsSettings3d::low()).preset,
            RenderPreset::Low
        );
        let med = graphics_settings_to_sgl(&GraphicsSettings3d::medium());
        assert_eq!(med.preset, RenderPreset::Medium);
        assert_eq!(med.fsr_quality, FsrQuality::Preset);
        assert_eq!(med.anisotropic_filtering, AnisotropicFiltering::Preset);
        assert_eq!(med.shadow_quality, ShadowQuality::Preset);
        assert_eq!(med.ambient_occlusion, AmbientOcclusionQuality::Preset);
        assert_eq!(med.screen_space_reflections, ScreenSpaceReflections::Preset);
        assert_eq!(med.fog_quality, FogQuality::Preset);
        assert_eq!(med.dynamic_gi, DynamicGiQuality::Preset);
        assert_eq!(
            graphics_settings_to_sgl(&GraphicsSettings3d::high()).preset,
            RenderPreset::High
        );
        assert_eq!(
            graphics_settings_to_sgl(&GraphicsSettings3d::ultra()).preset,
            RenderPreset::High
        );
    }

    #[test]
    fn rotated_strip_keeps_its_footprint_through_ecs_extraction() {
        // A 4 m strip across Z, hanging 0.5 m across X. Reusing the point
        // radius or dropping roll makes its world-space corner land elsewhere.
        let strip = PointSpotLight3d {
            shape: 2,
            rect_size: glam::Vec2::new(4.0, 0.5),
            ..PointSpotLight3d::default()
        };
        let mut bytes = vec![0; PointSpotLight3d::SCHEMA.size];
        strip.write_component_bytes(&mut bytes);
        let wt = WorldTransform3d {
            rotation: glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)
                * glam::Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            ..WorldTransform3d::default()
        };
        let origin = FloatingOriginTracker::new(mycelium_api::ChunkCoord::ZERO, 32.0);
        let light = to_sgl_light(
            &PointSpotLight3d::read_component_bytes(&bytes),
            &wt,
            &origin,
            None,
        );
        let LightShape::Rect {
            direction,
            width_axis,
            width,
            height,
        } = light.shape
        else {
            panic!("lost the rectangular area light");
        };
        let corner = (width_axis * width + direction.cross(width_axis) * height) * 0.5;
        assert!(direction.distance(Vec3::NEG_Y) < 1e-5);
        assert!(corner.distance(Vec3::new(0.25, 0., -2.)) < 1e-5);
    }

    #[test]
    fn ddgi_cascades_pass_unsnapped_origins_across_sub_spacing_camera_motion() {
        let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
            eprintln!("skipping unsnapped DDGI origin test: no GPU adapter");
            return;
        };

        let mut env = Environment3d::indoor_tight([1.0, 2.0, 4.0, 8.0], 5, 5);
        env.ddgi_cascade_count = 2;
        env.ddgi_follow_camera = true;
        let settings = Settings {
            dynamic_gi: DynamicGiQuality::High,
            ..Settings::default()
        };
        let origin = FloatingOriginTracker::new(mycelium_api::ChunkCoord::ZERO, 32.0);
        let mut last = CachedDdgiConfig::default();

        let base_eye = Vec3::new(0.0, 1.0, 0.0);
        sync_dynamic_gi_cascades(
            &mut bridge.scene,
            &bridge.device.device,
            base_eye,
            &origin,
            &env,
            &settings,
            &mut last,
        );
        let initial: Vec<_> = bridge.scene.dynamic_gi_volumes().collect();
        assert_eq!(initial.len(), 2);
        assert!((initial[0].origin - Vec3::new(-2.0, -1.0, -2.0)).length() <= 1e-5);
        assert!((initial[1].origin - Vec3::new(-4.0, -3.0, -4.0)).length() <= 1e-5);

        // Move the camera by a sub-spacing fraction (< 0.5 spacing on every axis).
        // Pre-rounding would keep both cascade origins unchanged; passing them
        // unsnapped lets SGL preserve continuous cascade handover fades.
        let delta = Vec3::new(0.37, 0.19, -0.23);
        let moved_eye = base_eye + delta;
        sync_dynamic_gi_cascades(
            &mut bridge.scene,
            &bridge.device.device,
            moved_eye,
            &origin,
            &env,
            &settings,
            &mut last,
        );
        let moved: Vec<_> = bridge.scene.dynamic_gi_volumes().collect();
        assert_eq!(moved.len(), 2);
        assert!(
            (moved[0].origin - (Vec3::new(-2.0, -1.0, -2.0) + delta)).length() <= 1e-5,
            "cascade 0 origin was snapped: got {}, expected {}",
            moved[0].origin,
            Vec3::new(-2.0, -1.0, -2.0) + delta
        );
        assert!(
            (moved[1].origin - (Vec3::new(-4.0, -3.0, -4.0) + delta)).length() <= 1e-5,
            "cascade 1 origin was snapped: got {}, expected {}",
            moved[1].origin,
            Vec3::new(-4.0, -3.0, -4.0) + delta
        );

        // Sub-threshold stationary jitter (< 1e-4) skips redundant uploads.
        let saved_origin = last.cascades[0].origin;
        sync_dynamic_gi_cascades(
            &mut bridge.scene,
            &bridge.device.device,
            moved_eye + Vec3::splat(1e-5),
            &origin,
            &env,
            &settings,
            &mut last,
        );
        assert_eq!(last.cascades[0].origin, saved_origin);

        // Cumulative slow creep across frames unlatches as soon as total drift
        // from the last applied origin exceeds 1e-4 m (no unbounded drift).
        for step in 1..=2 {
            sync_dynamic_gi_cascades(
                &mut bridge.scene,
                &bridge.device.device,
                moved_eye + Vec3::splat(8e-5 * step as f32),
                &origin,
                &env,
                &settings,
                &mut last,
            );
        }
        let crept: Vec<_> = bridge.scene.dynamic_gi_volumes().collect();
        assert!(
            (crept[0].origin - (saved_origin + Vec3::splat(1.6e-4))).length() <= 1e-6,
            "cumulative slow creep stayed latched: got {}, expected {}",
            crept[0].origin,
            saved_origin + Vec3::splat(1.6e-4)
        );
    }

    #[test]
    fn ddgi_cascades_support_anisotropic_vertical_spacing_and_level_fitted_coarse_bounds() {
        let Ok(mut bridge) = RenderBridge::new_headless(64, 64, 32.0) else {
            eprintln!("skipping anisotropic DDGI test: no GPU adapter");
            return;
        };

        let env = Environment3d::indoor_tight([0.40, 0.85, 1.90, 5.0], 12, 8)
            .with_ddgi_spacings_y([0.40, 0.65, 1.00, 1.35])
            .with_coarse_bounds(
                Vec3::new(976.36, -4.49, -40.97),
                Vec3::new(1095.79, 8.49, 32.64),
                [16, 10, 16],
            );
        let settings = Settings {
            dynamic_gi: DynamicGiQuality::High,
            ..Settings::default()
        };
        let mut origin = FloatingOriginTracker::new(mycelium_api::ChunkCoord::new(32, 0, 0), 32.0);
        let mut last = CachedDdgiConfig::default();

        let eye0 = Vec3::new(12.0, 1.6, -8.0);
        sync_dynamic_gi_cascades(
            &mut bridge.scene,
            &bridge.device.device,
            eye0,
            &origin,
            &env,
            &settings,
            &mut last,
        );
        let v0: Vec<_> = bridge.scene.dynamic_gi_volumes().collect();
        assert_eq!(v0.len(), 4);
        assert_eq!(v0[1].spacing, Vec3::new(0.85, 0.65, 0.85));
        assert_eq!(v0[2].spacing, Vec3::new(1.90, 1.00, 1.90));
        assert_eq!(v0[3].probes, [16, 9, 16]);
        assert!(
            v0[3].spacing.y < 1.6 && v0[3].spacing.x > 7.5,
            "coarse volume should fit level Y tightly while spanning level XZ: {:?}",
            v0[3]
        );
        let coarse_world_origin =
            v0[3].origin + origin.render_origin_chunk.to_ivec3().as_vec3() * 32.0;

        // Shift floating render origin by +2 chunks (64 m) and move camera: inner cascades
        // follow the camera while the level-wide coarse cascade stays anchored in world space.
        let delta = origin
            .update(mycelium_api::ChunkCoord::new(34, 0, 0))
            .expect("2-chunk shift triggers floating origin move");
        bridge.move_origin(delta).unwrap();
        let eye1 = Vec3::new(4.5, 1.8, -10.25);
        sync_dynamic_gi_cascades(
            &mut bridge.scene,
            &bridge.device.device,
            eye1,
            &origin,
            &env,
            &settings,
            &mut last,
        );
        let v1: Vec<_> = bridge.scene.dynamic_gi_volumes().collect();
        assert_eq!(v1.len(), 4);
        let moved_coarse_world =
            v1[3].origin + origin.render_origin_chunk.to_ivec3().as_vec3() * 32.0;
        assert!(
            (moved_coarse_world - coarse_world_origin).length() <= 1e-4,
            "coarse volume drifted across floating-origin shift: {moved_coarse_world} vs {coarse_world_origin}"
        );
        let expected_fine_center = v1[0].origin + v1[0].spacing * Vec3::new(5.5, 3.5, 5.5);
        assert!((expected_fine_center - eye1).length() <= 1e-5);
    }
}
