//! HUD panel, overlay, rewind scrubber, status pill, and `AgentView` PiP drawing helpers.

use glam::{Vec2, Vec3};
use mycelium_api::WorldPos3d;
use mycelium_ecs::{RewindRing, World};
use sgl_2d::assets::{Handle, Texture};
use sgl_2d::canvas::camera::WorldUnits;
use sgl_2d::canvas::draw::{DrawList, Rect, SpriteInstance};
use sgl_2d::canvas::overlay::Overlay;
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::{UiFrame, UiInput, UiKey};

use crate::deixis::DeixisState;
use crate::flycam::DirectorFlycam;
use crate::hud::StatusBarFlags;
use crate::rewind_ui::RewindScrubber;
use crate::tuner::TunerDrawer;

const AMBER_DIRTY: [f32; 4] = [0.98, 0.72, 0.16, 1.0];
const ERROR_BORDER: [f32; 4] = [0.95, 0.30, 0.25, 1.0];
const PIN_COLOR: [f32; 4] = [0.30, 0.85, 1.0, 0.95];
const ZONE_COLOR: [f32; 4] = [0.35, 0.95, 0.55, 0.80];

pub(crate) fn scrubber_y_for(viewport: Vec2) -> f32 {
    (viewport.y - 54.0).max(56.0)
}

