//! Director transport controls. The timeline edits only a read-only preview
//! cursor, leaving the recorded inputs and live simulation untouched.

use std::fmt::Write;

use glam::Vec2;
use mycelium_ecs::RewindRing;
use sgl_2d::canvas::draw::Rect;
use sgl_2d::canvas::text::{HAlign, TextStyle, VAlign};
use sgl_2d::ui::{IconButton, Slider, UiFrame, UiInput};

use crate::rewind_ui::RewindScrubber;

const WRAP_WIDTH: f32 = 628.0;
const CLIP_COLOR: [f32; 4] = [0.46, 0.87, 0.70, 1.0];
const ANNOTATION_COLOR: [f32; 4] = [1.0, 0.78, 0.36, 1.0];
const EVENT_COLOR: [f32; 4] = [0.62, 0.82, 1.0, 1.0];

/// Shared with viewport hit testing and drawers so tiny windows remain usable.
pub fn scrubber_y_for(viewport: Vec2) -> f32 {
    let height = if viewport.x < WRAP_WIDTH { 108.0 } else { 78.0 };
    (viewport.y - height).max(48.0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_timeline(
    frame: &mut UiFrame<'_>,
    rewind: &mut RewindScrubber,
    paused: &mut bool,
    input: &UiInput,
    viewport: Vec2,
    ring: &RewindRing,
    tick_hz: u32,
    markers: &[u64],
) {
    rewind.sync_range(ring);
    if rewind.is_rewound() {
        *paused = true;
    }
    let y = scrubber_y_for(viewport);
    let bounds = Rect::new(0.0, 0.0, viewport.x, viewport.y);
    let bar = Rect::new(
        8.0,
        y,
        (viewport.x - 16.0).max(1.0),
        (viewport.y - y - 8.0).max(1.0),
    );
    frame.panel(bar);
    let track = Rect::new(72.0, bar.max.y - 27.0, (viewport.x - 144.0).max(1.0), 20.0);
    draw_track(frame, rewind, input, track, paused, markers, bounds);
    draw_transport(frame, rewind, paused, bounds, y + 7.0, tick_hz, input.shift);
    draw_clip_buttons(frame, rewind, paused, bounds, y + 7.0);

    let hz = tick_hz.max(1) as f64;
    let style = TextStyle::new(12.0, [0.91, 0.93, 0.96, 1.0]);
    let span = (rewind.latest_tick - rewind.earliest_tick) as f64 / hz;
    rewind.label.clear();
    let _ = write!(rewind.label, "-{span:.1}s");
    frame.label(
        Rect::new(12.0, track.min.y, 56.0, 20.0),
        &rewind.label,
        &style,
        HAlign::Center,
        VAlign::Center,
    );
    let ago = (rewind.latest_tick - rewind.shown_tick()) as f64 / hz;
    rewind.label.clear();
    if rewind.is_rewound() {
        let _ = write!(rewind.label, "-{ago:.2}s");
    } else {
        rewind.label.push_str("Now");
    }
    let right = Rect::new(track.max.x + 4.0, track.min.y, 56.0, 20.0);
    if viewport.x < WRAP_WIDTH {
        frame.label(right, &rewind.label, &style, HAlign::Center, VAlign::Center);
    } else {
        let clock = Rect::new(300.0, y + 7.0, viewport.x - 568.0, 26.0);
        if clock.size().x >= 190.0
            && let Some((a, b)) = rewind.selected_range()
        {
            let _ = write!(rewind.label, "   /   Clip {:.2}s", (b - a) as f64 / hz);
        }
        frame.label(clock, &rewind.label, &style, HAlign::Center, VAlign::Center);
        frame.label(right, "Now", &style, HAlign::Center, VAlign::Center);
    }
}

fn draw_track(
    frame: &mut UiFrame<'_>,
    rewind: &mut RewindScrubber,
    input: &UiInput,
    track: Rect,
    paused: &mut bool,
    markers: &[u64],
    bounds: Rect,
) {
    let first = rewind.earliest_tick;
    let last = rewind.latest_tick;
    let span = (last - first) as f32;
    let start_drag = input.mouse_pressed && frame.hovered(&track);
    // Use relative values so large absolute tick numbers never lose precision.
    // SGL owns pointer capture and samples the final release, including outside
    // the track. A press on the current thumb still pauses and anchors a clip.
    let mut offset = (rewind.shown_tick() - first) as f32;
    let changed = frame.slider(
        Slider::new("director_history", track, 0.0, span)
            .step(1.0)
            .show_value(false)
            .disabled(span == 0.0),
        &mut offset,
    );
    if start_drag {
        frame.clear_focus();
    }
    if span == 0.0 {
        frame.tooltip(track, bounds, "No recorded history yet", 12.0);
        return;
    }
    if start_drag || changed {
        *paused = true;
        let tick = first + offset as u64;
        rewind.seek(tick);
        if rewind.selecting {
            let anchor = if start_drag {
                tick
            } else {
                rewind.selection.map_or(tick, |(a, _)| a)
            };
            rewind.selection = Some((anchor, tick));
        }
    }

    // Use the slider's thumb travel (8px thumb on a 20px track).
    let x = |tick: u64| track.min.x + 4.0 + (tick - first) as f32 / span * (track.size().x - 8.0);
    for clip in &rewind.clips {
        frame.rect(
            Rect::new(
                x(clip.start_tick),
                track.max.y + 1.0,
                (x(clip.end_tick) - x(clip.start_tick)).max(1.0),
                2.0,
            ),
            CLIP_COLOR,
        );
    }
    if let Some((a, b)) = rewind.selected_range() {
        frame.border(
            Rect::new(x(a), track.min.y, x(b) - x(a), track.size().y),
            2.0,
            CLIP_COLOR,
        );
    }
    let mut last_x = f32::NEG_INFINITY;
    for &tick in &rewind.events {
        let marker_x = x(tick);
        if marker_x - last_x >= 3.0 {
            frame.rect(
                Rect::new(marker_x - 1.0, track.min.y, 2.0, 6.0),
                EVENT_COLOR,
            );
            last_x = marker_x;
        }
    }
    for &tick in markers {
        if (first..=last).contains(&tick) {
            frame.rect(
                Rect::new(x(tick) - 2.0, track.max.y - 8.0, 4.0, 8.0),
                ANNOTATION_COLOR,
            );
        }
    }
    let tip = if rewind.selecting {
        "Drag to select a clip"
    } else {
        "Drag to inspect history. Blue marks events, gold marks notes."
    };
    frame.tooltip(track, bounds, tip, 12.0);
}

fn draw_transport(
    frame: &mut UiFrame<'_>,
    rewind: &mut RewindScrubber,
    paused: &mut bool,
    bounds: Rect,
    y: f32,
    tick_hz: u32,
    shift: bool,
) {
    let mut controls = Controls {
        frame,
        bounds,
        x: 16.0,
        y,
    };
    if controls.button(
        "timeline_back",
        "Back",
        "One tick back (Left). Hold Shift for one second.",
        48.0,
        rewind.shown_tick() == rewind.earliest_tick,
        false,
    ) {
        rewind.step(false, shift, tick_hz);
        *paused = true;
    }
    let (play, hint) = match (rewind.is_rewound(), rewind.playing || !*paused) {
        (true, true) => ("Pause", "Pause replay (Space)"),
        (true, false) => ("Replay", "Replay to the present, then pause (Space)"),
        (false, true) => ("Pause", "Pause simulation (Space)"),
        (false, false) => ("Play", "Play simulation (Space)"),
    };
    if controls.button("timeline_play", play, hint, 64.0, false, false) {
        rewind.toggle_play(paused);
    }
    if controls.button(
        "timeline_next",
        "Next",
        "One tick forward (Right). Hold Shift for one second.",
        48.0,
        !rewind.is_rewound(),
        false,
    ) {
        rewind.step(true, shift, tick_hz);
        *paused = true;
    }
    if controls.button(
        "timeline_latest",
        "Latest",
        "Return to the present and stay paused",
        60.0,
        !rewind.is_rewound() && rewind.selection.is_none(),
        false,
    ) {
        rewind.latest();
        *paused = true;
    }
    let (label, next) = match rewind.rate {
        0.25 => ("0.25x", 0.5),
        0.5 => ("0.5x", 1.0),
        1.0 => ("1x", 2.0),
        _ => ("2x", 0.25),
    };
    if controls.button(
        "timeline_rate",
        label,
        "Change recorded playback speed",
        48.0,
        false,
        false,
    ) {
        rewind.rate = next;
    }
}

fn draw_clip_buttons(
    frame: &mut UiFrame<'_>,
    rewind: &mut RewindScrubber,
    paused: &mut bool,
    bounds: Rect,
    y: f32,
) {
    let (x, y) = if bounds.max.x < WRAP_WIDTH {
        (16.0, y + 30.0)
    } else {
        (bounds.max.x - 268.0, y)
    };
    let mut controls = Controls {
        frame,
        bounds,
        x,
        y,
    };
    if controls.button(
        "timeline_select",
        if rewind.selecting {
            "Cancel"
        } else {
            "Select clip"
        },
        "Drag on the timeline to choose a range",
        82.0,
        rewind.latest_tick == rewind.earliest_tick,
        rewind.selecting,
    ) {
        rewind.selecting = !rewind.selecting;
        rewind.selection = None;
        rewind.playing = false;
        *paused = true;
    }
    let saved = rewind.active_clip().is_some();
    let empty = rewind.selected_range().is_none();
    let hint = rewind
        .active_clip()
        .map_or("Bookmark the selected range", |clip| &clip.name);
    if controls.button(
        "timeline_save",
        if saved { "Saved" } else { "Save clip" },
        hint,
        76.0,
        saved || empty,
        false,
    ) {
        rewind.save_selection(false);
    }
    if controls.button(
        "timeline_annotate",
        "Annotate",
        "Attach an instruction or note to the selected clip",
        86.0,
        empty,
        false,
    ) {
        rewind.save_selection(true);
        rewind.playing = false;
        *paused = true;
    }
}

struct Controls<'a, 'b> {
    frame: &'a mut UiFrame<'b>,
    bounds: Rect,
    x: f32,
    y: f32,
}

impl Controls<'_, '_> {
    fn button(
        &mut self,
        id: &str,
        text: &str,
        tip: &str,
        width: f32,
        disabled: bool,
        selected: bool,
    ) -> bool {
        let rect = Rect::new(self.x, self.y, width, 26.0);
        self.x += width + 4.0;
        let fired = self
            .frame
            .icon_button(id, rect, text, 12.0, IconButton { disabled, selected });
        // Pointer actions must not consume Space, arrow keys or WASD on the next frame.
        if self.frame.is_focused(id) && self.frame.hovered(&rect) {
            self.frame.clear_focus();
        }
        self.frame.tooltip_for(id, rect, self.bounds, tip, 12.0);
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mycelium_api::SimRole;
    use mycelium_ecs::World;
    use sgl_2d::assets::Assets;
    use sgl_2d::canvas::draw::DrawList;
    use sgl_2d::canvas::text::TextRenderer;
    use sgl_2d::ui::Ui;

    #[test]
    fn quick_seek_and_release_outside_track_use_final_pointer_position() {
        let mut world = World::new(1, 30, SimRole::Standalone);
        let mut ring = RewindRing::new();
        for _ in 0..120 {
            ring.step_and_record(&mut world);
        }
        let mut ui = Ui::new(&mut Assets::new());
        let mut text = TextRenderer::new(include_bytes!(
            "../../mycelium-render/assets/IBMPlexSans-Regular.ttf"
        ))
        .unwrap();
        let mut draw = DrawList::new();
        let mut rewind = RewindScrubber::default();
        let mut paused = false;
        let mut gesture = |input: UiInput| {
            let mut frame = ui.begin(&mut text, &mut draw, &input);
            draw_timeline(
                &mut frame,
                &mut rewind,
                &mut paused,
                &input,
                Vec2::new(640.0, 360.0),
                &ring,
                world.tick_hz(),
                &[],
            );
            frame.end();
            (rewind.scrubbed_tick, paused)
        };
        // A rapid click can deliver both edges before the first rendered frame.
        let middle = Vec2::new(320.0, 335.0);
        assert_eq!(
            gesture(UiInput {
                mouse_pos: middle,
                mouse_pressed: true,
                mouse_released: true,
                ..Default::default()
            }),
            (Some(60), true)
        );
        gesture(UiInput {
            mouse_pos: middle,
            mouse_pressed: true,
            mouse_down: true,
            ..Default::default()
        });
        assert_eq!(
            gesture(UiInput {
                mouse_pos: Vec2::new(20.0, 80.0),
                mouse_down: true,
                ..Default::default()
            }),
            (Some(0), true)
        );
        assert_eq!(
            gesture(UiInput {
                mouse_pos: Vec2::new(620.0, 80.0),
                mouse_released: true,
                ..Default::default()
            }),
            (None, true)
        );
    }

    #[test]
    fn recorded_playback_keeps_fractional_ticks_and_stops_at_present() {
        let mut world = World::new(1, 32, SimRole::Standalone);
        let mut ring = RewindRing::new();
        for _ in 0..64 {
            ring.step_and_record(&mut world);
        }
        let mut rewind = RewindScrubber::default();
        rewind.sync_range(&ring);
        let mut paused = true;
        rewind.step(false, true, world.tick_hz());
        rewind.rate = 0.25;
        rewind.toggle_play(&mut paused);
        for _ in 0..32 {
            rewind.advance(1.0 / 64.0, world.tick_hz());
        }
        assert_eq!(rewind.scrubbed_tick, Some(36));
        rewind.advance(5.0, world.tick_hz());
        assert!(paused && !rewind.playing && !rewind.is_rewound());
        // No time debt should survive starting a new replay.
        rewind.step(false, false, world.tick_hz());
        rewind.toggle_play(&mut paused);
        rewind.advance(1.0 / 32.0, world.tick_hz());
        assert_eq!(rewind.scrubbed_tick, Some(63));

        // Viewing a saved interval must not play unrelated later events.
        let clip = rewind.bookmark_clip(20, 30, None);
        rewind.play_clip(&clip);
        rewind.advance(5.0, world.tick_hz());
        assert_eq!(rewind.shown_tick(), 30);
        assert!(!rewind.playing && paused);
    }
}
