//! Read-only timeline cursor and clip bookmarks (`DIR-5`).

use std::collections::VecDeque;

use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::RewindClipBookmark;

/// The timeline owns a cursor into recorded history. It never owns, restores,
/// or steps the game. Only the preview renderer reconstructs the selected tick.
#[derive(Clone, Debug)]
pub struct RewindScrubber {
    pub earliest_tick: u64,
    pub latest_tick: u64,
    /// `None` displays the actual present. Historical ticks are strictly earlier.
    pub scrubbed_tick: Option<u64>,
    pub playing: bool,
    pub clips: Vec<RewindClipBookmark>,
    pub(crate) rate: f64,
    pub(crate) selecting: bool,
    pub(crate) selection: Option<(u64, u64)>,
    pub(crate) events: VecDeque<u64>,
    pub(crate) label: String,
    trace_cursor: u64,
    fraction: f64,
    clip_end: Option<u64>,
    next_clip_index: u64,
    annotate: Option<RewindClipBookmark>,
}

impl Default for RewindScrubber {
    fn default() -> Self {
        Self {
            earliest_tick: 0,
            latest_tick: 0,
            scrubbed_tick: None,
            playing: false,
            clips: Vec::new(),
            rate: 1.0,
            selecting: false,
            selection: None,
            events: VecDeque::new(),
            label: String::new(),
            trace_cursor: 0,
            fraction: 0.0,
            clip_end: None,
            next_clip_index: 1,
            annotate: None,
        }
    }
}

impl RewindScrubber {
    /// Retire expired bookmarks as the ring advances or is invalidated by reload.
    pub fn sync_range(&mut self, ring: &RewindRing) {
        self.earliest_tick = ring.earliest_tick().unwrap_or(0);
        self.latest_tick = ring.latest_tick().unwrap_or(self.earliest_tick);
        let ticks = self.earliest_tick..=self.latest_tick;
        self.clips
            .retain(|c| ticks.contains(&c.start_tick) && ticks.contains(&c.end_tick));
        if self
            .selection
            .is_some_and(|(a, b)| !ticks.contains(&a) || !ticks.contains(&b))
        {
            self.selection = None;
            self.selecting = false;
        }
        if self
            .scrubbed_tick
            .is_some_and(|t| t < self.earliest_tick || t >= self.latest_tick)
        {
            self.latest();
        }
        while self.events.front().is_some_and(|t| *t < self.earliest_tick) {
            self.events.pop_front();
        }
        while self.events.back().is_some_and(|t| *t > self.latest_tick) {
            self.events.pop_back();
        }
    }

    /// Accumulate at most one marker per tick, even when individual trace
    /// entries turn over much faster than the replay buffer.
    pub fn sync_events(&mut self, world: &World) {
        let trace = world.trace();
        if trace.total_written() < self.trace_cursor {
            self.trace_cursor = 0;
            self.events.clear();
        }
        for tick in trace.event_ticks_since(self.trace_cursor) {
            if (self.earliest_tick..=self.latest_tick).contains(&tick)
                && self.events.back() != Some(&tick)
            {
                self.events.push_back(tick);
            }
        }
        self.trace_cursor = trace.total_written();
    }

    #[must_use]
    pub fn is_rewound(&self) -> bool {
        self.scrubbed_tick.is_some()
    }

    #[must_use]
    pub fn shown_tick(&self) -> u64 {
        self.scrubbed_tick.unwrap_or(self.latest_tick)
    }

    /// Select a recorded tick, with no change to the recording or live state.
    pub fn seek(&mut self, tick: u64) {
        self.playing = false;
        self.clip_end = None;
        self.fraction = 0.0;
        let tick = tick.max(self.earliest_tick);
        self.scrubbed_tick = (tick < self.latest_tick).then_some(tick);
    }

    /// Return to the live view without playing the simulation.
    pub fn latest(&mut self) {
        self.seek(self.latest_tick);
        self.selection = None;
        self.selecting = false;
    }

    pub fn step(&mut self, forward: bool, by_second: bool, tick_hz: u32) {
        let ticks = if by_second { u64::from(tick_hz) } else { 1 };
        self.seek(if forward {
            self.shown_tick().saturating_add(ticks)
        } else {
            self.shown_tick().saturating_sub(ticks)
        });
    }

    /// Space controls recorded playback while inspecting history. At the
    /// present it controls the live simulation, which has never moved back.
    pub fn toggle_play(&mut self, paused: &mut bool) {
        if self.is_rewound() {
            *paused = true;
            self.playing = !self.playing;
        } else {
            *paused = !*paused;
        }
    }

    /// Play just a bookmarked range from the current recording.
    pub fn play_clip(&mut self, clip: &RewindClipBookmark) {
        self.seek(clip.start_tick);
        self.clip_end = Some(clip.end_tick);
        self.playing = true;
    }

    /// Accumulate fractional ticks at slow playback speeds. Reaching the end
    /// stops playback without forwarding any leftover time to the game.
    pub fn advance(&mut self, dt_seconds: f32, tick_hz: u32) {
        if !self.playing {
            return;
        }
        self.fraction += f64::from(dt_seconds.max(0.0)) * f64::from(tick_hz) * self.rate;
        let next = self.shown_tick().saturating_add(self.fraction as u64);
        let end = self
            .clip_end
            .unwrap_or(self.latest_tick)
            .min(self.latest_tick);
        if next >= end {
            self.seek(end);
        } else {
            self.fraction = self.fraction.fract();
            self.scrubbed_tick = Some(next);
        }
    }

    pub(crate) fn selected_range(&self) -> Option<(u64, u64)> {
        let (a, b) = self.selection?;
        (a != b).then_some((a.min(b), a.max(b)))
    }

    #[must_use]
    pub fn active_clip(&self) -> Option<&RewindClipBookmark> {
        let (start, end) = self.selected_range()?;
        self.clips
            .iter()
            .find(|c| (c.start_tick, c.end_tick) == (start, end))
    }

    /// Bookmark a recorded interval as `@clip_1`, `@clip_2`, etc.
    pub fn bookmark_clip(
        &mut self,
        start_tick: u64,
        end_tick: u64,
        custom_name: Option<&str>,
    ) -> RewindClipBookmark {
        let name = custom_name
            .map(|s| s.trim().trim_start_matches('@'))
            .filter(|s| !s.is_empty())
            .map(|s| format!("@{s}"))
            .unwrap_or_else(|| {
                let idx = self.next_clip_index;
                self.next_clip_index += 1;
                format!("@clip_{idx}")
            });
        let clip = RewindClipBookmark {
            name,
            start_tick: start_tick.min(end_tick),
            end_tick: start_tick.max(end_tick),
        };
        self.clips.push(clip.clone());
        clip
    }

    pub(crate) fn save_selection(&mut self, annotate: bool) {
        let Some((start, end)) = self.selected_range() else {
            return;
        };
        let clip = self
            .active_clip()
            .cloned()
            .unwrap_or_else(|| self.bookmark_clip(start, end, None));
        if annotate {
            self.annotate = Some(clip);
        }
        self.selecting = false;
    }

    /// The composer consumes this request once, independently of the cursor.
    pub fn take_annotate_clip(&mut self) -> Option<RewindClipBookmark> {
        self.annotate.take()
    }
}
