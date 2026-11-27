//! Editor builds only: what the dev host asks of a client beyond its world.
//! The tools that need the window or the input devices (`screenshot`,
//! `inject_input`, `block_real_input`), what a reload changes in the window,
//! and the status line over the game. The tools the world answers are in
//! `tools.rs`.
//!
//! On a page the dev host also sends the game's files, a screenshot is read
//! back without blocking, and the game stops when the channel closes.

use std::time::Duration;

use base64::Engine as _;
use mycelium_client::{Color, Ctx, Drawable, Frame, Stepping, Vec2};
use mycelium_editor::{Content, Event, Request, ToolOutcome};
use serde_json::Value as Json;

use crate::client::Game;
use crate::tools::{Pace, string_arg, text};

/// How long the steps of a `step` call may run in one frame, so that the
/// window keeps drawing (fast-forwarded) while they run.
const STEP_BUDGET: Duration = Duration::from_millis(12);

#[derive(Default)]
pub(crate) struct ClientTools {
    /// Real input is ignored (`block_real_input`).
    real_blocked: bool,
    /// Screenshots asked for, answered once the frame drawn after the
    /// request (and after any reload that came before it) exists.
    screenshots: Vec<Request>,
    /// A page reads this frame back once it is drawn, for screenshots asked
    /// for in it.
    #[cfg(target_arch = "wasm32")]
    capturing: bool,
}