pub(crate) fn draw_spatial_overlays(
    flycam: &DirectorFlycam,
    deixis: &DeixisState,
    chunk_size: f32,
    draw_list: &mut DrawList,
    white_tex: Handle<Texture>,
    viewport: Vec2,
    hover_cursor: Option<Vec2>,
) {
    let pin_overlay = Overlay {
        white: white_tex,
        color: PIN_COLOR,
        z: -10.0,
        clip: None,
        units: WorldUnits::default(),
    };
    for pin in &deixis.pins {
        let pos = WorldPos3d::new(pin.chunk, pin.local_pos);
        if let Some(screen) = flycam.project_world_point(pos, viewport, chunk_size) {
            pin_overlay.circle(&mut draw_list.screen, screen, 8.0, 16, 2.0);
            pin_overlay.fill_rect(
                &mut draw_list.screen,
                Rect::new(screen.x - 2.0, screen.y - 2.0, 4.0, 4.0),
            );
        }
    }
    if let Some(cursor) = hover_cursor {
        pin_overlay.circle(&mut draw_list.screen, cursor, 8.0, 16, 2.0);
    }

    let zone_overlay = Overlay {
        white: white_tex,
        color: ZONE_COLOR,
        z: -11.0,
        clip: None,
        units: WorldUnits::default(),
    };
    for zone in &deixis.zones {
        draw_single_zone_wireframe(flycam, zone, chunk_size, &zone_overlay, draw_list, viewport);
    }
    if let Some(drag) = deixis.active_zone_drag {
        let preview_overlay = Overlay {
            white: white_tex,
            color: [0.45, 0.98, 0.72, 0.95],
            z: -11.0,
            clip: None,
            units: WorldUnits::default(),
        };
        let preview = drag.preview_zone(
            "@zone_preview".to_string(),
            deixis.zone_shape_cylinder,
            chunk_size,
        );
        draw_single_zone_wireframe(
            flycam,
            &preview,
            chunk_size,
            &preview_overlay,
            draw_list,
            viewport,
        );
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
            *b_slot =
                flycam.project_world_point(center.add_offset(off_b, chunk_size), viewport, chunk_size);
            *t_slot =
                flycam.project_world_point(center.add_offset(off_t, chunk_size), viewport, chunk_size);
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

pub(crate) fn draw_pin_labels(
    frame: &mut UiFrame<'_>,
    flycam: &DirectorFlycam,
    deixis: &mut DeixisState,
    chunk_size: f32,
    ui_input: &UiInput,
    viewport: Vec2,
    pin_controls: &mut Vec<Rect>,
) {
    pin_controls.clear();
    let style = TextStyle::new(12.0, [0.91, 0.93, 0.96, 1.0]);
    let mut pending_delete: Option<String> = None;
    for i in 0..deixis.pins.len() {
        let (name, chunk, local_pos, pin_entity) = {
            let pin = &deixis.pins[i];
            (pin.name.clone(), pin.chunk, pin.local_pos, pin.entity)
        };
        let pos = WorldPos3d::new(chunk, local_pos);
        let Some(screen) = flycam.project_world_point(pos, viewport, chunk_size) else {
            continue;
        };
        let badge = Rect::new(screen.x + 10.0, screen.y - 10.0, 96.0, 20.0);
        pin_controls.push(badge);
        if deixis.renaming_pin.as_deref() == Some(name.as_str()) {
            let mut draft = std::mem::take(&mut deixis.rename_draft);
            frame.line_edit("pin_rename", badge, &mut draft, 48, 12.0);
            deixis.rename_draft = draft;
            if ui_input.keys.contains(&UiKey::Enter) {
                let target = deixis.rename_draft.clone();
                if deixis.rename_pin(&name, &target).is_ok() {
                    deixis.renaming_pin = None;
                }
            } else if ui_input.keys.contains(&UiKey::Escape) {
                deixis.renaming_pin = None;
            }
        } else {
            let btn_id = format!("pin_badge_{i}");
            frame.rounded_rect(badge, 4.0, [0.10, 0.12, 0.15, 0.88], 1.0, PIN_COLOR);
            if frame.button(&btn_id, badge, &name, 12.0) {
                deixis.selected_pin = Some(name.clone());
                deixis.selected_entity = pin_entity.and_then(mycelium_schema::EntityId::from_raw);
                deixis.begin_rename_pin(&name);
            }
            let del_rect = Rect::new(badge.max.x + 2.0, screen.y - 10.0, 20.0, 20.0);
            pin_controls.push(del_rect);
            let del_id = format!("pin_del_{i}");
            if frame.button(&del_id, del_rect, "x", 11.0) {
                pending_delete = Some(name.clone());
            }
        }
    }
    if let Some(del_name) = pending_delete {
        deixis.remove_pin(&del_name);
    }

    // Zone labels & quick height/radius adjustment handles (`DIR-4`).
    for i in 0..deixis.zones.len() {
        let (zname, zchunk, zlocal, zh, zcyl) = {
            let z = &deixis.zones[i];
            (
                z.name.clone(),
                z.center_chunk,
                z.center_local,
                z.half_extents,
                z.cylinder,
            )
        };
        let top_pos = WorldPos3d::new(zchunk, zlocal).add_offset(Vec3::Y * zh.y, chunk_size);
        let Some(top_screen) = flycam.project_world_point(top_pos, viewport, chunk_size) else {
            continue;
        };
        let zbadge = Rect::new(top_screen.x - 52.0, top_screen.y - 24.0, 104.0, 18.0);
        let shape_tag = if zcyl { "cyl" } else { "box" };
        let ztxt = format!("{zname} ({shape_tag})");
        frame.rounded_rect(zbadge, 4.0, [0.08, 0.14, 0.10, 0.88], 1.0, ZONE_COLOR);
        frame.label(zbadge, &ztxt, &style, HAlign::Center, VAlign::Center);

        let h_plus = Rect::new(zbadge.max.x + 2.0, zbadge.min.y, 24.0, 18.0);
        let r_plus = Rect::new(h_plus.max.x + 2.0, zbadge.min.y, 24.0, 18.0);
        let step = if ui_input.shift { -0.5 } else { 0.5 };
        if frame.button(&format!("zone_h_{i}"), h_plus, "H+", 10.0) {
            deixis.adjust_zone_extents(&zname, 0.0, step);
        }
        if frame.button(&format!("zone_r_{i}"), r_plus, "R+", 10.0) {
            deixis.adjust_zone_extents(&zname, step, 0.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_toolbar(
    frame: &mut UiFrame<'_>,
    flycam: &DirectorFlycam,
    deixis: &mut DeixisState,
    tuner: &mut TunerDrawer,
    paused: &mut bool,
    show_agent_pip: &mut bool,
    viewport: Vec2,
    status: StatusBarFlags,
) {
    let bar = Rect::new(8.0, 8.0, (viewport.x - 16.0).max(240.0), 32.0);
    frame.panel(bar);
    let style = TextStyle::new(13.0, [0.91, 0.93, 0.96, 1.0]);

    let mut x = bar.min.x + 8.0;
    let y = bar.min.y + 4.0;
    let h = 24.0;

    frame.rounded_rect(
        Rect::new(x, y, 86.0, h),
        4.0,
        [0.18, 0.30, 0.45, 1.0],
        1.0,
        [0.45, 0.76, 1.0, 1.0],
    );
    frame.label(
        Rect::new(x, y, 86.0, h),
        "DIRECTOR",
        &style,
        HAlign::Center,
        VAlign::Center,
    );
    x += 94.0;

    let speed_txt = format!("{:.1} m/s", flycam.base_speed);
    frame.label(
        Rect::new(x, y, 78.0, h),
        &speed_txt,
        &style,
        HAlign::Left,
        VAlign::Center,
    );
    x += 82.0;

    let pause_label = if *paused || status.paused {
        "Resume"
    } else {
        "Pause"
    };
    if frame.toggle_button(
        "dir_pause",
        Rect::new(x, y, 68.0, h),
        pause_label,
        13.0,
        *paused || status.paused,
    ) {
        *paused = !*paused;
    }
    x += 74.0;

    let pins_label = format!("Clear Pins ({})", deixis.pins.len());
    if frame.button(
        "dir_clear_pins",
        Rect::new(x, y, 108.0, h),
        &pins_label,
        12.0,
    ) {
        deixis.clear_pins();
    }
    x += 114.0;

    let zones_label = format!("Clear Zones ({})", deixis.zones.len());
    if frame.button(
        "dir_clear_zones",
        Rect::new(x, y, 114.0, h),
        &zones_label,
        12.0,
    ) {
        deixis.clear_zones();
    }
    x += 120.0;

    let shape_label = if deixis.zone_shape_cylinder {
        "Zone: Cyl"
    } else {
        "Zone: Box"
    };
    if frame.toggle_button(
        "dir_zone_shape",
        Rect::new(x, y, 82.0, h),
        shape_label,
        12.0,
        deixis.zone_shape_cylinder,
    ) {
        deixis.zone_shape_cylinder = !deixis.zone_shape_cylinder;
    }
    x += 88.0;

    if frame.toggle_button(
        "dir_tuners",
        Rect::new(x, y, 92.0, h),
        "Tuners [F2]",
        12.0,
        tuner.open,
    ) {
        tuner.open = !tuner.open;
    }
    x += 98.0;

    if frame.toggle_button(
        "dir_pip",
        Rect::new(x, y, 88.0, h),
        "Agent PiP",
        12.0,
        *show_agent_pip,
    ) {
        *show_agent_pip = !*show_agent_pip;
    }

    if status.compile_errors > 0 {
        let err_rect = Rect::new((bar.max.x - 130.0).max(x + 94.0), y, 122.0, h);
        frame.rounded_rect(err_rect, 4.0, [0.35, 0.10, 0.10, 1.0], 1.0, ERROR_BORDER);
        let err_txt = format!("{} err", status.compile_errors);
        frame.label(err_rect, &err_txt, &style, HAlign::Center, VAlign::Center);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_rewind_scrubber<F>(
    frame: &mut UiFrame<'_>,
    rewind: &mut RewindScrubber,
    scrubber_dragging: &mut bool,
    paused: &mut bool,
    ui_input: &UiInput,
    viewport: Vec2,
    y: f32,
    world: &mut World,
    ring: &RewindRing,
    step_world: &mut F,
) -> bool
where
    F: FnMut(&mut World),
{
    rewind.sync_range(ring);
    let bar = Rect::new(8.0, y, (viewport.x - 16.0).max(240.0), 44.0);
    frame.panel(bar);

    let earliest = rewind.earliest_tick;
    let latest = rewind.latest_tick.max(earliest);
    let shown_tick = rewind.scrubbed_tick.unwrap_or(latest);

    let btn_y = bar.min.y + 10.0;
    let btn_h = 24.0;
    let left_w = 180.0;
    let right_w = 216.0;

    let tick_lbl = format!("T:{shown_tick} [{earliest}..{latest}]");
    let style = TextStyle::new(12.0, [0.91, 0.93, 0.96, 1.0]);
    frame.label(
        Rect::new(bar.min.x + 8.0, btn_y, left_w, btn_h),
        &tick_lbl,
        &style,
        HAlign::Left,
        VAlign::Center,
    );

    let track_x = bar.min.x + left_w + 14.0;
    let track_w = (bar.size().x - left_w - right_w - 28.0).max(60.0);
    let track = Rect::new(track_x, bar.min.y + 14.0, track_w, 16.0);
    frame.rounded_rect(
        track,
        4.0,
        [0.07, 0.09, 0.12, 1.0],
        1.0,
        [0.25, 0.30, 0.36, 1.0],
    );

    let span = latest.saturating_sub(earliest);
    let ratio = if span == 0 {
        1.0
    } else {
        ((shown_tick.saturating_sub(earliest)) as f32 / span as f32).clamp(0.0, 1.0)
    };
    let thumb_x = track.min.x + ratio * (track.size().x - 10.0).max(0.0);
    let thumb = Rect::new(thumb_x, track.min.y - 2.0, 10.0, 20.0);
    let thumb_color = if rewind.is_rewound() {
        AMBER_DIRTY
    } else {
        [0.45, 0.76, 1.0, 1.0]
    };
    frame.rect(thumb, thumb_color);

    let mut world_reconstructed = false;
    if ui_input.mouse_pressed && frame.hovered(&track) {
        *scrubber_dragging = true;
    }
    if !ui_input.mouse_down {
        *scrubber_dragging = false;
    }
    if *scrubber_dragging && span > 0 {
        // Auto-pause while scrubbing so the live simulation loop never overwrites future history
        // in `ring` from the inspected historical tick.
        *paused = true;
        let norm = ((ui_input.mouse_pos.x - track.min.x) / track.size().x.max(1.0)).clamp(0.0, 1.0);
        let target = earliest + (norm * span as f32).round() as u64;
        if rewind.scrubbed_tick != Some(target)
            && rewind
                .scrub_to_with(target, world, ring, |w| step_world(w))
                .is_ok()
        {
            world_reconstructed = true;
        }
    }

    let mut rx = track.max.x + 10.0;
    if frame.button("rw_in", Rect::new(rx, btn_y, 34.0, btn_h), "In", 12.0) {
        rewind.set_mark_in(shown_tick);
    }
    rx += 38.0;
    if frame.button("rw_out", Rect::new(rx, btn_y, 40.0, btn_h), "Out", 12.0) {
        rewind.set_mark_out(shown_tick);
    }
    rx += 44.0;
    if frame.button(
        "rw_clip",
        Rect::new(rx, btn_y, 64.0, btn_h),
        "Bookmark",
        12.0,
    ) {
        let _ = rewind.bookmark_marked_clip(None);
    }
    rx += 68.0;
    if frame.button("rw_live", Rect::new(rx, btn_y, 50.0, btn_h), "Live", 12.0)
        && rewind
            .resume_live_with(world, ring, |w| step_world(w))
            .is_ok()
    {
        world_reconstructed = true;
    }
    world_reconstructed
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
