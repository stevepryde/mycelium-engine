//! `Decal3d`, `LiveSpecularProbe3d`, and `Glow3d` scene extraction and post-frame probe refresh
//! pacing (`REN-7`, `ARCH-4`).

use glam::{Mat4, Quat, Vec3, Vec4};
use mycelium_api::{
    Component, Decal3d, Glow3d, GlowShape3d, LiveSpecularProbe3d, ProbeRefreshPace3d, WorldHost,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ComponentId, EntityFlags, EntityId};
use rustc_hash::FxHashMap;
use sgl_3d::effects::{Glow, GlowBatch, GlowKind, GlowProfile};
use sgl_3d::settings::Settings;
use sgl_3d::timing::GpuTiming;
use sgl_3d::{
    Decal, DecalId, DecalImageId, FrameInput, LiveSpecularProbe, LiveSpecularProbeId, ProbeRefresh,
    ProbeRefreshPace, Renderer, Scene, SpecularProbeBox, View,
};

use crate::asset_source::AssetSource;
use crate::decal_atlas::DecalAtlasRegistry;
use crate::origin::{FloatingOriginTracker, PoseInterpolator, normalize_quat_or_identity};

/// SGL3D hard cap on live specular probes per `Scene`.
pub const MAX_LIVE_PROBES: usize = 16;

