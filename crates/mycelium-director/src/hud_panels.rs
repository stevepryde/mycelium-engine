//! World markers, selection feedback, co-play status and agent camera.

use glam::{Vec2, Vec3};
use mycelium_api::WorldPos3d;
use mycelium_protocol::{AnnotationKind, AnnotationStatus};
use sgl_2d::assets::{Handle, Texture};
use sgl_2d::canvas::camera::WorldUnits;
use sgl_2d::canvas::draw::{DrawList, Rect, SpriteInstance};
use sgl_2d::canvas::overlay::Overlay;
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::UiFrame;

use crate::AnnotationEditor;
use crate::deixis::DeixisState;
use crate::flycam::DirectorFlycam;
use crate::hud::StatusBarFlags;

const AMBER_DIRTY: [f32; 4] = [0.98, 0.72, 0.16, 1.0];
const ERROR_BORDER: [f32; 4] = [0.95, 0.30, 0.25, 1.0];
const PIN_COLOR: [f32; 4] = [0.42, 0.91, 0.68, 0.96];
const ZONE_COLOR: [f32; 4] = [0.35, 0.95, 0.55, 0.80];

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_spatial_overlays(
    flycam: &DirectorFlycam,
    deixis: &DeixisState,
    editor: &AnnotationEditor,
    chunk_size: f32,
    draw_list: &mut DrawList,
    white_tex: Handle<Texture>,
    viewport: Vec2,
    hover_cursor: Option<Vec2>,
    show_markers: bool,
) {
    let mut overlay = Overlay {
        white: white_tex,
        color: PIN_COLOR,
        z: -10.0,
        clip: None,
        units: WorldUnits::default(),
    };
    if show_markers {
        for pin in &deixis.pins {
            let pos = WorldPos3d::new(pin.chunk, pin.local_pos);
            if let Some(screen) = flycam.project_world_point(pos, viewport, chunk_size) {
                overlay.circle(&mut draw_list.screen, screen, 6.0, 16, 2.0);
                overlay.fill_rect(
                    &mut draw_list.screen,
                    Rect::new(screen.x - 1.5, screen.y - 1.5, 3.0, 3.0),
                );
            }
        }
        overlay.color = ZONE_COLOR;
        for zone in &deixis.zones {
            draw_single_zone_wireframe(flycam, zone, chunk_size, &overlay, draw_list, viewport);
        }
    }
    overlay.color = AMBER_DIRTY;
    for target in &editor.selected {
        if let Some(screen) = flycam.project_world_point(target.position, viewport, chunk_size) {
            overlay.circle(&mut draw_list.screen, screen, 10.0, 24, 2.5);
        }
    }
    if let Some(zone) = &editor.zone {
        draw_single_zone_wireframe(flycam, zone, chunk_size, &overlay, draw_list, viewport);
    }
    overlay.color = [0.45, 0.78, 1.0, 0.95];
    if let Some(cursor) = hover_cursor {
        overlay.circle(&mut draw_list.screen, cursor, 8.0, 16, 2.0);
    }
    if let Some(drag) = deixis.active_zone_drag {
        let preview = drag.preview_zone(String::new(), deixis.zone_shape_cylinder, chunk_size);
        draw_single_zone_wireframe(flycam, &preview, chunk_size, &overlay, draw_list, viewport);
    }
}

