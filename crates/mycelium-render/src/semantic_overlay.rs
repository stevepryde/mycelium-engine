//! Offscreen 2D semantic annotation overlay (`CAP-2`, `CAP-3`).

use glam::{Mat4, Quat, Vec2, Vec3, Vec4};
use mycelium_api::SpatialQueryBackend;
use mycelium_ecs::World;

use crate::agent_camera::{AgentCameraPose, ObservePinMarker};
use crate::semantic_raster::{
    MeshPrimitiveProxy, entity_badge_color, gather_mesh_proxies, is_entity_occluded,
};

/// Draw 1 m / 10 m ground grid ticks, `+X/+Y/+Z` compass, occlusion-culled AABB wireframes +
/// `@<raw_entity_id>` badges, `@pin` markers, and optional metric scale bar onto `rgba` (`CAP-2`).
#[allow(clippy::too_many_arguments)]
pub fn draw_annotated_overlay(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    world: &World,
    spatial: Option<&dyn SpatialQueryBackend>,
    pose: &AgentCameraPose,
    chunk_size: f32,
    pins: &[ObservePinMarker],
    draw_scale_bar: bool,
) -> Vec<u64> {
    let origin_chunk = pose.eye.chunk;
    let aspect = (width.max(1) as f32) / (height.max(1) as f32);
    let vp = pose.view_proj_matrix(origin_chunk, chunk_size, aspect);
    let eye_rel = pose.eye.relative_to(origin_chunk, chunk_size);
    let look_rel = pose.look_at.relative_to(origin_chunk, chunk_size);

    draw_ground_grid_ticks(rgba, width, height, vp, look_rel);

    let proxies = gather_mesh_proxies(world, origin_chunk, chunk_size);
    let mut visible_entities = Vec::new();

    for (idx, proxy) in proxies.iter().enumerate() {
        let Some((min_px, max_px, corners_px)) = project_proxy_box(proxy, vp, width, height) else {
            continue;
        };
        if is_entity_occluded(proxy, idx, &proxies, spatial, pose.eye, eye_rel, chunk_size) {
            continue;
        }
        visible_entities.push(proxy.entity.raw());
        let color = entity_badge_color(proxy.entity.raw());
        draw_aabb_wireframe(rgba, width, height, &corners_px, color);

        let badge = format!("@{}", proxy.entity.raw());
        let anchor_x = ((min_px.x + max_px.x) * 0.5).round() as i32;
        let anchor_y = (min_px.y.round() as i32 - 12).max(2);
        draw_pill_badge(rgba, width, height, anchor_x, anchor_y, &badge, color);
    }

    for pin in pins {
        let rel = pin.pos.relative_to(origin_chunk, chunk_size);
        if let Some(p) = project_point(rel, vp, width, height) {
            let px = p.x.round() as i32;
            let py = p.y.round() as i32;
            let pin_color = [255, 200, 50, 255];
            draw_line(rgba, width, height, px - 5, py, px, py - 5, pin_color);
            draw_line(rgba, width, height, px, py - 5, px + 5, py, pin_color);
            draw_line(rgba, width, height, px + 5, py, px, py + 5, pin_color);
            draw_line(rgba, width, height, px, py + 5, px - 5, py, pin_color);
            let label = if pin.label.starts_with('@') {
                pin.label.clone()
            } else {
                format!("@{}", pin.label)
            };
            draw_pill_badge(rgba, width, height, px, (py - 14).max(2), &label, pin_color);
        }
    }

    draw_compass_widget(rgba, width, height, eye_rel, look_rel, pose.up);
    if draw_scale_bar {
        draw_metric_scale_bar(rgba, width, height, pose.ortho_height);
    }
    visible_entities
}

