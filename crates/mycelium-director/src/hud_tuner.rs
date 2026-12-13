//! `F2` `#[tune]` live-scrub drawer UI panel (`DIR-6`, `AGT-4`).

use std::path::Path;

use glam::Vec2;
use mycelium_ecs::World;
use mycelium_schema::{EntityId, FieldKind};
use serde_json::{Value as Json, json};
use sgl_2d::canvas::draw::Rect;
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::{NumberField, Ui, UiFrame};

use crate::tuner::{TuneableFieldItem, TunerDrawer};

const AMBER_DIRTY: [f32; 4] = [0.98, 0.72, 0.16, 1.0];

pub(crate) fn draw_tuner_drawer(
    frame: &mut UiFrame<'_>,
    tuner: &mut TunerDrawer,
    selected_entity: Option<EntityId>,
    project_root: Option<&Path>,
    viewport: Vec2,
    bottom_limit: f32,
    world: &mut World,
) -> Rect {
    let w = 300.0_f32.min((viewport.x - 16.0).max(160.0));
    let top = 48.0;
    let h = (bottom_limit - top - 8.0).max(120.0);
    let drawer = Rect::new((viewport.x - w - 8.0).max(8.0), top, w, h);
    frame.panel(drawer);
    frame.border(drawer, 1.0, [0.24, 0.29, 0.36, 1.0]);

    let title_style = TextStyle::new(13.0, [0.95, 0.96, 0.98, 1.0]);
    frame.label(
        Rect::new(drawer.min.x + 8.0, drawer.min.y + 4.0, w - 16.0, 22.0),
        "Live tuning",
        &title_style,
        HAlign::Left,
        VAlign::Center,
    );

    let bounds = Rect::new(0.0, 0.0, viewport.x, viewport.y);
    let close = Rect::new(drawer.max.x - 64.0, drawer.min.y + 4.0, 56.0, 22.0);
    if frame.button("tuner_close", close, "Close", 12.0) {
        tuner.open = false;
    }
    frame.tooltip(close, bounds, "Close live tuning (F2)", 12.0);
    let fields = tuner.collect_fields(world, selected_entity);
    let mut content_h = 0.0_f32;
    for item in &fields {
        content_h += row_height_for(item.kind) + 4.0;
    }
    let scroll_rect = Rect::new(
        drawer.min.x + 6.0,
        drawer.min.y + 30.0,
        w - 12.0,
        (h - 68.0).max(32.0),
    );

    let mut scroll_off = tuner.scroll_offset;
    frame.scroll_area_begin("tuner_scroll", scroll_rect, content_h, &mut scroll_off);
    let mut cur_y = scroll_rect.min.y - scroll_off;
    for item in &fields {
        let row_h = row_height_for(item.kind);
        let row_rect = Rect::new(
            scroll_rect.min.x + 2.0,
            cur_y,
            scroll_rect.size().x - Ui::SCROLLBAR_WIDTH - 6.0,
            row_h,
        );
        draw_tuner_row(frame, tuner, row_rect, item, world);
        cur_y += row_h + 4.0;
    }
    frame.scroll_area_end(&mut scroll_off);
    tuner.scroll_offset = scroll_off;

    let foot_y = drawer.max.y - 32.0;
    let half_w = (w - 22.0) * 0.5;
    if frame.button(
        "tuner_commit",
        Rect::new(drawer.min.x + 8.0, foot_y, half_w, 24.0),
        "Commit to Source",
        12.0,
    ) && let Some(root) = project_root
        && let Err(err) = tuner.commit_to_source(root)
    {
        tuner.last_error = Some(err);
    }
    if frame.button(
        "tuner_revert",
        Rect::new(drawer.min.x + 14.0 + half_w, foot_y, half_w, 24.0),
        "Revert",
        12.0,
    ) && let Err(err) = tuner.revert_all(world)
    {
        tuner.last_error = Some(err);
    }
    frame.tooltip(
        Rect::new(drawer.min.x + 8.0, foot_y, half_w, 24.0),
        bounds,
        "Write the changed values to the project files",
        12.0,
    );
    frame.tooltip(
        Rect::new(drawer.min.x + 14.0 + half_w, foot_y, half_w, 24.0),
        bounds,
        "Undo unsaved tuning changes",
        12.0,
    );
    drawer
}

fn vector_channels(kind: FieldKind) -> Option<usize> {
    match kind {
        FieldKind::Vec2 => Some(2),
        FieldKind::Vec3 => Some(3),
        FieldKind::Vec4 => Some(4),
        FieldKind::Array {
            elem: &FieldKind::F32,
            len: n @ (2..=4),
            ..
        } => Some(n),
        _ => None,
    }
}

fn row_height_for(kind: FieldKind) -> f32 {
    if vector_channels(kind).is_some() {
        50.0
    } else {
        28.0
    }
}

