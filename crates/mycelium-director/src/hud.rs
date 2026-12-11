//! In-Game Director Mode HUD controller (`DIR-1`..`DIR-7`).

use std::path::PathBuf;

use glam::Vec2;
use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::DirectorFocusState;
use sgl_2d::assets::{Assets, Handle, Texture};
use sgl_2d::canvas::draw::{DrawList, Rect};
use sgl_2d::canvas::text::TextRenderer;
use sgl_2d::ui::{Ui, UiInput, UiTheme};
use winit::keyboard::KeyCode;

use crate::deixis::DeixisState;
use crate::flycam::DirectorFlycam;
use crate::hud_panels::{
    draw_agent_pip, draw_pin_labels, draw_rewind_scrubber, draw_spatial_overlays, draw_status_pill,
    draw_toolbar, scrubber_y_for,
};
use crate::hud_tuner::draw_tuner_drawer;
use crate::rewind_ui::RewindScrubber;
use crate::tuner::TunerDrawer;

/// Fixed logical dimensions of the optional `AgentView` Picture-in-Picture inset (`DIR-7`).
pub const AGENT_PIP_WIDTH: f32 = 240.0;
pub const AGENT_PIP_HEIGHT: f32 = 135.0;

/// Flags controlling the subtle single-line bottom status pill during normal play (`DIR-1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusBarFlags {
    pub paused: bool,
    pub rewound: bool,
    pub input_locked: bool,
    pub compile_errors: usize,
}

impl StatusBarFlags {
    #[must_use]
    pub const fn any_active(self) -> bool {
        self.paused || self.rewound || self.input_locked || self.compile_errors > 0
    }
}

/// Top-level In-Game Director Mode controller (`DIR-1`..`DIR-7`).
pub struct DirectorController {
    pub active: bool,
    pub paused: bool,
    pub flycam: DirectorFlycam,
    pub deixis: DeixisState,
    pub rewind: RewindScrubber,
    pub tuner: TunerDrawer,
    pub show_agent_pip: bool,
    pub agent_pip_rect: Option<Rect>,
    pub agent_pip_texture: Option<Handle<Texture>>,
    pub ui: Ui,
    pub focus: DirectorFocusState,
    pub chunk_size: f32,
    pub project_root: Option<PathBuf>,
    scrubber_dragging: bool,
    pin_controls: Vec<Rect>,
}

impl DirectorController {
    /// Create a new [`DirectorController`] with `sgl_2d::ui::Ui` initialized to [`UiTheme::tools_dark`].
    #[must_use]
    pub fn new(assets: &mut Assets<Texture>) -> Self {
        let mut ui = Ui::new(assets);
        ui.set_theme(UiTheme::tools_dark());
        Self {
            active: false,
            paused: false,
            flycam: DirectorFlycam::default(),
            deixis: DeixisState::default(),
            rewind: RewindScrubber::default(),
            tuner: TunerDrawer::default(),
            show_agent_pip: false,
            agent_pip_rect: None,
            agent_pip_texture: None,
            ui,
            focus: DirectorFocusState::default(),
            chunk_size: 32.0,
            project_root: None,
            scrubber_dragging: false,
            pin_controls: Vec::new(),
        }
    }

    /// Toggle God-Mode Director overlay (`Tab`, `DIR-2`).
    pub fn toggle_director(&mut self) {
        self.active = !self.active;
        if !self.active {
            self.scrubber_dragging = false;
            self.deixis.renaming_pin = None;
            self.pin_controls.clear();
            self.ui.cancel_interactions();
            self.ui.clear_focus();
        }
    }

    /// Whether the pointer is over a pin control drawn in the latest HUD frame.
    #[must_use]
    pub fn pointer_over_pin_control(&self, pos: Vec2) -> bool {
        self.pin_controls.iter().any(|rect| {
            pos.x >= rect.min.x && pos.x < rect.max.x && pos.y >= rect.min.y && pos.y < rect.max.y
        })
    }

    /// Handle a `winit` keyboard press/release for `Tab` (God Mode), `F2` (`#[tune]` drawer),
    /// and `Space` (simulation pause while in Director Mode). Returns `true` if consumed.
    pub fn handle_winit_key(&mut self, key: KeyCode, pressed: bool) -> bool {
        if !pressed {
            return false;
        }
        match key {
            KeyCode::Tab if !self.ui.has_focus() => {
                self.toggle_director();
                true
            }
            KeyCode::F2 if self.active => {
                self.tuner.open = !self.tuner.open;
                true
            }
            KeyCode::Space if self.active && !self.ui.keyboard_captured() => {
                self.paused = !self.paused;
                true
            }
            _ => false,
        }
    }