fn draw_single_zone_wireframe(
    flycam: &DirectorFlycam,
    zone: &mycelium_protocol::SpatialZone,
    chunk_size: f32,
    zone_overlay: &Overlay,
    draw_list: &mut DrawList,
    viewport: Vec2,
) {
    let center = WorldPos3d::new(zone.center_chunk, zone.center_local);
    let h = zone.half_extents;
    if zone.cylinder {
        const SEGMENTS: usize = 16;
        let radius = h.x.max(h.z);
        let mut bot = [None; SEGMENTS];
        let mut top = [None; SEGMENTS];
        for (i, (b_slot, t_slot)) in bot.iter_mut().zip(top.iter_mut()).enumerate() {
            let angle = (i as f32) * core::f32::consts::TAU / (SEGMENTS as f32);
            let (s, c) = angle.sin_cos();
            let off_b = Vec3::new(c * radius, -h.y, s * radius);
            let off_t = Vec3::new(c * radius, h.y, s * radius);
            *b_slot = flycam.project_world_point(
                center.add_offset(off_b, chunk_size),
                viewport,
                chunk_size,
            );
            *t_slot = flycam.project_world_point(
                center.add_offset(off_t, chunk_size),
                viewport,
                chunk_size,
            );
        }
        for i in 0..SEGMENTS {
            let next = (i + 1) % SEGMENTS;
            if let (Some(a), Some(b)) = (bot[i], bot[next]) {
                zone_overlay.line(&mut draw_list.screen, a, b, 1.5);
            }
            if let (Some(a), Some(b)) = (top[i], top[next]) {
                zone_overlay.line(&mut draw_list.screen, a, b, 1.5);
            }
            if i % 4 == 0
                && let (Some(a), Some(b)) = (bot[i], top[i])
            {
                zone_overlay.line(&mut draw_list.screen, a, b, 1.5);
            }
        }
    } else {
        let corners = [
            Vec3::new(-h.x, -h.y, -h.z),
            Vec3::new(h.x, -h.y, -h.z),
            Vec3::new(h.x, -h.y, h.z),
            Vec3::new(-h.x, -h.y, h.z),
            Vec3::new(-h.x, h.y, -h.z),
            Vec3::new(h.x, h.y, -h.z),
            Vec3::new(h.x, h.y, h.z),
            Vec3::new(-h.x, h.y, h.z),
        ];
        let mut proj = [None; 8];
        for (i, &off) in corners.iter().enumerate() {
            proj[i] = flycam.project_world_point(
                center.add_offset(off, chunk_size),
                viewport,
                chunk_size,
            );
        }
        const EDGES: [(usize, usize); 12] = [
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 0),
            (4, 5),
            (5, 6),
            (6, 7),
            (7, 4),
            (0, 4),
            (1, 5),
            (2, 6),
            (3, 7),
        ];
        for (a, b) in EDGES {
            if let (Some(pa), Some(pb)) = (proj[a], proj[b]) {
                zone_overlay.line(&mut draw_list.screen, pa, pb, 1.5);
            }
        }
    }
}

/// The inbox always contains every entry, even if its label is off-screen
/// or overlaps a newer annotation. Drawing and hit-testing share rectangles.
pub(crate) fn draw_markers(
    frame: &mut UiFrame<'_>,
    flycam: &DirectorFlycam,
    editor: &mut AnnotationEditor,
    chunk_size: f32,
    viewport: Vec2,
    bottom: f32,
    controls: &mut Vec<Rect>,
) {
    let bounds = Rect::new(0.0, 0.0, viewport.x, viewport.y);
    let mut open = None;
    for annotation in editor.annotations.iter().rev() {
        let (label, color) = match annotation.kind {
            AnnotationKind::Note => ("Note", PIN_COLOR),
            AnnotationKind::Rule => ("Rule", [0.78, 0.66, 1.0, 1.0]),
            AnnotationKind::Instruction => match annotation.status {
                AnnotationStatus::Resolved => continue,
                AnnotationStatus::NeedsInput => ("Reply", AMBER_DIRTY),
                AnnotationStatus::Ready => ("Review", PIN_COLOR),
                AnnotationStatus::Working => ("Working", [0.45, 0.78, 1.0, 1.0]),
                AnnotationStatus::Queued => ("Queued", AMBER_DIRTY),
                AnnotationStatus::Saved => ("Saved", PIN_COLOR),
            },
        };
        let pins = annotation
            .pins
            .iter()
            .map(|p| WorldPos3d::new(p.chunk, p.local_pos));
        let zone = annotation
            .zone
            .as_ref()
            .map(|z| WorldPos3d::new(z.center_chunk, z.center_local));
        for position in pins.chain(zone) {
            let Some(screen) = flycam.project_world_point(position, viewport, chunk_size) else {
                continue;
            };
            let width = frame.measure_text(label, 12.0).x + 20.0;
            let badge = Rect::new(screen.x + 10.0, screen.y - 11.0, width, 22.0);
            if badge.min.y < 46.0
                || badge.max.y >= bottom - 4.0
                || badge.min.x < 4.0
                || badge.max.x > viewport.x - 4.0
                || controls
                    .iter()
                    .any(|other| other.intersection(&badge).is_some())
            {
                continue;
            }
            controls.push(badge);
            if frame.button(&annotation.id, badge, label, 12.0) {
                open = Some(annotation.id.clone());
            }
            frame.rect(Rect::new(badge.min.x, badge.min.y, 3.0, 22.0), color);
            frame.tooltip(badge, bounds, &annotation.text, 12.0);
        }
    }
    if let Some(id) = open {
        editor.open_annotation(&id);
    }
}