/// Draw a metric scale bar in the bottom-right corner for `OrthoTopMap` (`CAP-3`).
pub fn draw_metric_scale_bar(rgba: &mut [u8], width: u32, height: u32, ortho_height: f32) {
    if width < 40 || height < 24 {
        return;
    }
    let px_per_m = (height as f32) / ortho_height.max(0.01);
    let candidates = [1.0_f32, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0];
    let max_bar_px = (width as f32) * 0.35;
    let chosen_m = candidates
        .iter()
        .copied()
        .rev()
        .find(|&m| m * px_per_m <= max_bar_px && m * px_per_m >= 16.0)
        .unwrap_or(1.0);
    let bar_px = (chosen_m * px_per_m).round().clamp(16.0, max_bar_px) as i32;

    let margin = 10_i32;
    let x1 = (width as i32) - margin;
    let x0 = (x1 - bar_px).max(4);
    let y_bar = (height as i32) - margin - 4;

    fill_rect(
        rgba,
        width,
        height,
        x0 - 4,
        y_bar - 14,
        x1 + 4,
        y_bar + 6,
        [12, 15, 22, 210],
    );
    let mid = (x0 + x1) / 2;
    fill_rect(
        rgba,
        width,
        height,
        x0,
        y_bar,
        mid,
        y_bar + 3,
        [245, 245, 245, 255],
    );
    fill_rect(
        rgba,
        width,
        height,
        mid,
        y_bar,
        x1,
        y_bar + 3,
        [80, 180, 255, 255],
    );

    let label = format!("{}m", chosen_m as i32);
    draw_text_5x7(
        rgba,
        width,
        height,
        x0,
        y_bar - 10,
        &label,
        [245, 245, 245, 255],
    );
}

fn project_point(rel: Vec3, vp: Mat4, width: u32, height: u32) -> Option<Vec2> {
    let clip = vp * Vec4::new(rel.x, rel.y, rel.z, 1.0);
    if clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    if !ndc.is_finite() {
        return None;
    }
    let x = (ndc.x * 0.5 + 0.5) * (width as f32);
    let y = (0.5 - ndc.y * 0.5) * (height as f32);
    Some(Vec2::new(x, y))
}

fn project_proxy_box(
    proxy: &MeshPrimitiveProxy,
    vp: Mat4,
    width: u32,
    height: u32,
) -> Option<(Vec2, Vec2, [Vec2; 8])> {
    let h = proxy.half_extents;
    let mut corners = [Vec2::ZERO; 8];
    let mut min_p = Vec2::splat(f32::INFINITY);
    let mut max_p = Vec2::splat(f32::NEG_INFINITY);

    for (i, corner_out) in corners.iter_mut().enumerate() {
        let sx = if (i & 1) == 0 { -h.x } else { h.x };
        let sy = if (i & 2) == 0 { -h.y } else { h.y };
        let sz = if (i & 4) == 0 { -h.z } else { h.z };
        let rel = proxy.model_to_rel.transform_point3(Vec3::new(sx, sy, sz));
        let p = project_point(rel, vp, width, height)?;
        *corner_out = p;
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }

    if max_p.x < 0.0 || max_p.y < 0.0 || min_p.x >= width as f32 || min_p.y >= height as f32 {
        return None;
    }
    Some((min_p, max_p, corners))
}

