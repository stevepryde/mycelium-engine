//! Director HUD and input dispatch. Timeline gestures only move a read-only playhead.

use std::path::PathBuf;

use glam::Vec2;
use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::{AgentStatus, DirectorFocusState};
use sgl_2d::assets::{Assets, Handle, Texture};
use sgl_2d::canvas::draw::{DrawList, Rect};
use sgl_2d::canvas::text::{HAlign, TextRenderer, TextStyle, VAlign};
use sgl_2d::ui::{Ui, UiInput, UiTheme};
use winit::keyboard::KeyCode;

use crate::hud_panels::{
    draw_agent_pip, draw_markers, draw_review, draw_spatial_overlays, draw_status_pill,
};
use crate::hud_toolbar::{Menu, Toolbar, ToolbarState};
use crate::hud_tuner::draw_tuner_drawer;
use crate::timeline::{draw_timeline, scrubber_y_for};
use crate::{
    AnnotationEditor, DeixisState, DirectorFlycam, EditorCommand, RewindScrubber, TunerDrawer,
};

pub const AGENT_PIP_WIDTH: f32 = 240.0;
pub const AGENT_PIP_HEIGHT: f32 = 135.0;

/// Conditions which warrant a status pill even outside Director mode.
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

pub struct DirectorController {
    pub active: bool,
    pub paused: bool,
    pub tick_hz: u32,
    pub review_tick: Option<u64>,
    pub flycam: DirectorFlycam,
    pub deixis: DeixisState,
    pub editor: AnnotationEditor,
    pub agent_status: AgentStatus,
    pub rewind: RewindScrubber,
    pub tuner: TunerDrawer,
    pub show_agent_pip: bool,
    pub agent_pip_rect: Option<Rect>,
    pub agent_pip_texture: Option<Handle<Texture>>,
    pub area_mode: bool,
    pub show_game_hud: bool,
    pub hide_ui: bool,
    pub ui: Ui,
    pub focus: DirectorFocusState,
    pub chunk_size: f32,
    pub project_root: Option<PathBuf>,
    paused_on_entry: bool,
    toolbar: Toolbar,
    controls: Vec<Rect>,
    annotation_ticks: Vec<u64>,
}

impl DirectorController {
    #[must_use]
    pub fn new(assets: &mut Assets<Texture>) -> Self {
        let mut ui = Ui::new(assets);
        ui.set_theme(UiTheme::tools_dark());
        Self {
            active: false,
            paused: false,
            tick_hz: 60,
            review_tick: None,
            flycam: DirectorFlycam::default(),
            deixis: DeixisState::default(),
            editor: AnnotationEditor::default(),
            agent_status: AgentStatus::default(),
            rewind: RewindScrubber::default(),
            tuner: TunerDrawer::default(),
            show_agent_pip: false,
            agent_pip_rect: None,
            agent_pip_texture: None,
            area_mode: false,
            show_game_hud: false,
            hide_ui: false,
            ui,
            focus: DirectorFocusState::default(),
            chunk_size: 32.0,
            project_root: None,
            paused_on_entry: false,
            toolbar: Toolbar::default(),
            controls: Vec::new(),
            annotation_ticks: Vec::new(),
        }
    }

    /// The host supplies its current pause state before entry. Exiting always
    /// discards inspection, even when a replay was playing at the time.
    pub fn toggle_director(&mut self) {
        self.active = !self.active;
        if self.active {
            self.paused_on_entry = self.paused;
            self.paused = true;
        } else {
            self.paused = self.paused_on_entry;
            self.rewind.latest();
            self.review_tick = None;
            self.deixis.cancel_zone_drag();
            self.deixis.selected_entity = None;
            self.editor.cancel();
            self.toolbar.menu = Menu::None;
            self.tuner.open = false;
            self.area_mode = false;
            self.hide_ui = false;
            self.controls.clear();
            self.ui.cancel_interactions();
            self.ui.clear_focus();
        }
    }

    /// Keep UI hit targets in the same coordinate space as the draw commands.
    #[must_use]
    pub fn pointer_over_controls(&self, pos: Vec2, viewport: Vec2) -> bool {
        self.active
            && !self.hide_ui
            && ((pos.y >= scrubber_y_for(viewport) && pos.y < viewport.y)
                || self
                    .controls
                    .iter()
                    .any(|r| pos.cmpge(r.min).all() && pos.cmplt(r.max).all())
                || (!self.editor.suspended && self.editor.pointer_over(pos)))
    }

    #[must_use]
    pub fn show_markers(&self) -> bool {
        self.toolbar.show_markers && !self.hide_ui
    }