pub(crate) fn draw_review(frame: &mut UiFrame<'_>, viewport: Vec2, y: f32, tick: u64) -> bool {
    let panel = Rect::new(8.0, y, viewport.x - 16.0, (viewport.y - y - 8.0).max(1.0));
    frame.panel(panel);
    let label = format!("Reviewing saved clip   /   Tick {tick}");
    frame.label(
        Rect::new(18.0, y, (viewport.x - 180.0).max(1.0), panel.size().y),
        &label,
        &TextStyle::new(13.0, AMBER_DIRTY),
        HAlign::Left,
        VAlign::Center,
    );
    let close = Rect::new(
        panel.max.x - 152.0,
        y + (panel.size().y - 28.0) * 0.5,
        140.0,
        28.0,
    );
    frame.tooltip(
        close,
        Rect::new(0.0, 0.0, viewport.x, viewport.y),
        "Leave the recording (Esc)",
        12.0,
    );
    frame.button("dir_end_review", close, "Return to latest", 12.0)
}

pub(crate) fn draw_status_pill(frame: &mut UiFrame<'_>, viewport: Vec2, status: StatusBarFlags) {
    let mut parts = Vec::new();
    if status.paused {
        parts.push("PAUSED".to_string());
    }
    if status.rewound {
        parts.push("REWIND".to_string());
    }
    if status.input_locked {
        parts.push("INPUT LOCKED".to_string());
    }
    if status.compile_errors > 0 {
        parts.push(format!("{} COMPILE ERROR(S)", status.compile_errors));
    }
    let text = parts.join(" | ");
    let text_w = frame.measure_text(&text, 12.0).x;
    let w = (text_w + 24.0).clamp(96.0, (viewport.x - 16.0).max(96.0));
    let h = 24.0;
    let pill = Rect::new(
        (viewport.x - w) * 0.5,
        (viewport.y - h - 10.0).max(4.0),
        w,
        h,
    );
    let border = if status.compile_errors > 0 {
        ERROR_BORDER
    } else if status.rewound || status.input_locked {
        AMBER_DIRTY
    } else {
        [0.45, 0.76, 1.0, 0.85]
    };
    frame.rounded_rect(pill, 12.0, [0.10, 0.12, 0.15, 0.88], 1.0, border);
    let style = TextStyle::new(12.0, [0.94, 0.96, 0.98, 1.0]);
    frame.label(pill, &text, &style, HAlign::Center, VAlign::Center);
}

pub(crate) fn draw_agent_pip(
    frame: &mut UiFrame<'_>,
    pip_rect: Rect,
    tex: Option<Handle<Texture>>,
) {
    frame.panel(pip_rect);
    if let Some(handle) = tex {
        // The render bridge uploads this texture at the inset's logical size.
        frame.sprite(SpriteInstance::new(
            handle,
            pip_rect.min + pip_rect.size() * 0.5,
        ));
    }
    frame.border(pip_rect, 2.0, [0.45, 0.76, 1.0, 1.0]);
    let tag = Rect::new(pip_rect.min.x + 4.0, pip_rect.min.y + 4.0, 92.0, 18.0);
    frame.rounded_rect(tag, 3.0, [0.08, 0.10, 0.14, 0.85], 0.0, [0.0; 4]);
    let style = TextStyle::new(11.0, [0.91, 0.93, 0.96, 1.0]);
    frame.label(tag, "AgentView", &style, HAlign::Center, VAlign::Center);
}