fn draw_aabb_wireframe(rgba: &mut [u8], width: u32, height: u32, c: &[Vec2; 8], color: [u8; 4]) {
    const EDGES: [(usize, usize); 12] = [
        (0, 1),
        (1, 3),
        (3, 2),
        (2, 0),
        (4, 5),
        (5, 7),
        (7, 6),
        (6, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in EDGES {
        draw_line(
            rgba,
            width,
            height,
            c[a].x.round() as i32,
            c[a].y.round() as i32,
            c[b].x.round() as i32,
            c[b].y.round() as i32,
            color,
        );
    }
}

fn draw_ground_grid_ticks(rgba: &mut [u8], width: u32, height: u32, vp: Mat4, center: Vec3) {
    let cx = center.x.round() as i32;
    let cz = center.z.round() as i32;
    for d in -10..=10 {
        let is_major_x = (cx + d).rem_euclid(10) == 0;
        let col_x = if is_major_x {
            [170, 210, 255, 110]
        } else {
            [140, 150, 170, 55]
        };
        let gx = (cx + d) as f32;
        if let (Some(pa), Some(pb)) = (
            project_point(Vec3::new(gx, 0.0, (cz - 10) as f32), vp, width, height),
            project_point(Vec3::new(gx, 0.0, (cz + 10) as f32), vp, width, height),
        ) {
            draw_line(
                rgba,
                width,
                height,
                pa.x as i32,
                pa.y as i32,
                pb.x as i32,
                pb.y as i32,
                col_x,
            );
        }

        let is_major_z = (cz + d).rem_euclid(10) == 0;
        let col_z = if is_major_z {
            [170, 210, 255, 110]
        } else {
            [140, 150, 170, 55]
        };
        let gz = (cz + d) as f32;
        if let (Some(pa), Some(pb)) = (
            project_point(Vec3::new((cx - 10) as f32, 0.0, gz), vp, width, height),
            project_point(Vec3::new((cx + 10) as f32, 0.0, gz), vp, width, height),
        ) {
            draw_line(
                rgba,
                width,
                height,
                pa.x as i32,
                pa.y as i32,
                pb.x as i32,
                pb.y as i32,
                col_z,
            );
        }
    }
}

fn draw_compass_widget(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    eye: Vec3,
    look_at: Vec3,
    up: Vec3,
) {
    if width < 44 || height < 44 {
        return;
    }
    let forward = (look_at - eye).try_normalize().unwrap_or(Vec3::NEG_Z);
    let up_n = up.try_normalize().unwrap_or(Vec3::Y);
    let right = forward.cross(up_n).try_normalize().unwrap_or(Vec3::X);
    let cam_up = right.cross(forward).normalize_or(Vec3::Y);
    let rot_inv = Quat::from_mat3(&glam::Mat3::from_cols(right, cam_up, -forward)).inverse();

    let cx = 24_i32;
    let cy = (height as i32) - 24;
    fill_rect(
        rgba,
        width,
        height,
        cx - 20,
        cy - 20,
        cx + 20,
        cy + 20,
        [14, 16, 24, 195],
    );

    for (axis, label, color) in [
        (Vec3::X, "X", [235, 80, 80, 255]),
        (Vec3::Y, "Y", [85, 225, 95, 255]),
        (Vec3::Z, "Z", [85, 160, 250, 255]),
    ] {
        let v = rot_inv * axis;
        let ex = cx + (v.x * 14.0).round() as i32;
        let ey = cy - (v.y * 14.0).round() as i32;
        draw_line(rgba, width, height, cx, cy, ex, ey, color);
        draw_text_5x7(rgba, width, height, ex - 2, ey - 3, label, color);
    }
}

fn draw_pill_badge(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    center_x: i32,
    top_y: i32,
    text: &str,
    border: [u8; 4],
) {
    let text_w = (text.len() as i32) * 6;
    let pad_x = 3;
    let pill_w = text_w + pad_x * 2;
    let pill_h = 11;
    let x0 = (center_x - pill_w / 2).clamp(1, (width as i32 - pill_w - 1).max(1));
    let y0 = top_y.clamp(1, (height as i32 - pill_h - 1).max(1));
    let x1 = x0 + pill_w;
    let y1 = y0 + pill_h;

    fill_rect(rgba, width, height, x0, y0, x1, y1, [14, 18, 26, 225]);
    draw_line(rgba, width, height, x0, y0, x1, y0, border);
    draw_line(rgba, width, height, x0, y1, x1, y1, border);
    draw_line(rgba, width, height, x0, y0, x0, y1, border);
    draw_line(rgba, width, height, x1, y0, x1, y1, border);
    draw_text_5x7(
        rgba,
        width,
        height,
        x0 + pad_x,
        y0 + 2,
        text,
        [245, 248, 255, 255],
    );
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    color: [u8; 4],
) {
    let sx = x0.max(0);
    let sy = y0.max(0);
    let ex = x1.min(width as i32 - 1);
    let ey = y1.min(height as i32 - 1);
    for y in sy..=ey {
        for x in sx..=ex {
            blend_pixel(rgba, width, height, x, y, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    color: [u8; 4],
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    for _ in 0..4096 {
        blend_pixel(rgba, width, height, x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

#[inline]
fn blend_pixel(rgba: &mut [u8], width: u32, height: u32, x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let off = ((y as u32 * width + x as u32) as usize) * 4;
    let a = f32::from(src[3]) / 255.0;
    if a >= 0.999 {
        rgba[off..off + 4].copy_from_slice(&src);
    } else if a > 0.0 {
        let inv = 1.0 - a;
        for c in 0..3 {
            rgba[off + c] = (f32::from(src[c]) * a + f32::from(rgba[off + c]) * inv).round() as u8;
        }
        rgba[off + 3] = 255;
    }
}

fn draw_text_5x7(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    text: &str,
    color: [u8; 4],
) {
    for (idx, ch) in text.chars().enumerate() {
        let rows = glyph_5x7(ch);
        let gx = x + (idx as i32) * 6;
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 == 1 {
                    blend_pixel(rgba, width, height, gx + rx, y + ry as i32, color);
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '@' => [
            0b01110, 0b10001, 0b10111, 0b10101, 0b10110, 0b10000, 0b01110,
        ],
        'X' | 'x' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' | 'y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' | 'z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        'm' | 'M' => [
            0b00000, 0b00000, 0b11010, 0b10101, 0b10101, 0b10001, 0b10001,
        ],
        'a'..='z' | 'A'..='Z' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        '_' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b11111,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        _ => [0; 7],
    }
}