    pub fn flash_speed(&mut self) {
        self.toolbar.speed_seconds = 1.3;
    }

    pub fn handle_winit_key(&mut self, key: KeyCode, pressed: bool) -> bool {
        self.handle_key(key, pressed, false)
    }

    /// Editor input has priority. The host sends key releases to the flycam
    /// even when the key went down before a text field gained focus.
    pub fn handle_key(&mut self, key: KeyCode, pressed: bool, shift: bool) -> bool {
        if !pressed || (!self.hide_ui && (self.ui.has_focus() || self.editor.captures_keyboard())) {
            return false;
        }
        if key == KeyCode::Tab {
            self.toggle_director();
            return true;
        }
        if !self.active {
            return false;
        }
        match key {
            KeyCode::KeyH => self.hide_ui = !self.hide_ui,
            KeyCode::Escape if self.hide_ui => self.hide_ui = false,
            _ if self.hide_ui => return false,
            KeyCode::Escape if self.review_tick.is_some() && !self.editor.has_draft() => {
                self.review_tick = None;
                self.paused = true;
            }
            KeyCode::Space | KeyCode::ArrowLeft | KeyCode::ArrowRight
                if self.review_tick.is_some() || self.editor.has_draft() => {}
            KeyCode::Escape => {
                if self.toolbar.menu != Menu::None {
                    self.toolbar.menu = Menu::None;
                } else if self.tuner.open {
                    self.tuner.open = false;
                } else {
                    self.area_mode = false;
                    self.deixis.cancel_zone_drag();
                    self.deixis.selected_entity = None;
                    self.editor.cancel();
                }
                self.ui.clear_focus();
            }
            KeyCode::F1 => self.toolbar.toggle(Menu::Help),
            KeyCode::F2 if self.rewind.scrubbed_tick.is_none() && self.review_tick.is_none() => {
                self.toolbar.menu = Menu::None;
                self.tuner.open = !self.tuner.open;
            }
            KeyCode::KeyF => {
                if self.editor.visible() {
                    self.editor.command = Some(EditorCommand::Focus);
                } else if let Some(hit) = &self.deixis.hovered {
                    self.flycam
                        .begin_glide_to(hit.position, (hit.distance * 0.35).clamp(1.5, 12.0));
                }
            }
            KeyCode::Space => self.rewind.toggle_play(&mut self.paused),
            KeyCode::ArrowLeft | KeyCode::ArrowRight => {
                self.paused = true;
                self.rewind
                    .step(key == KeyCode::ArrowRight, shift, self.tick_hz);
            }
            _ => return false,
        }
        true
    }

    /// Synchronize the spatial and temporal context exposed through MCP.
    pub fn sync_focus_state(&mut self, current_tick: u64, paused: bool) -> &DirectorFocusState {
        self.focus.director_active = self.active;
        self.focus.paused = paused;
        self.focus.tick = self
            .review_tick
            .or(self.rewind.scrubbed_tick)
            .unwrap_or(current_tick);
        self.focus.camera_chunk = self.flycam.chunk;
        self.focus.camera_local = self.flycam.local_pos;
        self.focus.camera_forward = self.flycam.forward();
        self.focus.fov_y_degrees = self.flycam.fov_y_degrees;
        // Avoid copying component snapshots, annotation text and replies
        // when only the camera or playhead has moved.
        if self.focus.pins != self.deixis.pins {
            self.focus.pins.clone_from(&self.deixis.pins);
        }
        if self.focus.zones != self.deixis.zones {
            self.focus.zones.clone_from(&self.deixis.zones);
        }
        if self.focus.annotations != self.editor.annotations {
            self.focus.annotations.clone_from(&self.editor.annotations);
        }
        self.focus.clips.clone_from(&self.rewind.clips);
        self.focus.dirty_tuners.clone_from(&self.tuner.dirty_tuners);
        &self.focus
    }