impl Game {
    /// Per frame, stepping or not: answer the dev host, apply file changes
    /// and decide whether the simulation runs.
    pub(crate) fn editor_frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        #[cfg(target_arch = "wasm32")]
        if self.page_closed(ctx) {
            return Stepping::Pause;
        }
        self.process.tools.frame_started();
        // Called from here, capture reads the previous frame: the one drawn
        // after these requests arrived.
        #[cfg(not(target_arch = "wasm32"))]
        for request in std::mem::take(&mut self.tools.screenshots) {
            request.respond(outcome(screenshot(ctx)));
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.tools.capturing = false;
        }
        self.process.begin_tools();
        while let Some(event) = self.process.next_event() {
            match event {
                Event::FilesChanged(paths) => self.files_changed(&paths, ctx),
                Event::Request(request) => self.answer(request, ctx),
                Event::Shutdown => {
                    // Disconnect cleanly so a server drops this player immediately
                    // instead of waiting for UDP timeout.
                    self.remote = None;
                    ctx.quit();
                    return Stepping::Pause;
                }
                #[cfg(target_arch = "wasm32")]
                Event::Content(files) => self.process.take_content(files),
            }
        }
        if self.process.tools.playing.is_some() {
            let drawing = &mut self.drawing;
            let observer = &mut self.observer;
            let audio = &mut self.audio;
            let source = self.process.source.clone();
            self.process.run_play_batch(
                STEP_BUDGET,
                |world| drawing.remember(world),
                |world| {
                    if let Some(observer) = observer.as_mut() {
                        observer(world);
                    }
                    audio.sync(world, source.as_ref());
                },
            );
            return Stepping::Pause;
        }
        match self.process.pace() {
            Pace::Steps(left) => Stepping::StepsWithin {
                steps: u32::try_from(left).unwrap_or(u32::MAX),
                budget: STEP_BUDGET,
            },
            Pace::Pause => Stepping::Pause,
            Pace::Run => Stepping::Run,
        }
    }

    /// Answer a tool call: here when it needs the window or the input
    /// devices, otherwise on the world.
    fn answer(&mut self, request: Request, ctx: &mut Ctx<'_>) {
        match request.tool.as_str() {
            tool @ ("pause" | "resume" | "step" | "play_script" | "load_scene" | "spawn_prefab"
            | "restore_world")
                if self.remote.is_some() =>
            {
                // On a client only `block_real_input` gives real input back.
                let blocked = match tool == "resume" && self.tools.real_blocked {
                    true => {
                        ". Real input stays ignored here until `block_real_input` with `blocked: false`"
                    }
                    false => "",
                };
                let message = format!(
                    "`{tool}` changes the server's world, and this process is a client: call it on the server process{blocked}"
                );
                request.respond(ToolOutcome::Error { message });
            }
            "screenshot" => self.tools.screenshots.push(request),
            "inject_input" => {
                let result = self.inject_input(&request.args, ctx);
                request.respond(outcome(result));
            }
            "block_real_input" => {
                let blocked = request.args.get("blocked").and_then(Json::as_bool);
                let blocked = blocked.unwrap_or(true);
                self.tools.real_blocked = blocked;
                ctx.input().block_real(blocked);
                // A client refuses `resume`, which is the server's.
                let lifted_by = match self.remote {
                    Some(_) => "`block_real_input` with `blocked: false`",
                    None => "`block_real_input` with `blocked: false` or `resume`",
                };
                request.respond(outcome(Ok(text(if blocked {
                    format!(
                        "real keyboard, mouse and controller input is ignored until {lifted_by}"
                    )
                } else {
                    "real input works again".to_string()
                }))));
            }
            "resume" if self.tools.real_blocked => {
                self.tools.real_blocked = false;
                ctx.input().block_real(false);
                self.process
                    .answer_noting(request, "; real input works again");
            }
            "restore_world" => {
                self.process.answer(request);
                // Nothing is drawn moving from the state before to the one
                // restored.
                self.drawing.remember(&self.process.world);
            }
            _ => self.process.answer(request),
        }
    }

    /// Reload what changed under the content directory: the world, the
    /// textures, and what the window takes live from a changed `game.ron`.
    fn files_changed(&mut self, paths: &[String], ctx: &mut Ctx<'_>) {
        let Some(reload) = self.process.reload(paths) else {
            return;
        };
        self.drawing.reloaded(&reload);
        self.audio
            .reload_clips(&reload.changed, self.process.source.as_ref());
        let before = &reload.before;
        let after = self.process.world.definitions().settings.clone();
        if before.actions != after.actions || before.background != after.background {
            self.present(&after);
            ctx.input().set_bindings(self.bindings.clone());
        }
        if before.title != after.title {
            ctx.set_title(self.process.title());
        }
        if let Some(remote) = &mut self.remote {
            // The next hello carries what is loaded now, and a world left
            // waiting for a snapshot asks for one.
            let content = self.process.content_hash();
            remote.set_content(content);
        }
        // The canvas is sized when the window opens.
        let restart = if before.canvas != after.canvas {
            vec!["canvas".to_string()]
        } else {
            Vec::new()
        };
        self.process.reloaded(reload, restart);
        #[cfg(feature = "render-3d")]
        {
            self.load_models(ctx);
            self.process.flush();
        }
    }

    fn inject_input(&mut self, args: &Json, ctx: &mut Ctx<'_>) -> Result<Vec<Content>, String> {
        let action = string_arg(args, "action")?;
        let declared = &self.process.world.definitions().settings.actions;
        if !declared.contains_key(action) {
            let known: Vec<&str> = declared.keys().map(String::as_str).collect();
            return Err(format!(
                "unknown action `{action}`; the game declares: {}",
                known.join(", ")
            ));
        }
        let input = ctx.input();
        let state = args.get("state").and_then(Json::as_str).unwrap_or("tap");
        match state {
            "press" => input.inject_press(action),
            "release" => input.inject_release(action),
            "tap" => input.inject_tap(action),
            other => {
                return Err(format!(
                    "`state` must be press, release or tap, not `{other}`"
                ));
            }
        }
        let note = if self.process.tools.paused {
            "; the simulation is paused, so it takes effect at the next step"
        } else {
            ""
        };
        Ok(text(format!("{state} `{action}`{note}")))
    }

    /// The status line over the game: what the agent is doing that a
    /// person watching would otherwise not see. Empty in a normal running
    /// state.
    fn status(&self) -> Vec<String> {
        let tools = &self.process.tools;
        let mut status = Vec::new();
        if let Some(run) = &tools.stepping {
            let done = self.process.world.tick().saturating_sub(run.from);
            status.push(format!(
                "Agent fast-forwarding: step {done} of {}",
                done + run.left
            ));
        } else if let Some(run) = &tools.playing {
            status.push(format!(
                "Agent playing script: step {} of {}",
                run.ticks_run, run.max_ticks
            ));
        } else if tools.paused {
            status.push("Paused by the agent".to_string());
        }
        if self.tools.real_blocked {
            status.push("Agent has the controls: your input is ignored".to_string());
        }
        match tools.failing_count() {
            0 => {}
            1 => status.push("1 game file fails to load".to_string()),
            n => status.push(format!("{n} game files fail to load")),
        }
        status
    }

    /// Draw the status line, unless a screenshot is waiting for this frame:
    /// screenshots show the game's own picture only.
    pub(crate) fn draw_status(&self, frame: &mut Frame) {
        #[cfg(target_arch = "wasm32")]
        if self.tools.capturing {
            return;
        }
        let status = self.status();
        if status.is_empty() || !self.tools.screenshots.is_empty() {
            return;
        }
        const SIZE: f32 = 14.0;
        const PAD: f32 = 6.0;
        const BACK: Color = [0.0, 0.0, 0.0, 0.6];
        const INK: Color = [1.0, 0.85, 0.4, 1.0];
        let line = status.join("  ·  ");
        let canvas = frame.canvas_size();
        // Wide enough for the bundled font's average glyph.
        let width = line.chars().count() as f32 * SIZE * 0.48 + 2.0 * PAD;
        let height = SIZE * 1.4 + PAD;
        let top = canvas.y - height;
        frame.push_screen(
            1.0e6,
            Drawable::rect(
                Vec2::new(width * 0.5, top + height * 0.5),
                Vec2::new(width, height),
                BACK,
            ),
        );
        frame.push_screen(
            1.0e6 + 1.0,
            Drawable::text(line, Vec2::new(PAD, top + PAD * 0.5), SIZE, INK),
        );
    }
}

