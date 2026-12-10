//! 60-second continuous CoW rewind scrubber and `@clip` bookmarking (`DIR-5`).

use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::RewindClipBookmark;

/// 60-second CoW rewind scrubber state and clip bookmark manager (`DIR-5`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RewindScrubber {
    pub earliest_tick: u64,
    pub latest_tick: u64,
    pub scrubbed_tick: Option<u64>,
    pub mark_in: Option<u64>,
    pub mark_out: Option<u64>,
    pub clips: Vec<RewindClipBookmark>,
    next_clip_index: u64,
}

impl Default for RewindScrubber {
    fn default() -> Self {
        Self {
            earliest_tick: 0,
            latest_tick: 0,
            scrubbed_tick: None,
            mark_in: None,
            mark_out: None,
            clips: Vec::new(),
            next_clip_index: 1,
        }
    }
}

impl RewindScrubber {
    /// Refresh `[earliest_tick, latest_tick]` from `ring` without disturbing `scrubbed_tick`.
    pub fn sync_range(&mut self, ring: &RewindRing) {
        self.earliest_tick = ring.earliest_tick().unwrap_or(0);
        self.latest_tick = ring.latest_tick().unwrap_or(self.earliest_tick);
    }

    /// True when the scrubber is inspecting a historical tick (`scrubbed_tick < latest_tick` or set).
    #[must_use]
    pub const fn is_rewound(&self) -> bool {
        match self.scrubbed_tick {
            Some(t) => t < self.latest_tick || self.latest_tick == 0,
            None => false,
        }
    }

    /// Reconstruct `world` at exact historical `tick` from `ring` (`DIR-5`, `ECS-8`).
    pub fn scrub_to(
        &mut self,
        tick: u64,
        world: &mut World,
        ring: &RewindRing,
    ) -> Result<(), String> {
        self.scrub_to_with(tick, world, ring, World::step)
    }

    /// Reconstruct `world` at exact historical `tick` from `ring` using `step_world` for each
    /// replayed tick (e.g., with live physics and navmesh backends).
    pub fn scrub_to_with<F>(
        &mut self,
        tick: u64,
        world: &mut World,
        ring: &RewindRing,
        step_world: F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut World),
    {
        self.sync_range(ring);
        ring.reconstruct_tick_with(world, tick, step_world)
            .map_err(|e| e.to_string())?;
        self.scrubbed_tick = Some(tick);
        Ok(())
    }

    /// Restore `world` to the latest recorded tick in `ring` and exit rewound inspection.
    pub fn resume_live(&mut self, world: &mut World, ring: &RewindRing) -> Result<(), String> {
        self.resume_live_with(world, ring, World::step)
    }

    /// Restore `world` to the latest recorded tick in `ring` using `step_world` for each replayed
    /// tick and exit rewound inspection.
    pub fn resume_live_with<F>(
        &mut self,
        world: &mut World,
        ring: &RewindRing,
        step_world: F,
    ) -> Result<(), String>
    where
        F: FnMut(&mut World),
    {
        self.sync_range(ring);
        if self.scrubbed_tick.is_some()
            && let Some(latest) = ring.latest_tick()
        {
            ring.reconstruct_tick_with(world, latest, step_world)
                .map_err(|e| e.to_string())?;
        }
        self.scrubbed_tick = None;
        Ok(())
    }

    /// Set the active clip selection start tick (`mark_in`).
    pub fn set_mark_in(&mut self, tick: u64) {
        self.mark_in = Some(tick);
    }

    /// Set the active clip selection end tick (`mark_out`).
    pub fn set_mark_out(&mut self, tick: u64) {
        self.mark_out = Some(tick);
    }

    /// Bookmark `[start_tick, end_tick]` (ordered) as `@clip_1`, `@clip_2`, ... or `custom_name` (`DIR-5`).
    pub fn bookmark_clip(
        &mut self,
        start_tick: u64,
        end_tick: u64,
        custom_name: Option<&str>,
    ) -> RewindClipBookmark {
        let (start, end) = (start_tick.min(end_tick), start_tick.max(end_tick));
        let name = match custom_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                let stripped = custom.trim_start_matches('@');
                if stripped.is_empty() {
                    let idx = self.next_clip_index;
                    self.next_clip_index += 1;
                    format!("@clip_{idx}")
                } else {
                    format!("@{stripped}")
                }
            }
            None => {
                let idx = self.next_clip_index;
                self.next_clip_index += 1;
                format!("@clip_{idx}")
            }
        };
        let clip = RewindClipBookmark {
            name,
            start_tick: start,
            end_tick: end,
        };
        self.clips.push(clip.clone());
        clip
    }

    /// Bookmark the active `[mark_in, mark_out]` selection, falling back to `[scrubbed_tick, latest_tick]`.
    pub fn bookmark_marked_clip(
        &mut self,
        custom_name: Option<&str>,
    ) -> Option<RewindClipBookmark> {
        let start = self.mark_in.or(self.scrubbed_tick)?;
        let end = self.mark_out.unwrap_or(self.latest_tick.max(start));
        Some(self.bookmark_clip(start, end, custom_name))
    }

    /// Remove a clip bookmark by name.
    pub fn remove_clip(&mut self, name: &str) -> bool {
        let trimmed = name.trim().trim_start_matches('@');
        let norm = format!("@{trimmed}");
        let before = self.clips.len();
        self.clips.retain(|c| c.name != name && c.name != norm);
        self.clips.len() != before
    }

    /// Clear all clip bookmarks and active in/out marks.
    pub fn clear_clips(&mut self) {
        self.clips.clear();
        self.mark_in = None;
        self.mark_out = None;
    }
}
