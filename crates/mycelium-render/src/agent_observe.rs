//! `observe_view` preset composition (`Single`, `Turntable4`, `OrthoTopMap`) (`CAP-2`, `CAP-3`).

use std::collections::{BTreeMap, BTreeSet};

use mycelium_api::SpatialQueryBackend;
use mycelium_ecs::World;

use crate::agent_camera::{
    AgentCameraPose, ObserveChannel, ObserveOutput, ObservePinMarker, ObservePreset, blit_quadrant,
    ortho_top_pose, turntable_poses,
};
use crate::agent_view::AgentViewState;
use crate::bridge::RenderBridge;
use crate::semantic_overlay::{draw_annotated_overlay, draw_metric_scale_bar};
use crate::semantic_raster::{encode_rgba_png, render_geometric_buffers};

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_observe_view(
    bridge: &mut RenderBridge,
    world: &World,
    spatial: Option<&dyn SpatialQueryBackend>,
    pose: &AgentCameraPose,
    preset: ObservePreset,
    width: u32,
    height: u32,
    channels: &[ObserveChannel],
    pins: &[ObservePinMarker],
    include_hud: bool,
) -> Result<ObserveOutput, String> {
    let (w, h) = (width.max(1), height.max(1));
    let req: BTreeSet<ObserveChannel> = channels.iter().copied().collect();
    bridge.sync_assets_and_dirty(world);
    bridge.sync_3d_world(world)?;
    if bridge.agent_view.is_none() {
        bridge.agent_view = Some(AgentViewState::new(
            &bridge.renderer_3d,
            &bridge.device,
            w,
            h,
            *pose,
            false,
        )?);
    }

    let chunk_size = bridge.origin.chunk_size;
    if preset == ObservePreset::Turntable4 {
        return run_turntable4(
            bridge,
            world,
            spatial,
            pose,
            w,
            h,
            &req,
            pins,
            chunk_size,
            include_hud,
        )
        .await;
    }

    let is_ortho = preset == ObservePreset::OrthoTopMap;
    let eff_pose = if is_ortho {
        ortho_top_pose(pose, chunk_size)
    } else {
        *pose
    };
    let aa = if is_ortho {
        sgl_3d::settings::Antialiasing::Off
    } else {
        sgl_3d::settings::Antialiasing::Smaa
    };

    let rgba = if req.contains(&ObserveChannel::Rgb) || req.contains(&ObserveChannel::Annotated) {
        Some(
            bridge
                .render_single_agent_rgba8_async(world, &eff_pose, w, h, aa, include_hud)
                .await?,
        )
    } else {
        None
    };

    let mut out_channels = BTreeMap::new();
    let mut visible_entities = Vec::new();
    if req.contains(&ObserveChannel::Rgb)
        && let Some(base) = &rgba
    {
        let mut buf = base.clone();
        if is_ortho {
            draw_metric_scale_bar(&mut buf, w, h, eff_pose.ortho_height);
        }
        out_channels.insert(
            ObserveChannel::Rgb.as_str().to_owned(),
            encode_rgba_png(&buf, w, h)?,
        );
    }
    if req.contains(&ObserveChannel::Annotated)
        && let Some(base) = &rgba
    {
        let mut buf = base.clone();
        visible_entities = draw_annotated_overlay(
            &mut buf, w, h, world, spatial, &eff_pose, chunk_size, pins, is_ortho,
        );
        out_channels.insert(
            ObserveChannel::Annotated.as_str().to_owned(),
            encode_rgba_png(&buf, w, h)?,
        );
    }

    let (d, n, s) = render_geometric_buffers(
        w,
        h,
        world,
        spatial,
        &eff_pose,
        chunk_size,
        req.contains(&ObserveChannel::Depth),
        req.contains(&ObserveChannel::Normal),
        req.contains(&ObserveChannel::Segmentation),
    );
    for (ch, opt) in [
        (ObserveChannel::Depth, d),
        (ObserveChannel::Normal, n),
        (ObserveChannel::Segmentation, s),
    ] {
        if let Some(buf) = opt {
            out_channels.insert(ch.as_str().to_owned(), encode_rgba_png(&buf, w, h)?);
        }
    }

    Ok(ObserveOutput {
        width: w,
        height: h,
        channels: out_channels,
        visible_entities,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_turntable4(
    bridge: &mut RenderBridge,
    world: &World,
    spatial: Option<&dyn SpatialQueryBackend>,
    pose: &AgentCameraPose,
    w: u32,
    h: u32,
    req: &BTreeSet<ObserveChannel>,
    pins: &[ObservePinMarker],
    chunk_size: f32,
    include_hud: bool,
) -> Result<ObserveOutput, String> {
    let (sub_w, sub_h) = ((w / 2).max(1), (h / 2).max(1));
    let (sheet_w, sheet_h) = (sub_w * 2, sub_h * 2);
    let poses = turntable_poses(pose, chunk_size);
    let sheet_len = (sheet_w * sheet_h * 4) as usize;
    let mut rgb_s = req
        .contains(&ObserveChannel::Rgb)
        .then(|| vec![0_u8; sheet_len]);
    let mut ann_s = req
        .contains(&ObserveChannel::Annotated)
        .then(|| vec![0_u8; sheet_len]);
    let mut dep_s = req
        .contains(&ObserveChannel::Depth)
        .then(|| vec![0_u8; sheet_len]);
    let mut nrm_s = req
        .contains(&ObserveChannel::Normal)
        .then(|| vec![0_u8; sheet_len]);
    let mut seg_s = req
        .contains(&ObserveChannel::Segmentation)
        .then(|| vec![0_u8; sheet_len]);

    let mut visible_set = BTreeSet::new();
    for (q, q_pose) in poses.iter().enumerate() {
        let (qx, qy) = ((q as u32 % 2) * sub_w, (q as u32 / 2) * sub_h);
        let rgba = if rgb_s.is_some() || ann_s.is_some() {
            Some(
                bridge
                    .render_single_agent_rgba8_async(
                        world,
                        q_pose,
                        sub_w,
                        sub_h,
                        sgl_3d::settings::Antialiasing::Smaa,
                        include_hud,
                    )
                    .await?,
            )
        } else {
            None
        };
        if let (Some(sheet), Some(base)) = (&mut rgb_s, &rgba) {
            blit_quadrant(sheet, sheet_w, base, sub_w, sub_h, qx, qy);
        }
        if let (Some(sheet), Some(base)) = (&mut ann_s, &rgba) {
            let mut ann = base.clone();
            visible_set.extend(draw_annotated_overlay(
                &mut ann, sub_w, sub_h, world, spatial, q_pose, chunk_size, pins, false,
            ));
            blit_quadrant(sheet, sheet_w, &ann, sub_w, sub_h, qx, qy);
        }
        let (d, n, s) = render_geometric_buffers(
            sub_w,
            sub_h,
            world,
            spatial,
            q_pose,
            chunk_size,
            dep_s.is_some(),
            nrm_s.is_some(),
            seg_s.is_some(),
        );
        if let (Some(sheet), Some(buf)) = (&mut dep_s, &d) {
            blit_quadrant(sheet, sheet_w, buf, sub_w, sub_h, qx, qy);
        }
        if let (Some(sheet), Some(buf)) = (&mut nrm_s, &n) {
            blit_quadrant(sheet, sheet_w, buf, sub_w, sub_h, qx, qy);
        }
        if let (Some(sheet), Some(buf)) = (&mut seg_s, &s) {
            blit_quadrant(sheet, sheet_w, buf, sub_w, sub_h, qx, qy);
        }
    }

    let mut out_channels = BTreeMap::new();
    for (ch, opt) in [
        (ObserveChannel::Rgb, rgb_s),
        (ObserveChannel::Annotated, ann_s),
        (ObserveChannel::Depth, dep_s),
        (ObserveChannel::Normal, nrm_s),
        (ObserveChannel::Segmentation, seg_s),
    ] {
        if let Some(buf) = opt {
            out_channels.insert(
                ch.as_str().to_owned(),
                encode_rgba_png(&buf, sheet_w, sheet_h)?,
            );
        }
    }
    Ok(ObserveOutput {
        width: sheet_w,
        height: sheet_h,
        channels: out_channels,
        visible_entities: visible_set.into_iter().collect(),
    })
}