fn draw_tuner_row(
    frame: &mut UiFrame<'_>,
    tuner: &mut TunerDrawer,
    row: Rect,
    item: &TuneableFieldItem,
    world: &mut World,
) {
    if item.dirty {
        frame.rounded_rect(
            Rect::new(row.min.x, row.min.y + 8.0, 8.0, 8.0),
            4.0,
            AMBER_DIRTY,
            0.0,
            AMBER_DIRTY,
        );
    }
    let label_x = row.min.x + 12.0;
    let style = TextStyle::new(11.5, [0.90, 0.92, 0.95, 1.0]);
    let label_txt = format!("{}.{}", item.target, item.field);

    if let Some(channels) = vector_channels(item.kind) {
        // Header row with label + live RGB/RGBA color swatch preview (`DIR-6`).
        let mut comps = [0.0_f32; 4];
        if let Some(arr) = item.value.as_array() {
            for (i, v) in arr.iter().take(4).enumerate() {
                comps[i] = v.as_f64().unwrap_or(0.0) as f32;
            }
        }
        frame.label(
            Rect::new(label_x, row.min.y, (row.size().x - 42.0).max(80.0), 20.0),
            &label_txt,
            &style,
            HAlign::Left,
            VAlign::Center,
        );
        if channels >= 3 {
            let swatch = Rect::new(row.max.x - 26.0, row.min.y + 2.0, 22.0, 16.0);
            let alpha = if channels == 4 {
                comps[3].clamp(0.15, 1.0)
            } else {
                1.0
            };
            let preview_color = [
                comps[0].clamp(0.0, 1.0),
                comps[1].clamp(0.0, 1.0),
                comps[2].clamp(0.0, 1.0),
                alpha,
            ];
            frame.rounded_rect(swatch, 3.0, preview_color, 1.0, [0.35, 0.40, 0.48, 1.0]);
        }

        let sub_y = row.min.y + 22.0;
        let sub_h = 24.0;
        let avail_w = (row.max.x - label_x).max(80.0);
        let gap = 4.0;
        let cell_w = ((avail_w - gap * ((channels - 1) as f32)) / (channels as f32)).max(32.0);
        let opts = if let Some(r) = item.tune {
            let span = (r.max - r.min).abs().max(1e-3);
            NumberField::default()
                .range(r.min as f32, r.max as f32)
                .step(r.step.max(1e-4) as f32)
                .speed((span / 180.0) as f32)
        } else {
            NumberField::default().step(0.01).speed(0.01)
        };
        let mut changed = false;
        for (c, comp) in comps.iter_mut().enumerate().take(channels) {
            let cell_rect = Rect::new(label_x + (c as f32) * (cell_w + gap), sub_y, cell_w, sub_h);
            let sub_id = format!("tune.{}.{}.{c}", item.target, item.field);
            if frame.number_field(&sub_id, cell_rect, comp, opts, 11.0) {
                changed = true;
            }
        }
        if changed {
            let new_arr: Vec<Json> = comps[..channels]
                .iter()
                .map(|&v| json!(f64::from(v)))
                .collect();
            let _ = tuner.scrub_field(
                world,
                &item.target,
                item.entity,
                &item.field,
                Json::Array(new_arr),
            );
        }
        return;
    }

    let label_w = (row.size().x * 0.45).max(60.0);
    let ctrl_rect = Rect::new(
        label_x + label_w + 4.0,
        row.min.y + 2.0,
        (row.max.x - (label_x + label_w + 4.0)).max(60.0),
        row.size().y - 4.0,
    );
    frame.label(
        Rect::new(label_x, row.min.y, label_w, row.size().y),
        &label_txt,
        &style,
        HAlign::Left,
        VAlign::Center,
    );

    let widget_name = format!("tune.{}.{}", item.target, item.field);
    match item.kind {
        FieldKind::Bool => {
            let mut checked = item.value.as_bool().unwrap_or(false);
            if frame.checkbox(&widget_name, ctrl_rect, "", 12.0, &mut checked) {
                let _ = tuner.scrub_field(
                    world,
                    &item.target,
                    item.entity,
                    &item.field,
                    Json::Bool(checked),
                );
            }
        }
        FieldKind::F32
        | FieldKind::F64
        | FieldKind::I8
        | FieldKind::I16
        | FieldKind::I32
        | FieldKind::I64
        | FieldKind::U8
        | FieldKind::U16
        | FieldKind::U32
        | FieldKind::U64 => {
            let mut val = item.value.as_f64().unwrap_or(0.0) as f32;
            let opts = if let Some(r) = item.tune {
                let span = (r.max - r.min).abs().max(1e-3);
                NumberField::default()
                    .range(r.min as f32, r.max as f32)
                    .step(r.step.max(1e-4) as f32)
                    .speed((span / 180.0) as f32)
            } else {
                NumberField::default()
            };
            if frame.number_field(&widget_name, ctrl_rect, &mut val, opts, 12.0) {
                let new_json = match item.kind {
                    FieldKind::F32 | FieldKind::F64 => json!(f64::from(val)),
                    FieldKind::I8 | FieldKind::I16 | FieldKind::I32 | FieldKind::I64 => {
                        json!(val.round() as i64)
                    }
                    _ => json!(val.max(0.0).round() as u64),
                };
                let _ = tuner.scrub_field(world, &item.target, item.entity, &item.field, new_json);
            }
        }
        _ => {}
    }
}