#[cfg(target_arch = "wasm32")]
impl Game {
    /// Answer the screenshots asked for in this frame with this frame, read
    /// back once it is drawn: a page cannot wait for the GPU in a frame.
    pub(crate) fn capture(&mut self, ctx: &Ctx<'_>) {
        #[cfg(feature = "render-3d")]
        if self.drawing.models.loading() {
            return;
        }
        let requests = std::mem::take(&mut self.tools.screenshots);
        if requests.is_empty() {
            return;
        }
        self.tools.capturing = true;
        // Spawned here, it starts after this frame is drawn, and reads it.
        let capture = ctx.capture_async();
        wasm_bindgen_futures::spawn_local(async move {
            let result = capture
                .await
                .and_then(|capture| capture.to_png())
                .map(png)
                .map_err(|e| e.to_string());
            for request in requests {
                request.respond(outcome(result.clone()));
            }
        });
    }

    /// Stop the game once the page's channel to the dev host has closed:
    /// the host stopped this process, another page took its place, or the
    /// host exited. The page says why in place of the game.
    fn page_closed(&mut self, ctx: &mut Ctx<'_>) -> bool {
        let tools = &mut self.process.tools;
        let Some(why) = tools.link.as_ref().and_then(|link| link.closed()) else {
            return false;
        };
        tools.link = None;
        ctx.quit();
        mycelium_client::show_failure(&format!("Stopped: {why}"));
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn screenshot(ctx: &mut Ctx<'_>) -> Result<Vec<Content>, String> {
    ctx.capture()
        .and_then(|capture| capture.to_png())
        .map(png)
        .map_err(|e| e.to_string())
}

fn png(bytes: Vec<u8>) -> Vec<Content> {
    vec![Content::Image {
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
        mime_type: "image/png".to_string(),
    }]
}

fn outcome(result: Result<Vec<Content>, String>) -> ToolOutcome {
    match result {
        Ok(content) => ToolOutcome::Ok { content },
        Err(message) => ToolOutcome::Error { message },
    }
}