    /// Synchronize and return the live [`DirectorFocusState`] for `get_director_focus` (`AGT-3`).
    pub fn sync_focus_state(&mut self, current_tick: u64, paused: bool) -> &DirectorFocusState {
        self.focus.director_active = self.active;
        self.focus.paused = paused;
        self.focus.tick = self.rewind.scrubbed_tick.unwrap_or(current_tick);
        self.focus.camera_chunk = self.flycam.chunk;
        self.focus.camera_local = self.flycam.local_pos;
        self.focus.camera_forward = self.flycam.forward();
        self.focus.fov_y_degrees = self.flycam.fov_y_degrees;
        self.focus.pins.clone_from(&self.deixis.pins);
        self.focus.zones.clone_from(&self.deixis.zones);
        self.focus.clips.clone_from(&self.rewind.clips);
        self.focus.dirty_tuners.clone_from(&self.tuner.dirty_tuners);
        &self.focus
    }

    /// Build the frame's `sgl-2d` HUD draw commands into `draw_list` and `text` (`DIR-1`, `DIR-4`..`DIR-7`).
    #[allow(clippy::too_many_arguments)]
    pub fn build_hud(
        &mut self,
        text: &mut TextRenderer,
        draw_list: &mut DrawList,
        white_tex: Handle<Texture>,
        ui_input: &UiInput,
        viewport: Vec2,
        status: StatusBarFlags,
        world: &mut World,
        ring: &RewindRing,
    ) {
        let _ = self.build_hud_with_step(
            text,
            draw_list,
            white_tex,
            ui_input,
            viewport,
            status,
            world,
            ring,
            World::step,
        );
    }

    /// Build the frame's `sgl-2d` HUD draw commands, using `step_world` whenever the rewind
    /// scrubber reconstructs a historical or live tick. Returns `true` if `world` was
    /// reconstructed by the scrubber this frame.
    #[allow(clippy::too_many_arguments)]
    pub fn build_hud_with_step<F>(
        &mut self,
        text: &mut TextRenderer,
        draw_list: &mut DrawList,
        white_tex: Handle<Texture>,
        ui_input: &UiInput,
        viewport: Vec2,
        status: StatusBarFlags,
        world: &mut World,
        ring: &RewindRing,
        mut step_world: F,
    ) -> bool
    where
        F: FnMut(&mut World),
    {
        if !self.active {
            self.agent_pip_rect = None;
            self.scrubber_dragging = false;
            if !status.any_active() {
                return false;
            }
            let mut frame = self.ui.begin(text, draw_list, ui_input);
            draw_status_pill(&mut frame, viewport, status);
            frame.end();
            return false;
        }

        let scrubber_y = scrubber_y_for(viewport);
        let pip_rect = if self.show_agent_pip {
            Some(Rect::new(
                (viewport.x - AGENT_PIP_WIDTH - 12.0).max(8.0),
                (scrubber_y - AGENT_PIP_HEIGHT - 10.0).max(48.0),
                AGENT_PIP_WIDTH,
                AGENT_PIP_HEIGHT,
            ))
        } else {
            None
        };
        self.agent_pip_rect = pip_rect;

        let mut frame = self.ui.begin(text, draw_list, ui_input);
        draw_pin_labels(
            &mut frame,
            &self.flycam,
            &mut self.deixis,
            self.chunk_size,
            ui_input,
            viewport,
            &mut self.pin_controls,
        );
        draw_toolbar(
            &mut frame,
            &self.flycam,
            &mut self.deixis,
            &mut self.tuner,
            &mut self.paused,
            &mut self.show_agent_pip,
            viewport,
            status,
        );
        let reconstructed = draw_rewind_scrubber(
            &mut frame,
            &mut self.rewind,
            &mut self.scrubber_dragging,
            &mut self.paused,
            ui_input,
            viewport,
            scrubber_y,
            world,
            ring,
            &mut step_world,
        );

        let pip_clearance = if self.show_agent_pip {
            AGENT_PIP_HEIGHT + 18.0
        } else {
            0.0
        };
        if self.tuner.open {
            draw_tuner_drawer(
                &mut frame,
                &mut self.tuner,
                self.deixis.selected_entity,
                self.project_root.as_deref(),
                viewport,
                scrubber_y - pip_clearance,
                world,
            );
        }

        if let Some(pip) = pip_rect {
            draw_agent_pip(&mut frame, pip, self.agent_pip_texture);
        }

        frame.end();
        let hover_cursor = (self.deixis.hovered.is_some()
            && !self.ui.pointer_captured()
            && !self.pointer_over_pin_control(ui_input.mouse_pos))
        .then_some(ui_input.mouse_pos);
        draw_spatial_overlays(
            &self.flycam,
            &self.deixis,
            self.chunk_size,
            draw_list,
            white_tex,
            viewport,
            hover_cursor,
        );
        reconstructed
    }
}
