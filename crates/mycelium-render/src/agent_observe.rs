//! `observe_view` preset composition (`Single`, `Turntable4`, `OrthoTopMap`, `BeforeAfter`) (`CAP-2`, `CAP-3`).

use std::collections::{BTreeMap, BTreeSet};

use mycelium_api::SpatialQueryBackend;
use mycelium_ecs::World;

use crate::agent_camera::{
    AgentCameraPose, ObserveChannel, ObserveOutput, ObservePinMarker, ObservePreset,
    ObserveZoneMarker, blit_quadrant, ortho_top_pose, turntable_poses,
};
use crate::agent_view::AgentViewState;
use crate::bitmap_font::{draw_text_5x7, fill_rect_rgba};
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
    zones: &[ObserveZoneMarker],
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
            zones,
            chunk_size,
            include_hud,
        )
        .await;
    }
    if preset == ObservePreset::BeforeAfter {
        return run_before_after(
            bridge,
            world,
            spatial,
            pose,
            w,
            h,
            &req,
            pins,
            zones,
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
            &mut buf, w, h, world, spatial, &eff_pose, chunk_size, pins, zones, is_ortho,
        );
        out_channels.insert(
            ObserveChannel::Annotated.as_str().to_owned(),
            encode_rgba_png(&buf, w, h)?,
        );
    }
    if let Some(base) = rgba {
        bridge.last_agent_rgba = Some((w, h, base));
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

impl ObserveOutput {
    /// Compare two independent renders at the same pose, including depth,
    /// normals and segmentation. Keep the after frame's entity list.
    pub fn compare_to(mut self, before: &Self) -> Result<Self, String> {
        let (w, h) = (self.width, self.height);
        let decode = |png: &[u8]| {
            let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
                .map_err(|e| e.to_string())?;
            if image.width() != w || image.height() != h {
                return Err("Observation dimensions differ".to_string());
            }
            Ok(image.into_rgba8())
        };
        for (name, png) in &mut self.channels {
            let first = before
                .channels
                .get(name)
                .ok_or_else(|| format!("Missing baseline for {name}"))?;
            let first = decode(first)?;
            let last = decode(png)?;
            let diff = build_amplified_diff_rgba8(&first, &last);
            let sheet = compose_three_panel_sheet(&first, &last, &diff, w, h);
            *png = encode_rgba_png(&sheet, w * 3, h)?;
        }
        self.width *= 3;
        Ok(self)
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_before_after(
    bridge: &mut RenderBridge,
    world: &World,
    spatial: Option<&dyn SpatialQueryBackend>,
    pose: &AgentCameraPose,
    w: u32,
    h: u32,
    req: &BTreeSet<ObserveChannel>,
    pins: &[ObservePinMarker],
    zones: &[ObserveZoneMarker],
    chunk_size: f32,
    include_hud: bool,
) -> Result<ObserveOutput, String> {
    let current_rgba = bridge
        .render_single_agent_rgba8_async(
            world,
            pose,
            w,
            h,
            sgl_3d::settings::Antialiasing::Smaa,
            include_hud,
        )
        .await?;

    let before_rgba = match &bridge.last_agent_rgba {
        Some((pw, ph, prev_buf))
            if *pw > 0
                && *ph > 0
                && prev_buf.len() == (*pw as usize).saturating_mul(*ph as usize) * 4 =>
        {
            if *pw == w && *ph == h {
                prev_buf.clone()
            } else {
                nearest_resample_rgba8(prev_buf, *pw, *ph, w, h)
            }
        }
        _ => current_rgba.clone(),
    };
    bridge.last_agent_rgba = Some((w, h, current_rgba.clone()));

    let diff_rgba = build_amplified_diff_rgba8(&before_rgba, &current_rgba);
    let sheet_w = w * 3;
    let sheet_h = h;
    let mut out_channels = BTreeMap::new();
    let mut visible_entities = Vec::new();

    if req.contains(&ObserveChannel::Rgb) {
        let sheet = compose_three_panel_sheet(&before_rgba, &current_rgba, &diff_rgba, w, h);
        out_channels.insert(
            ObserveChannel::Rgb.as_str().to_owned(),
            encode_rgba_png(&sheet, sheet_w, sheet_h)?,
        );
    }
    if req.contains(&ObserveChannel::Annotated) {
        let mut ann_after = current_rgba.clone();
        visible_entities = draw_annotated_overlay(
            &mut ann_after,
            w,
            h,
            world,
            spatial,
            pose,
            chunk_size,
            pins,
            zones,
            false,
        );
        let sheet = compose_three_panel_sheet(&before_rgba, &ann_after, &diff_rgba, w, h);
        out_channels.insert(
            ObserveChannel::Annotated.as_str().to_owned(),
            encode_rgba_png(&sheet, sheet_w, sheet_h)?,
        );
    }

    let (d, n, s) = render_geometric_buffers(
        w,
        h,
        world,
        spatial,
        pose,
        chunk_size,
        req.contains(&ObserveChannel::Depth),
        req.contains(&ObserveChannel::Normal),
        req.contains(&ObserveChannel::Segmentation),
    );
    let zero_panel = (d.is_some() || n.is_some() || s.is_some()).then(|| {
        let mut z = vec![0_u8; (w as usize) * (h as usize) * 4];
        for px in z.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        z
    });
    for (ch, opt) in [
        (ObserveChannel::Depth, d),
        (ObserveChannel::Normal, n),
        (ObserveChannel::Segmentation, s),
    ] {
        if let (Some(buf), Some(zero)) = (opt, zero_panel.as_ref()) {
            let sheet = compose_three_panel_sheet(&buf, &buf, zero, w, h);
            out_channels.insert(
                ch.as_str().to_owned(),
                encode_rgba_png(&sheet, sheet_w, sheet_h)?,
            );
        }
    }

    bridge.last_agent_rgba = Some((w, h, current_rgba));

    Ok(ObserveOutput {
        width: sheet_w,
        height: sheet_h,
        channels: out_channels,
        visible_entities,
    })
}

fn nearest_resample_rgba8(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut dst = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let sy = ((u64::from(y) * u64::from(src_h)) / u64::from(dst_h)).min(u64::from(src_h - 1))
            as usize;
        for x in 0..dst_w {
            let sx = ((u64::from(x) * u64::from(src_w)) / u64::from(dst_w))
                .min(u64::from(src_w - 1)) as usize;
            let s_off = (sy * (src_w as usize) + sx) * 4;
            let d_off = ((y * dst_w + x) as usize) * 4;
            dst[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
        }
    }
    dst
}

fn build_amplified_diff_rgba8(before: &[u8], after: &[u8]) -> Vec<u8> {
    let mut diff = vec![0_u8; after.len()];
    for ((b_px, a_px), d_px) in before
        .as_chunks::<4>()
        .0
        .iter()
        .zip(after.as_chunks::<4>().0.iter())
        .zip(diff.as_chunks_mut::<4>().0.iter_mut())
    {
        let dr = (i32::from(a_px[0]) - i32::from(b_px[0])).unsigned_abs() * 4;
        let dg = (i32::from(a_px[1]) - i32::from(b_px[1])).unsigned_abs() * 4;
        let db = (i32::from(a_px[2]) - i32::from(b_px[2])).unsigned_abs() * 4;
        *d_px = [dr.min(255) as u8, dg.min(255) as u8, db.min(255) as u8, 255];
    }
    diff
}

fn compose_three_panel_sheet(before: &[u8], after: &[u8], diff: &[u8], w: u32, h: u32) -> Vec<u8> {
    let sheet_w = w * 3;
    let mut sheet = vec![0_u8; (sheet_w as usize) * (h as usize) * 4];
    blit_quadrant(&mut sheet, sheet_w, before, w, h, 0, 0);
    blit_quadrant(&mut sheet, sheet_w, after, w, h, w, 0);
    blit_quadrant(&mut sheet, sheet_w, diff, w, h, w * 2, 0);

    for (panel_idx, label) in [(0_u32, "BEFORE"), (1_u32, "AFTER"), (2_u32, "DIFF")] {
        let px0 = (panel_idx * w) as i32 + 2;
        let py0 = 2_i32;
        let text_w = (label.len() as i32) * 6;
        let px1 = (px0 + text_w + 3).min(((panel_idx + 1) * w) as i32 - 1);
        let py1 = (py0 + 9).min(h as i32 - 1);
        if px1 > px0 && py1 > py0 {
            fill_rect_rgba(
                &mut sheet,
                sheet_w,
                h,
                px0,
                py0,
                px1,
                py1,
                [12, 15, 22, 210],
            );
        }
        draw_text_5x7(
            &mut sheet,
            sheet_w,
            h,
            px0 + 2,
            py0 + 1,
            label,
            [245, 248, 255, 255],
        );
    }
    sheet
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
    zones: &[ObserveZoneMarker],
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
                &mut ann, sub_w, sub_h, world, spatial, q_pose, chunk_size, pins, zones, false,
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

    if let Some(sheet) = rgb_s.as_ref().or(ann_s.as_ref()) {
        bridge.last_agent_rgba = Some((sheet_w, sheet_h, sheet.clone()));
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