/// Maximum transient glow vertices accepted by `Scene::update_effects`.
pub const MAX_GLOW_VERTICES: usize = sgl_3d::heat_distortion::MAX_VERTICES;

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackedDecal {
    pub decal_id: DecalId,
    pub last_wt: WorldTransform3d,
    pub last_comp: Decal3d,
    pub last_imgs: [Option<DecalImageId>; 3],
    pub seen_mark: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackedProbe {
    pub probe_id: LiveSpecularProbeId,
    pub last_wt: WorldTransform3d,
    pub last_comp: LiveSpecularProbe3d,
    pub face_size: u32,
    pub pace: ProbeRefreshPace,
    pub remaining_warmup: u32,
    pub frames_since_publish: u32,
    pub dirty_refresh: bool,
    sky_dirty: bool,
    pub seen_mark: u64,
}

/// The sun and sky drive SGL's filtered environment. Camera height can
/// also start a filter cycle without changing the room's lighting.
#[derive(Clone, Copy, PartialEq)]
struct ProbeSky {
    sky: sgl_3d::FrameEnvironment,
    sun: [Option<sgl_3d::DirectionalLight>; 2],
}

#[derive(Clone, Copy, PartialEq)]
struct ProbeLighting {
    backdrop: sgl_3d::Backdrop,
    hemisphere: sgl_3d::HemisphereLight,
    diffuse: sgl_3d::EnvironmentLight,
    reflection: sgl_3d::EnvironmentLight,
    atmosphere: bool,
}

#[derive(Default)]
pub(crate) struct EffectsExtractorState {
    last_lighting: Option<ProbeLighting>,
    last_sky: Option<ProbeSky>,
    pub tracked_decals: FxHashMap<EntityId, TrackedDecal>,
    pub tracked_probes: FxHashMap<EntityId, TrackedProbe>,
    pub scene_probe_face_size: Option<u32>,
    pub probe_cap_warned: bool,
    pub in_flight_probe: Option<EntityId>,
    pub last_published_probe: Option<EntityId>,
    pub has_finished_primary_frame: bool,
    pub published_probe_count: u64,
    pub probe_order_scratch: Vec<EntityId>,
    pub glow_vertices: Vec<Glow>,
    pub last_glow_vertices: Vec<Glow>,
    pub glow_poses: FxHashMap<EntityId, (WorldTransform3d, WorldTransform3d)>,
    pub had_active_glows: bool,
    pub has_dormant_glows: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_decals(
    world: &World,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    origin: &FloatingOriginTracker,
    decal_atlas: &mut DecalAtlasRegistry,
    assets: &mut AssetSource,
    decal_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    tracked: &mut FxHashMap<EntityId, TrackedDecal>,
    stale_entities: &mut Vec<EntityId>,
    mark: u64,
) -> Result<(), String> {
    let mut out_err: Option<String> = None;
    if let (Some(decal_cid), Some(wt_cid)) = (decal_cid, wt_cid) {
        let required = [decal_cid, wt_cid];
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            if out_err.is_some() {
                return;
            }
            let d_sz = Decal3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let comp = Decal3d::read_component_bytes(&cols[0][row * d_sz..(row + 1) * d_sz]);
                let entity_visible = world
                    .entities()
                    .get(entity)
                    .is_some_and(|s| s.flags.contains(EntityFlags::VISIBLE));
                if !entity_visible || !comp.visible || comp.base_color_map.is_none() {
                    continue;
                }
                let Some(base_color) =
                    decal_atlas.resolve_or_load(scene, assets, comp.base_color_map)
                else {
                    continue;
                };
                let normal = if !comp.normal_map.is_none() {
                    decal_atlas.resolve_or_load(scene, assets, comp.normal_map)
                } else {
                    None
                };
                let metallic_roughness = if !comp.metallic_roughness_map.is_none() {
                    decal_atlas.resolve_or_load(scene, assets, comp.metallic_roughness_map)
                } else {
                    None
                };
                let imgs = [Some(base_color), normal, metallic_roughness];
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );

                if let Some(entry) = tracked.get_mut(&entity) {
                    entry.seen_mark = mark;
                    if entry.last_wt != wt || entry.last_comp != comp || entry.last_imgs != imgs {
                        let sgl_decal = build_sgl_decal(
                            &comp,
                            &wt,
                            origin,
                            base_color,
                            normal,
                            metallic_roughness,
                        );
                        if let Err(err) = scene.set_decal(queue, entry.decal_id, sgl_decal) {
                            out_err = Some(format!("set_decal failed: {err}"));
                            return;
                        }
                        entry.last_wt = wt;
                        entry.last_comp = comp;
                        entry.last_imgs = imgs;
                    }
                } else {
                    let sgl_decal =
                        build_sgl_decal(&comp, &wt, origin, base_color, normal, metallic_roughness);
                    match scene.add_decal(device, queue, sgl_decal) {
                        Ok(decal_id) => {
                            tracked.insert(
                                entity,
                                TrackedDecal {
                                    decal_id,
                                    last_wt: wt,
                                    last_comp: comp,
                                    last_imgs: imgs,
                                    seen_mark: mark,
                                },
                            );
                        }
                        Err(err) => {
                            out_err = Some(format!("add_decal failed: {err}"));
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
            let _ = scene.remove_decal(entry.decal_id);
        }
    }
    Ok(())
}

fn build_sgl_decal(
    decal: &Decal3d,
    wt: &WorldTransform3d,
    origin: &FloatingOriginTracker,
    base_color: DecalImageId,
    normal: Option<DecalImageId>,
    metallic_roughness: Option<DecalImageId>,
) -> Decal {
    Decal {
        position: origin.relative_transform(wt),
        rotation: normalize_quat_or_identity(wt.rotation),
        size: (decal.size * wt.scale.abs()).max(Vec3::splat(1e-3)),
        base_color,
        normal,
        metallic_roughness,
        color: decal.color.clamp(Vec4::ZERO, Vec4::ONE).to_array(),
        base_color_mix: decal.base_color_mix.clamp(0.0, 1.0),
        upper_fade: decal.upper_fade.max(0.0),
        lower_fade: decal.lower_fade.max(0.0),
        normal_fade: decal.normal_fade.clamp(0.0, 0.9999),
    }
}

fn to_sgl_pace(raw: u32) -> ProbeRefreshPace {
    match ProbeRefreshPace3d::from_u32(raw) {
        ProbeRefreshPace3d::FacePerCall => ProbeRefreshPace::FacePerCall,
        ProbeRefreshPace3d::FacesThenFilter => ProbeRefreshPace::FacesThenFilter,
        ProbeRefreshPace3d::Whole => ProbeRefreshPace::Whole,
    }
}

fn build_sgl_probe(
    comp: &LiveSpecularProbe3d,
    wt: &WorldTransform3d,
    origin: &FloatingOriginTracker,
    face_size: u32,
) -> LiveSpecularProbe {
    let rot = normalize_quat_or_identity(wt.rotation);
    let pos = origin.relative_transform(wt);
    // Strictly rigid world_to_local (ignore entity scale; SGL3D requires determinant == 1.0).
    let local_to_world = Mat4::from_rotation_translation(rot, pos);
    let world_to_local = local_to_world.inverse();

    let inf_min = comp.influence_min;
    let inf_max = comp.influence_max.max(inf_min + Vec3::splat(0.05));
    let blend = comp.blend.max(Vec3::ZERO);

    let (proxy, local_offset) = if comp.use_box_proxy {
        let p_min = comp.proxy_min;
        let p_max = comp.proxy_max.max(p_min + Vec3::splat(0.05));
        let inset = Vec3::splat(1e-3).min((p_max - p_min) * 0.25);
        let clamped_offset = comp.capture_offset.clamp(p_min + inset, p_max - inset);
        (
            Some(SpecularProbeBox {
                min: p_min,
                max: p_max,
            }),
            clamped_offset,
        )
    } else {
        (None, comp.capture_offset)
    };
    let center = local_to_world.transform_point3(local_offset);

    LiveSpecularProbe {
        center,
        world_to_local,
        influence: SpecularProbeBox {
            min: inf_min,
            max: inf_max,
        },
        blend,
        proxy,
        face_size,
        hidden_groups: comp.hidden_groups,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_live_probes(
    world: &World,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    origin: &FloatingOriginTracker,
    probe_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    state: &mut EffectsExtractorState,
    stale_entities: &mut Vec<EntityId>,
    mark: u64,
) -> Result<(), String> {
    let mut out_err: Option<String> = None;
    let mut active_candidates = 0usize;

    if let (Some(probe_cid), Some(wt_cid)) = (probe_cid, wt_cid) {
        let required = [probe_cid, wt_cid];
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            if out_err.is_some() {
                return;
            }
            let p_sz = LiveSpecularProbe3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                let comp = LiveSpecularProbe3d::read_component_bytes(
                    &cols[0][row * p_sz..(row + 1) * p_sz],
                );
                let entity_enabled = world
                    .entities()
                    .get(entity)
                    .is_some_and(|s| s.flags.contains(EntityFlags::ENABLED));
                if !entity_enabled || !comp.active {
                    continue;
                }
                active_candidates += 1;
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );
                let desired_face = comp.face_size.clamp(64, 1024).next_power_of_two();
                let pace = to_sgl_pace(comp.refresh_pace);

                if let Some(entry) = state.tracked_probes.get_mut(&entity) {
                    entry.seen_mark = mark;
                    entry.pace = pace;
                    if entry.last_wt != wt || entry.last_comp != comp {
                        let sgl_probe = build_sgl_probe(&comp, &wt, origin, entry.face_size);
                        if let Err(err) =
                            scene.set_live_specular_probe(queue, entry.probe_id, sgl_probe)
                        {
                            out_err = Some(format!("set_live_specular_probe failed: {err}"));
                            return;
                        }
                        entry.last_wt = wt;
                        entry.last_comp = comp;
                        entry.dirty_refresh = true;
                    }
                } else {
                    if state.tracked_probes.len() >= MAX_LIVE_PROBES {
                        if !state.probe_cap_warned {
                            log::warn!(
                                "LiveSpecularProbe3d cap ({MAX_LIVE_PROBES}) reached; extra probes ignored"
                            );
                            state.probe_cap_warned = true;
                        }
                        continue;
                    }
                    let face_size = match state.scene_probe_face_size {
                        Some(existing) => existing,
                        None => {
                            state.scene_probe_face_size = Some(desired_face);
                            desired_face
                        }
                    };
                    let sgl_probe = build_sgl_probe(&comp, &wt, origin, face_size);
                    match scene.add_live_specular_probe(device, queue, sgl_probe) {
                        Ok(probe_id) => {
                            state.tracked_probes.insert(
                                entity,
                                TrackedProbe {
                                    probe_id,
                                    last_wt: wt,
                                    last_comp: comp,
                                    face_size,
                                    pace,
                                    remaining_warmup: comp.warmup_refreshes,
                                    frames_since_publish: 0,
                                    dirty_refresh: false,
                                    sky_dirty: false,
                                    seen_mark: mark,
                                },
                            );
                        }
                        Err(err) => {
                            out_err = Some(format!("add_live_specular_probe failed: {err}"));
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
    for (&entity, entry) in &state.tracked_probes {
        if entry.seen_mark != mark {
            stale_entities.push(entity);
        }
    }
    for &entity in stale_entities.iter() {
        if let Some(entry) = state.tracked_probes.remove(&entity) {
            if state.in_flight_probe == Some(entity) {
                state.in_flight_probe = None;
            }
            let _ = scene.remove_live_specular_probe(device, queue, entry.probe_id);
        }
    }
    if state.tracked_probes.is_empty() {
        state.last_lighting = None;
        state.last_sky = None;
        state.scene_probe_face_size = None;
        state.in_flight_probe = None;
    }
    if active_candidates <= MAX_LIVE_PROBES {
        state.probe_cap_warned = false;
    }
    Ok(())
}

/// Step at most one live specular probe refresh strictly *after* `Renderer::finish_frame` (`REN-7`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_live_probe_refreshes(
    state: &mut EffectsExtractorState,
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scene: &mut Scene,
    primary_view: &mut View,
    input: &FrameInput,
    settings: &Settings,
    gpu_timing: Option<&GpuTiming>,
) {
    if !state.has_finished_primary_frame || state.tracked_probes.is_empty() {
        return;
    }

    let sky = ProbeSky {
        sky: input.environment,
        sun: input.directional_lights,
    };
    let lighting = ProbeLighting {
        backdrop: input.backdrop,
        hemisphere: input.hemisphere_light,
        diffuse: input.diffuse_environment,
        reflection: input.reflection_environment,
        atmosphere: input.atmosphere,
    };
    let sky_changed = state.last_sky.replace(sky).is_some_and(|old| old != sky);
    let lighting_changed = state
        .last_lighting
        .replace(lighting)
        .is_some_and(|old| old != lighting);
    let pending_sky = primary_view.sky_environment_pending();
    for entry in state.tracked_probes.values_mut() {
        entry.sky_dirty |= sky_changed;
        entry.dirty_refresh |= lighting_changed;
        entry.frames_since_publish = entry.frames_since_publish.saturating_add(1);
    }

    let target_entity = if let Some(in_flight) = state.in_flight_probe {
        if state.tracked_probes.contains_key(&in_flight) {
            Some(in_flight)
        } else {
            state.in_flight_probe = None;
            None
        }
    } else {
        None
    };

    let target_entity = target_entity.or_else(|| {
        state.probe_order_scratch.clear();
        for (&entity, entry) in &state.tracked_probes {
            let needs_periodic = entry.last_comp.refresh_interval_frames > 0
                && entry.frames_since_publish >= entry.last_comp.refresh_interval_frames;
            // Check at selection time: a new sky cycle can begin between
            // two probes, and room updates must keep moving through it.
            if entry.remaining_warmup > 0
                || entry.dirty_refresh
                || needs_periodic
                || (entry.sky_dirty && !pending_sky)
            {
                state.probe_order_scratch.push(entity);
            }
        }
        state.probe_order_scratch.sort_unstable();
        if let Some(last) = state.last_published_probe {
            state
                .probe_order_scratch
                .iter()
                .copied()
                .find(|&e| e > last)
                .or_else(|| state.probe_order_scratch.first().copied())
        } else {
            state.probe_order_scratch.first().copied()
        }
    });

    let Some(entity) = target_entity else {
        return;
    };
    let Some(entry) = state.tracked_probes.get_mut(&entity) else {
        return;
    };

    // Consume only the request that started this capture. A room may
    // change after the first face. Its new request must survive publication.
    let starting = state.in_flight_probe != Some(entity);
    let result = renderer.refresh_specular_probe(
        device,
        queue,
        scene,
        primary_view,
        input,
        settings,
        gpu_timing,
        entry.probe_id,
        entry.pace,
    );
    if matches!(result, Ok(ProbeRefresh::Published | ProbeRefresh::InFlight)) {
        if starting {
            entry.dirty_refresh = false;
            entry.sky_dirty = false;
        }
        // A face taken under an unfinished sky only obliges this probe
        // to recapture once filtering completes.
        entry.sky_dirty |= pending_sky;
    }
    match result {
        Ok(ProbeRefresh::Published) => {
            entry.remaining_warmup = entry.remaining_warmup.saturating_sub(1);
            entry.frames_since_publish = 0;
            state.in_flight_probe = None;
            state.last_published_probe = Some(entity);
            state.published_probe_count = state.published_probe_count.saturating_add(1);
        }
        Ok(ProbeRefresh::InFlight) => {
            state.in_flight_probe = Some(entity);
        }
        Ok(ProbeRefresh::Waiting) => {}
        Err(err) => {
            log::warn!("refresh_specular_probe failed for {entity}: {err}");
            state.in_flight_probe = None;
        }
    }
}

/// Expand one [`Glow3d`] primitive into `sgl_3d::effects::Glow` triangle-list vertices,
/// respecting `MAX_GLOW_VERTICES` with zero heap allocations once `out` has capacity (`ARCH-4`).
pub fn append_glow_vertices(
    glow: &Glow3d,
    pos: Vec3,
    rot: Quat,
    cam_right: Vec3,
    cam_up: Vec3,
    out: &mut Vec<Glow>,
) {
    if !glow.visible || glow.color.w <= 0.0 {
        return;
    }
    let color = glow.color.max(Vec4::ZERO).to_array();
    let soft_distance = glow.soft_distance.max(0.0);

    match GlowShape3d::from_u32(glow.shape) {
        GlowShape3d::Billboard => {
            if out.len() + 6 > MAX_GLOW_VERTICES {
                return;
            }
            let hw = glow.extent_or_tail.x.abs().max(1e-3) * 0.5;
            let hh = glow.extent_or_tail.y.abs().max(1e-3) * 0.5;
            let p00 = (pos - cam_right * hw - cam_up * hh).to_array();
            let p10 = (pos + cam_right * hw - cam_up * hh).to_array();
            let p11 = (pos + cam_right * hw + cam_up * hh).to_array();
            let p01 = (pos - cam_right * hw + cam_up * hh).to_array();
            let mk = |position| Glow {
                position,
                color,
                uv: [0.0; 2],
                kind: GlowKind::Uniform,
                soft_distance,
            };
            out.push(mk(p00));
            out.push(mk(p10));
            out.push(mk(p11));
            out.push(mk(p00));
            out.push(mk(p11));
            out.push(mk(p01));
        }
        GlowShape3d::TaperedPlume => {
            if out.len() + 12 > MAX_GLOW_VERTICES {
                return;
            }
            let dir = rot * Vec3::NEG_Z;
            let axis_a = rot * Vec3::X;
            let axis_b = rot * Vec3::Y;
            let half_w = glow.extent_or_tail.x.abs().max(0.01) * 0.5;
            let length = glow.extent_or_tail.y.abs().max(0.01);
            let tip = pos + dir * length;
            let profile = GlowProfile {
                taper: glow.taper.max(0.0),
                ripple_frequency: glow.ripple_frequency.to_array(),
                ripple_amplitude: glow.ripple_amplitude.clamp(0.0, 0.5),
            };
            for axis in [axis_a, axis_b] {
                let side = axis * half_w;
                let b0 = (pos - side).to_array();
                let b1 = (pos + side).to_array();
                let t1 = (tip + side).to_array();
                let t0 = (tip - side).to_array();
                let mk = |position, uv| Glow {
                    position,
                    color,
                    uv,
                    kind: GlowKind::Tapered { profile },
                    soft_distance,
                };
                out.push(mk(b0, [0.0, 0.0]));
                out.push(mk(b1, [1.0, 0.0]));
                out.push(mk(t1, [1.0, 1.0]));
                out.push(mk(b0, [0.0, 0.0]));
                out.push(mk(t1, [1.0, 1.0]));
                out.push(mk(t0, [0.0, 1.0]));
            }
        }
        GlowShape3d::TracerLine => {
            if out.len() + 6 > MAX_GLOW_VERTICES {
                return;
            }
            let a = pos.to_array();
            let b = (pos + rot * glow.extent_or_tail).to_array();
            // Note: in SGL3D's `glow.wgsl`, `delta = end - start`, so reversing `(position, other)`
            // flips the perpendicular normal; matching sides pair `(a, -0.5)` with `(b, +0.5)`.
            let mk = |position, other, offset| Glow {
                position,
                color,
                uv: [0.0; 2],
                kind: GlowKind::Line { other, offset },
                soft_distance: 0.0,
            };
            let v0 = mk(a, b, -0.5);
            let v1 = mk(a, b, 0.5);
            let v2 = mk(b, a, -0.5);
            let v3 = mk(b, a, 0.5);
            out.push(v0);
            out.push(v1);
            out.push(v2);
            out.push(v0);
            out.push(v2);
            out.push(v3);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sync_glows(
    world: &World,
    scene: &mut Scene,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    origin: &FloatingOriginTracker,
    interpolator: &PoseInterpolator,
    alpha: f32,
    camera_view: Mat4,
    glow_cid: Option<ComponentId>,
    wt_cid: Option<ComponentId>,
    state: &mut EffectsExtractorState,
) -> Result<(), String> {
    state.glow_vertices.clear();
    state.has_dormant_glows = false;

    if let (Some(glow_cid), Some(wt_cid)) = (glow_cid, wt_cid) {
        let cam_right = Vec3::new(
            camera_view.x_axis.x,
            camera_view.y_axis.x,
            camera_view.z_axis.x,
        )
        .try_normalize()
        .unwrap_or(Vec3::X);
        let cam_up = Vec3::new(
            camera_view.x_axis.y,
            camera_view.y_axis.y,
            camera_view.z_axis.y,
        )
        .try_normalize()
        .unwrap_or(Vec3::Y);

        let required = [glow_cid, wt_cid];
        let vertices = &mut state.glow_vertices;
        let glow_poses = &mut state.glow_poses;
        world.for_each_read_pages(&required, &[], &mut |entities, cols| {
            let g_sz = Glow3d::SCHEMA.size;
            let wt_sz = WorldTransform3d::SCHEMA.size;
            for (row, &entity) in entities.iter().enumerate() {
                if vertices.len() >= MAX_GLOW_VERTICES {
                    return;
                }
                let (entity_visible, is_static) =
                    world.entities().get(entity).map_or((false, false), |s| {
                        (
                            s.flags.contains(EntityFlags::VISIBLE),
                            s.flags.contains(EntityFlags::STATIC),
                        )
                    });
                if !entity_visible {
                    continue;
                }
                let glow = Glow3d::read_component_bytes(&cols[0][row * g_sz..(row + 1) * g_sz]);
                if !glow.visible || glow.color.w <= 0.0 {
                    state.has_dormant_glows = true;
                    continue;
                }
                let wt = WorldTransform3d::read_component_bytes(
                    &cols[1][row * wt_sz..(row + 1) * wt_sz],
                );
                let (pos, rot) = if is_static {
                    (
                        origin.relative_transform(&wt),
                        normalize_quat_or_identity(wt.rotation),
                    )
                } else {
                    let (prev_wt, curr_wt) = glow_poses.entry(entity).or_insert((wt, wt));
                    *curr_wt = wt;
                    let interp = interpolator.interpolate(
                        prev_wt,
                        &wt,
                        origin.render_origin_chunk,
                        origin.chunk_size,
                        alpha,
                    );
                    (interp.position, normalize_quat_or_identity(interp.rotation))
                };
                append_glow_vertices(&glow, pos, rot, cam_right, cam_up, vertices);
            }
        });
        glow_poses.retain(|eid, _| world.entities().is_alive(*eid));
    }

    let changed = state.glow_vertices != state.last_glow_vertices;
    if changed && (!state.glow_vertices.is_empty() || state.had_active_glows) {
        scene
            .update_effects(device, queue, &[GlowBatch::new(&state.glow_vertices)])
            .map_err(|err| format!("Scene::update_effects failed: {err}"))?;
        state.last_glow_vertices.clear();
        state
            .last_glow_vertices
            .extend_from_slice(&state.glow_vertices);
        state.had_active_glows = !state.glow_vertices.is_empty();
    }
    Ok(())
}