    /// Draw the HUD. Only the live tuning drawer has mutable world access.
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
        self.controls.clear();
        self.agent_pip_rect = None;
        if !self.active {
            if status.any_active() {
                let mut frame = self.ui.begin(text, draw_list, ui_input);
                draw_status_pill(&mut frame, viewport, status);
                frame.end();
            }
            return;
        }
        if self.hide_ui {
            return;
        }
        let bottom = scrubber_y_for(viewport);
        let mut frame = self.ui.begin(text, draw_list, ui_input);
        self.tick_hz = world.tick_hz();
        if self.editor.has_draft() {
            // Preserve the selected instant even with the inbox or tools over
            // the draft. Omitting the transport also releases any UI drag.
            self.paused = true;
            self.rewind.playing = false;
            let rect = Rect::new(8.0, viewport.y - 40.0, (viewport.x - 16.0).max(1.0), 32.0);
            frame.panel(rect);
            frame.label(
                rect,
                "Save or cancel the draft to use the timeline",
                &TextStyle::new(12.0, [0.80, 0.86, 0.93, 1.0]),
                HAlign::Center,
                VAlign::Center,
            );
        } else if let Some(tick) = self.review_tick {
            self.paused = true;
            self.rewind.latest();
            if draw_review(&mut frame, viewport, bottom, tick) {
                self.review_tick = None;
            }
        } else {
            self.annotation_ticks.clear();
            self.annotation_ticks
                .extend(self.editor.annotations.iter().map(|note| note.tick));
            draw_timeline(
                &mut frame,
                &mut self.rewind,
                &mut self.paused,
                ui_input,
                viewport,
                ring,
                self.tick_hz,
                &self.annotation_ticks,
            );
        }
        self.editor.read_only = self.rewind.scrubbed_tick.is_some() || self.review_tick.is_some();
        if self.editor.read_only {
            self.tuner.open = false;
        }
        // New world selections take precedence over a menu or tuning drawer.
        if self.editor.visible() && !self.editor.suspended && ui_input.mouse_released {
            self.toolbar.menu = Menu::None;
            self.tuner.open = false;
        }
        let was_suspended = self.editor.suspended;
        let was_menu = self.toolbar.menu != Menu::None;

        self.toolbar.draw(
            &mut frame,
            viewport,
            ui_input,
            &mut self.controls,
            ToolbarState {
                status,
                agent: &self.agent_status,
                flycam: &self.flycam,
                rewind: &self.rewind,
                paused: self.paused,
                review_tick: self.review_tick,
                area: &mut self.area_mode,
                cylinder: &mut self.deixis.zone_shape_cylinder,
                editor: &mut self.editor,
                tuning: &mut self.tuner.open,
                pip: &mut self.show_agent_pip,
                game_hud: &mut self.show_game_hud,
                hide: &mut self.hide_ui,
            },
        );
        self.editor.suspended = self.toolbar.menu != Menu::None || self.tuner.open || self.hide_ui;
        // SGL buttons activate on press. Don't deliver a closing menu's press
        // to the tuning controls or editor that it just uncovered.
        let consumed =
            ui_input.mouse_pressed && (was_menu || (was_suspended && !self.editor.suspended));
        let editor_open = !self.editor.suspended && self.editor.visible();
        if self.show_agent_pip
            && !editor_open
            && self.toolbar.menu == Menu::None
            && viewport.x >= AGENT_PIP_WIDTH + 16.0
            && bottom >= AGENT_PIP_HEIGHT + if self.tuner.open { 190.0 } else { 58.0 }
        {
            let pip = Rect::new(
                viewport.x - AGENT_PIP_WIDTH - 12.0,
                bottom - AGENT_PIP_HEIGHT - 10.0,
                AGENT_PIP_WIDTH,
                AGENT_PIP_HEIGHT,
            );
            self.agent_pip_rect = Some(pip);
            self.controls.push(pip);
            draw_agent_pip(&mut frame, pip, self.agent_pip_texture);
        }
        if self.tuner.open && self.toolbar.menu == Menu::None && !consumed {
            let limit = self.agent_pip_rect.map_or(bottom, |pip| pip.min.y);
            self.controls.push(draw_tuner_drawer(
                &mut frame,
                &mut self.tuner,
                self.deixis.selected_entity,
                self.project_root.as_deref(),
                viewport,
                limit,
                world,
            ));
        }
        if !self.editor.suspended && !consumed {
            if !editor_open && self.toolbar.show_markers {
                draw_markers(
                    &mut frame,
                    &self.flycam,
                    &mut self.editor,
                    self.chunk_size,
                    viewport,
                    bottom,
                    &mut self.controls,
                );
            }
            self.editor
                .draw(&mut frame, ui_input, viewport, bottom, &self.agent_status);
        }
        frame.end();
        let hover_cursor = (self.deixis.hovered.is_some()
            && !self.ui.pointer_captured()
            && !self.pointer_over_controls(ui_input.mouse_pos, viewport))
        .then_some(ui_input.mouse_pos);
        draw_spatial_overlays(
            &self.flycam,
            &self.deixis,
            &self.editor,
            self.chunk_size,
            draw_list,
            white_tex,
            viewport,
            hover_cursor,
            self.toolbar.show_markers,
        );
    }
}
