//! Editor builds only: the control channel to the dev host, hot reload,
//! and the game-side tools it forwards (`mycelium_protocol::game_tools`).

use std::collections::VecDeque;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use mycelium_client::{Color, Ctx, Drawable, Frame, Stepping, Vec2};
use mycelium_core::{
    ContentSource, Diagnostic, DiagnosticKind, EntityId, FieldDef, HOST_API, HostFunction,
    RecordDef, Settings, TEST_API, TestReport, Value, World,
};
use mycelium_editor::{
    Content, EditorLink, Event, LogLevel, RELOAD_LOG, Request, Severity, ToolOutcome,
};
use serde_json::{Value as Json, json};

use crate::{Game, title};

/// Frames and steps the performance figures cover.
const SAMPLES: usize = 120;
/// Most ticks one `step` call may ask for.
const MAX_STEP_TICKS: u64 = 10_000;
/// How long the steps of a `step` call may run in one frame, so that the
/// window keeps drawing (fast-forwarded) while they run.
const STEP_BUDGET: Duration = Duration::from_millis(12);
/// Input action changes remembered for `read_trace` to say whether they
/// were injected.
const ACTION_EDGES: usize = 1024;
/// Snapshots held at once; past this the oldest is dropped.
const MAX_SNAPSHOTS: usize = 16;
/// Reports other than prints kept for `reload_status`.
const RECENT_REPORTS: usize = 20;
/// Trace events `read_trace` returns when not given a limit.
const TRACE_LIMIT: usize = 20;
/// Stack of the thread game tests run on. Deep script nesting overflows a
/// spawned thread's 2 MiB in an unoptimised build.
const TEST_STACK: usize = 64 << 20;

#[derive(Default)]
pub(crate) struct Editor {
    pub(crate) link: Option<EditorLink>,
    paused: bool,
    /// Real input is ignored (`block_real_input`).
    real_blocked: bool,
    /// What the dev host sent, waiting while a `step` call runs.
    pub(crate) inbox: VecDeque<Event>,
    /// The `step` call running, over as many frames as it takes.
    stepping: Option<StepRun>,
    /// Recent input action changes: the tick whose step saw them, the
    /// action, whether it was held then, and whether injected input alone
    /// made the change.
    action_edges: VecDeque<(u64, String, bool, bool)>,
    last_frame: Option<Instant>,
    frame_times: VecDeque<Duration>,
    step_times: VecDeque<Duration>,
    /// Screenshots asked for, answered once the frame drawn after the
    /// request (and after any reload that came before it) exists.
    screenshots: Vec<Request>,
    /// Game test runs in progress, each on its own thread.
    tests: Vec<(Request, JoinHandle<TestReport>)>,
    /// Named snapshots, oldest first.
    snapshots: VecDeque<(String, String)>,
    snapshots_taken: u64,
    reloads: u64,
    /// What the latest reload changed and did.
    last_reload: Option<Json>,
    /// Every content file whose present content is not what is running.
    failing: Vec<Diagnostic>,
    /// The latest reports other than prints, each with its tick and the
    /// number of reloads before it, less those about a file that has
    /// loaded since.
    recent: VecDeque<Recent>,
}

/// A `step` call in progress.
struct StepRun {
    request: Request,
    from: u64,
    ticks: u64,
    left: u64,
    started: Instant,
}

struct Recent {
    tick: u64,
    reload: u64,
    report: Diagnostic,
}

impl Editor {
    /// Learn which content files failed to load at start.
    pub(crate) fn started(&mut self, world: &mut World, source: &dyn ContentSource) {
        // A reload of nothing tries only the files that failed, reports
        // nothing that was reported already, and lists every failure.
        self.failing = world.reload(source, &[]).failed;
    }

    pub(crate) fn stepped(&mut self, took: Duration) {
        push_sample(&mut self.step_times, took);
        if let Some(run) = &mut self.stepping {
            run.left = run.left.saturating_sub(1);
        }
    }

    /// Remember that `action` changed to `held` for the step at `tick`.
    pub(crate) fn action_changed(&mut self, tick: u64, action: &str, held: bool, injected: bool) {
        if self.action_edges.len() == ACTION_EDGES {
            self.action_edges.pop_front();
        }
        self.action_edges
            .push_back((tick, action.to_string(), held, injected));
    }

    /// The status line over the game: what the agent is doing that a
    /// person watching would otherwise not see. Empty in a normal running
    /// state.
    fn status(&self) -> Vec<String> {
        let mut status = Vec::new();
        if let Some(run) = &self.stepping {
            let done = run.ticks - run.left;
            status.push(format!(
                "Agent fast-forwarding: step {done} of {}",
                run.ticks
            ));
        } else if self.paused {
            status.push("Paused by the agent".to_string());
        }
        if self.real_blocked {
            status.push("Agent has the controls: your input is ignored".to_string());
        }
        match self.failing.len() {
            0 => {}
            1 => status.push("1 game file fails to load".to_string()),
            n => status.push(format!("{n} game files fail to load")),
        }
        status
    }

    /// Draw the status line, unless a screenshot is waiting for this frame:
    /// screenshots show the game's own picture only.
    pub(crate) fn draw_status(&self, frame: &mut Frame) {
        let status = self.status();
        if status.is_empty() || !self.screenshots.is_empty() {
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

    /// Keep a report other than a print for `reload_status`.
    pub(crate) fn remember(&mut self, tick: u64, report: &Diagnostic) {
        if report.kind == DiagnosticKind::Log {
            return;
        }
        if self.recent.len() == RECENT_REPORTS {
            self.recent.pop_front();
        }
        self.recent.push_back(Recent {
            tick,
            reload: self.reloads,
            report: report.clone(),
        });
    }

    /// Keep a report for `reload_status` and send it to the dev host's logs.
    pub(crate) fn send_report(&mut self, label: &str, tick: u64, report: Diagnostic) {
        self.remember(tick, &report);
        let Some(link) = &self.link else { return };
        let severity = match report.kind {
            DiagnosticKind::Log => return link.log(LogLevel::Info, report.message),
            DiagnosticKind::EventDropped | DiagnosticKind::Wiring | DiagnosticKind::Input => {
                Severity::Warning
            }
            DiagnosticKind::Content | DiagnosticKind::Script => Severity::Error,
        };
        link.diagnostic(mycelium_editor::Diagnostic {
            severity,
            message: report.message,
            file: (!report.file.is_empty()).then(|| format!("{label}{}", report.file)),
            line: report.line,
            column: None,
        });
    }
}

fn push_sample(samples: &mut VecDeque<Duration>, sample: Duration) {
    if samples.len() == SAMPLES {
        samples.pop_front();
    }
    samples.push_back(sample);
}

impl Game {
    /// Per frame, stepping or not: answer the dev host, apply file changes
    /// and decide whether the simulation runs.
    ///
    /// The dev host sends a change notice before any tool call made after
    /// the change, on the same channel, so a reload is applied here before
    /// the tools that follow it are answered.
    pub(crate) fn editor_frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        let now = Instant::now();
        if let Some(last) = self.editor.last_frame.replace(now) {
            push_sample(&mut self.editor.frame_times, now - last);
        }
        // Called from here, capture reads the previous frame: the one drawn
        // after these requests arrived.
        for request in std::mem::take(&mut self.editor.screenshots) {
            request.respond(outcome(screenshot(ctx)));
        }
        self.finish_tests();
        // A `step` call is answered in the frame after its last step, which
        // drew the world as the steps left it.
        if self
            .editor
            .stepping
            .as_ref()
            .is_some_and(|run| run.left == 0)
            && let Some(run) = self.editor.stepping.take()
        {
            let seconds = run.started.elapsed().as_secs_f64();
            run.request.respond(ToolOutcome::Ok {
                content: text(format!(
                    "stepped from tick {} to tick {} in {seconds:.2} s; paused",
                    run.from,
                    self.world.tick()
                )),
            });
        }

        if let Some(link) = &self.editor.link {
            self.editor.inbox.extend(link.poll());
        }
        // Everything that arrives while a `step` call runs waits behind
        // it, in order.
        while self.editor.stepping.is_none()
            && let Some(event) = self.editor.inbox.pop_front()
        {
            match event {
                Event::FilesChanged(paths) => self.files_changed(&paths, ctx),
                Event::Request(request) => match request.tool.as_str() {
                    "screenshot" => self.editor.screenshots.push(request),
                    "run_tests" => self.start_tests(request),
                    "step" => self.start_steps(request),
                    _ => {
                        if let Some(outcome) = self.handle(&request.tool, &request.args, ctx) {
                            request.respond(outcome);
                        }
                        // Dropped unanswered: "not implemented".
                    }
                },
            }
        }

        match &self.editor.stepping {
            Some(run) => Stepping::StepsWithin {
                steps: u32::try_from(run.left).unwrap_or(u32::MAX),
                budget: STEP_BUDGET,
            },
            None if self.editor.paused => Stepping::Pause,
            None => Stepping::Run,
        }
    }

    /// Reload what changed under the content directory. `paths` are
    /// project paths (`game/...`); others are ignored.
    pub(crate) fn files_changed(&mut self, paths: &[String], ctx: &mut Ctx<'_>) {
        let changed: Vec<String> = paths
            .iter()
            .filter_map(|path| path.strip_prefix(&self.label))
            .map(str::to_string)
            .collect();
        if changed.is_empty() {
            return;
        }
        self.drawing.forget_textures(&changed);
        let before = self.world.definitions().settings.clone();
        let report = self.world.reload(self.source.as_ref(), &changed);
        let (applied, restart) = self.settings_changed(&before, &report.restart, ctx);

        let reloaded: Vec<String> = report
            .reloaded
            .iter()
            .map(|r| {
                let removed = if r.removed { " (removed)" } else { "" };
                format!("{:?} `{}`{removed}", r.kind, r.name).to_lowercase()
            })
            .collect();
        let failing: Vec<String> = report.failed.iter().map(|d| self.located(d)).collect();
        self.editor.reloads += 1;
        let number = self.editor.reloads;
        // Reports about a file that has now loaded describe a version that
        // no longer runs.
        self.editor.recent.retain(|recent| {
            let file = &recent.report.file;
            !changed.contains(file) || report.failed.iter().any(|failed| failed.file == *file)
        });
        let mut summary = format!(
            "{RELOAD_LOG}{number} at tick {}: {}",
            self.world.tick(),
            or_none(&reloaded)
        );
        if !failing.is_empty() {
            summary += &format!("; failing, last good version kept: {}", failing.join("; "));
        }
        if !restart.is_empty() {
            summary += &format!("; needs a restart: {}", restart.join(", "));
        }
        if let Some(link) = &self.editor.link {
            link.log(LogLevel::Info, summary);
        }
        self.editor.last_reload = Some(json!({
            "reload": number,
            "tick": self.world.tick(),
            "changed": changed.iter().map(|path| format!("{}{path}", self.label)).collect::<Vec<_>>(),
            "reloaded": reloaded,
            "settings_applied": applied,
            "settings_need_restart": restart,
        }));
        self.editor.failing = report.failed;
        // Reports from the reload, so tools answered next see them.
        self.flush();
    }

    /// Apply what changed in `game.ron` that the client can take live, and
    /// name what takes a restart: the canvas, and what the world held back
    /// (`held_back`, from its reload report).
    fn settings_changed(
        &mut self,
        before: &Settings,
        held_back: &[String],
        ctx: &mut Ctx<'_>,
    ) -> (Vec<&'static str>, Vec<String>) {
        let after = self.world.definitions().settings.clone();
        let mut applied = Vec::new();
        let mut restart = Vec::new();
        if before.actions != after.actions || before.background != after.background {
            self.present(&after);
            ctx.input().set_bindings(self.bindings.clone());
        }
        if before.title != after.title {
            ctx.set_title(title(&after));
        }
        let live = [
            ("title", before.title != after.title),
            ("actions", before.actions != after.actions),
            ("background", before.background != after.background),
            (
                "max_event_chain",
                before.max_event_chain != after.max_event_chain,
            ),
            (
                "max_events_per_step",
                before.max_events_per_step != after.max_events_per_step,
            ),
            (
                "max_script_steps",
                before.max_script_steps != after.max_script_steps,
            ),
        ];
        applied.extend(
            live.iter()
                .filter(|(_, changed)| *changed)
                .map(|(name, _)| *name),
        );
        if before.canvas != after.canvas {
            restart.push("canvas".to_string());
        }
        restart.extend(held_back.iter().cloned());
        (applied, restart)
    }

    /// A report as `game/file:line: message`.
    fn located(&self, report: &Diagnostic) -> String {
        located(&self.label, report)
    }

    /// Answer one game-side tool, or `None` for a tool this build does not
    /// implement.
    pub(crate) fn handle(
        &mut self,
        tool: &str,
        args: &Json,
        ctx: &mut Ctx<'_>,
    ) -> Option<ToolOutcome> {
        let result = match tool {
            "screenshot" => screenshot(ctx),
            "pause" => {
                self.editor.paused = true;
                Ok(text(format!("paused at tick {}", self.world.tick())))
            }
            "resume" => {
                self.editor.paused = false;
                let mut note = String::new();
                if self.editor.real_blocked {
                    self.editor.real_blocked = false;
                    ctx.input().block_real(false);
                    note = "; real input works again".to_string();
                }
                Ok(text(format!(
                    "running from tick {}{note}",
                    self.world.tick()
                )))
            }
            "block_real_input" => {
                let blocked = args.get("blocked").and_then(Json::as_bool).unwrap_or(true);
                self.editor.real_blocked = blocked;
                ctx.input().block_real(blocked);
                Ok(text(if blocked {
                    "real keyboard, mouse and controller input is ignored until `block_real_input` with `blocked: false` or `resume`".to_string()
                } else {
                    "real input works again".to_string()
                }))
            }
            "inject_input" => self.inject_input(args, ctx),
            "performance" => Ok(self.performance()),
            "query_entities" => query_entities(&self.world, args),
            "inspect_entity" => inspect_entity(&self.world, args),
            "scene_info" => Ok(self.scene_info()),
            "load_scene" => string_arg(args, "scene").and_then(|scene| {
                self.world.load_scene(scene)?;
                Ok(text(format!(
                    "loaded scene `{scene}` as entity {}",
                    self.world.scene().map_or(0, |id| id.0)
                )))
            }),
            "spawn_prefab" => self.spawn_prefab(args),
            "eval" => self.eval(args),
            "read_trace" => self.read_trace(args),
            "snapshot_world" => self.snapshot_world(args),
            "restore_world" => self.restore_world(args),
            "describe_game" => Ok(self.describe_game()),
            "reload_status" => Ok(self.reload_status()),
            _ => return None,
        };
        // A tool may have made reports (a scene that failed to build).
        self.flush();
        Some(outcome(result))
    }

    /// Pause, and start running the steps a `step` call asks for: within
    /// a time budget per frame, answering once all have run.
    fn start_steps(&mut self, request: Request) {
        let ticks = match request.args.get("ticks") {
            None | Some(Json::Null) => Some(1),
            Some(value) => value.as_u64().filter(|n| (1..=MAX_STEP_TICKS).contains(n)),
        };
        let Some(ticks) = ticks else {
            return request.respond(ToolOutcome::Error {
                message: format!("`ticks` must be an integer from 1 to {MAX_STEP_TICKS}"),
            });
        };
        self.editor.paused = true;
        self.editor.stepping = Some(StepRun {
            request,
            from: self.world.tick(),
            ticks,
            left: ticks,
            started: Instant::now(),
        });
    }

    fn inject_input(&mut self, args: &Json, ctx: &mut Ctx<'_>) -> Result<Vec<Content>, String> {
        let action = string_arg(args, "action")?;
        let declared = &self.world.definitions().settings.actions;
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
        let note = if self.editor.paused {
            "; the simulation is paused, so it takes effect at the next step"
        } else {
            ""
        };
        Ok(text(format!("{state} `{action}`{note}")))
    }

    fn performance(&self) -> Vec<Content> {
        let figures = |samples: &VecDeque<Duration>| {
            let ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
            let mean = ms.iter().sum::<f64>() / ms.len().max(1) as f64;
            let max = ms.iter().copied().fold(0.0, f64::max);
            json!({ "samples": ms.len(), "mean_ms": round(mean), "max_ms": round(max) })
        };
        let frame = figures(&self.editor.frame_times);
        let fps = frame["mean_ms"]
            .as_f64()
            .filter(|ms| *ms > 0.0)
            .map(|ms| round(1000.0 / ms));
        json_text(&json!({
            "tick": self.world.tick(),
            "paused": self.editor.paused,
            "entities": self.world.entities().count(),
            "fps": fps,
            "frame": frame,
            "step": figures(&self.editor.step_times),
        }))
    }

    fn scene_info(&self) -> Vec<Content> {
        let defs = self.world.definitions();
        let prefabs: Vec<Json> = defs
            .prefabs
            .values()
            .map(|p| json!({ "name": p.name, "description": p.description, "file": format!("{}{}", self.label, p.file) }))
            .collect();
        json_text(&json!({
            "scene": self.world.scene_name(),
            "scene_entity": self.world.scene(),
            "root_entity": self.world.root(),
            "start_scene": defs.settings.start_scene,
            "tick": self.world.tick(),
            "paused": self.editor.paused,
            "prefabs": prefabs,
        }))
    }

    fn spawn_prefab(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let prefab = string_arg(args, "prefab")?;
        let parent = self.world.scene().unwrap_or(self.world.root());
        let id = self.world.spawn(prefab, Some(parent))?;
        let x = args.get("x").and_then(Json::as_f64);
        let y = args.get("y").and_then(Json::as_f64);
        if x.is_some() || y.is_some() {
            self.world.insert_component(id, "transform")?;
            let (old_x, old_y) = self
                .world
                .field(id, "transform", "position")
                .and_then(Value::as_vec2)
                .unwrap_or_default();
            let position = Value::Vec2(x.unwrap_or(old_x), y.unwrap_or(old_y));
            self.world
                .set_field(id, "transform", "position", position)?;
        }
        Ok(text(format!(
            "spawned `{prefab}` as entity {id} under entity {parent}"
        )))
    }

    fn eval(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let code = string_arg(args, "code")?;
        match self.world.eval(code) {
            Ok(done) => Ok(json_text(
                &json!({ "value": done.value, "output": done.output }),
            )),
            Err(failed) => {
                let line = failed
                    .line
                    .map(|l| format!(" at line {l}"))
                    .unwrap_or_default();
                let mut message = format!("eval failed{line}, nothing changed: {}", failed.message);
                if !failed.output.is_empty() {
                    message += &format!("\nprinted: {}", failed.output.join("\n"));
                }
                Err(message)
            }
        }
    }

    fn read_trace(&self, args: &Json) -> Result<Vec<Content>, String> {
        let entity = match args.get("entity") {
            None | Some(Json::Null) => None,
            Some(_) => Some(entity_arg(args)?),
        };
        let event = args.get("event").and_then(Json::as_str);
        let limit = args
            .get("limit")
            .and_then(Json::as_u64)
            .map_or(TRACE_LIMIT, |n| n.max(1) as usize);
        let exclude: Vec<&str> = match args.get("exclude") {
            None | Some(Json::Null) => Vec::new(),
            Some(Json::String(name)) => vec![name],
            Some(names) => names
                .as_array()
                .and_then(|names| names.iter().map(Json::as_str).collect())
                .ok_or("`exclude` must be a list of event names")?,
        };
        let mut events = self.world.trace(entity, event);
        events.retain(|traced| !exclude.contains(&traced.event.as_str()));
        if let Some(changed) = args.get("changed").and_then(Json::as_str) {
            let (component, field) = match changed.split_once('.') {
                Some((component, field)) => (component, Some(field)),
                None => (changed, None),
            };
            for traced in &mut events {
                traced.handlers.retain(|handler| {
                    handler.changes.iter().any(|change| {
                        change.component == component && field.is_none_or(|f| change.field == f)
                    })
                });
            }
            events.retain(|traced| !traced.handlers.is_empty());
        }
        let total = events.len();
        let shown = &events[total.saturating_sub(limit)..];
        let mut out = json!({ "matching": total, "events": shown });
        // Say whether an action change came from injected or real input.
        for traced in out["events"].as_array_mut().into_iter().flatten() {
            let held = match traced["event"].as_str() {
                Some(mycelium_core::ACTION_PRESSED) => true,
                Some(mycelium_core::ACTION_RELEASED) => false,
                _ => continue,
            };
            let tick = traced["tick"].as_u64();
            let action = traced["payload"]["action"].as_str();
            let edge =
                self.editor.action_edges.iter().rev().find(|(t, a, h, _)| {
                    Some(*t) == tick && Some(a.as_str()) == action && *h == held
                });
            if let Some((.., injected)) = edge {
                traced["input"] = json!(if *injected { "injected" } else { "real" });
            }
        }
        compact(&mut out);
        Ok(text(out.to_string()))
    }

    fn snapshot_world(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        self.editor.snapshots_taken += 1;
        let name = match args.get("name").and_then(Json::as_str) {
            Some(name) => name.to_string(),
            None => format!("s{}", self.editor.snapshots_taken),
        };
        let snapshot = self.world.snapshot();
        let snapshots = &mut self.editor.snapshots;
        snapshots.retain(|(held, _)| *held != name);
        snapshots.push_back((name.clone(), snapshot));
        if snapshots.len() > MAX_SNAPSHOTS {
            snapshots.pop_front();
        }
        let held: Vec<&str> = snapshots.iter().map(|(name, _)| name.as_str()).collect();
        Ok(text(format!(
            "saved snapshot `{name}` at tick {} ({} entities). Held, oldest first: {}",
            self.world.tick(),
            self.world.entities().count(),
            held.join(", ")
        )))
    }

    fn restore_world(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let snapshots = &self.editor.snapshots;
        let held = || {
            let names: Vec<&str> = snapshots.iter().map(|(name, _)| name.as_str()).collect();
            or_none(&names)
        };
        let (name, snapshot) = match args.get("snapshot").and_then(Json::as_str) {
            Some(name) => snapshots
                .iter()
                .find(|(held, _)| held == name)
                .ok_or_else(|| format!("no snapshot `{name}`; held: {}", held()))?,
            None => snapshots
                .back()
                .ok_or("no snapshot taken yet; call snapshot_world first")?,
        };
        self.world.restore(snapshot).map_err(|why| {
            format!(
                "snapshot `{name}` no longer fits what is loaded; the world is unchanged: {why}"
            )
        })?;
        let name = name.clone();
        self.drawing.remember(&self.world);
        Ok(text(format!(
            "restored snapshot `{name}`: tick {}, {} entities",
            self.world.tick(),
            self.world.entities().count()
        )))
    }

    fn describe_game(&self) -> Vec<Content> {
        let defs = self.world.definitions();
        let wiring = self.world.wiring();
        let label = &self.label;
        let record = |def: &RecordDef| {
            let mut out = json!({
                "description": def.description,
                "fields": fields(&def.fields),
            });
            match &def.file {
                Some(file) => out["file"] = json!(format!("{label}{file}")),
                None => out["engine"] = json!(true),
            }
            out
        };
        let components: serde_json::Map<String, Json> = defs
            .components
            .iter()
            .map(|(name, def)| (name.clone(), record(def)))
            .collect();
        let events: serde_json::Map<String, Json> = defs
            .events
            .iter()
            .map(|(name, def)| {
                let mut out = record(def);
                if let Some(wired) = wiring.events.get(name) {
                    out["handled_by"] = json!(wired.handled_by);
                    out["sent_by"] = json!(wired.sent_by);
                }
                (name.clone(), out)
            })
            .collect();
        let asks: serde_json::Map<String, Json> = defs
            .asks
            .iter()
            .map(|(name, def)| {
                let mut out = record(&def.params);
                out["answer"] = json!(format!("{} = {}", def.answer, value_text(&def.default)));
                if let Some(wired) = wiring.asks.get(name) {
                    out["answered_by"] = json!(wired.answered_by);
                    out["put_by"] = json!(wired.put_by);
                }
                (name.clone(), out)
            })
            .collect();
        let behaviours: serde_json::Map<String, Json> = defs
            .behaviours
            .iter()
            .map(|(name, def)| {
                // Each handled event, with what its handler may send.
                let handles: Vec<String> = def
                    .events
                    .iter()
                    .map(|event| match def.sends.get(event) {
                        Some(sent) if !sent.is_empty() => {
                            let sent: Vec<&str> = sent.iter().map(String::as_str).collect();
                            format!("{event} -> sends {}", sent.join(", "))
                        }
                        _ => event.clone(),
                    })
                    .collect();
                let out = json!({
                    "file": format!("{label}{}", def.file),
                    "components": def.components,
                    "handles": handles,
                    "answers": def.answers,
                    "puts": def.puts,
                    "modules": def.modules,
                });
                (name.clone(), out)
            })
            .collect();
        let modules: serde_json::Map<String, Json> = defs
            .modules
            .iter()
            .map(|(name, def)| {
                let out = json!({ "file": format!("{label}{}", def.file), "imports": def.imports });
                (name.clone(), out)
            })
            .collect();
        let prefabs: serde_json::Map<String, Json> = defs
            .prefabs
            .iter()
            .map(|(name, def)| {
                let out = json!({ "description": def.description, "file": format!("{label}{}", def.file) });
                (name.clone(), out)
            })
            .collect();
        let cycles: Vec<String> = wiring
            .cycles
            .iter()
            .map(|cycle| {
                let mut steps: Vec<String> = cycle
                    .steps
                    .iter()
                    .map(|step| format!("{} ({})", step.event, step.behaviour))
                    .collect();
                steps.extend(cycle.steps.first().map(|step| step.event.clone()));
                steps.join(" -> ")
            })
            .collect();
        let api = |functions: &[HostFunction]| -> Vec<String> {
            functions
                .iter()
                .map(|f| format!("{}: {}", f.signature, f.description))
                .collect()
        };
        let settings = &defs.settings;
        let mut out = json!({
            "settings": {
                "title": settings.title,
                "start_scene": settings.start_scene,
                "root": settings.root,
                "tick_rate": settings.tick_rate,
                "canvas": [settings.canvas.0, settings.canvas.1],
                "background": settings.background,
            },
            "actions": settings.actions,
            "components": components,
            "events": events,
            "asks": asks,
            "prefabs": prefabs,
            "behaviours": behaviours,
            "modules": modules,
            "event_cycles": cycles,
            "host_api": api(HOST_API),
            "test_api": api(TEST_API),
        });
        compact(&mut out);
        text(out.to_string())
    }

    fn reload_status(&self) -> Vec<Content> {
        let failing: Vec<String> = self
            .editor
            .failing
            .iter()
            .map(|d| self.located(d))
            .collect();
        let recent: Vec<String> = self
            .editor
            .recent
            .iter()
            .map(|recent| {
                format!(
                    "tick {}, reload {}: {:?} {}",
                    recent.tick,
                    recent.reload,
                    recent.report.kind,
                    self.located(&recent.report)
                )
            })
            .collect();
        json_text(&json!({
            "reloads": self.editor.reloads,
            "last_reload": self.editor.last_reload,
            "failing": failing,
            "recent_reports": recent,
        }))
    }

    /// Run the game's tests on a thread of their own; the answer goes back
    /// from a later frame, when they are done.
    fn start_tests(&mut self, request: Request) {
        let filter = request
            .args
            .get("filter")
            .and_then(Json::as_str)
            .map(str::to_string);
        let source = self.source.clone();
        let spawned = std::thread::Builder::new()
            .name("mycelium-tests".into())
            .stack_size(TEST_STACK)
            .spawn(move || mycelium_core::run_tests(source.as_ref(), filter.as_deref()));
        match spawned {
            Ok(running) => self.editor.tests.push((request, running)),
            Err(e) => request.respond(ToolOutcome::Error {
                message: format!("cannot start the test thread: {e}"),
            }),
        }
    }

    fn finish_tests(&mut self) {
        let (done, running) = std::mem::take(&mut self.editor.tests)
            .into_iter()
            .partition(|(_, run)| run.is_finished());
        self.editor.tests = running;
        for (request, run) in done {
            let outcome = match run.join() {
                Ok(report) => ToolOutcome::Ok {
                    content: test_report(&self.label, &report),
                },
                Err(_) => ToolOutcome::Error {
                    message: "the test run panicked".into(),
                },
            };
            request.respond(outcome);
        }
    }
}

fn screenshot(ctx: &mut Ctx<'_>) -> Result<Vec<Content>, String> {
    let png = ctx
        .capture()
        .and_then(|capture| capture.to_png())
        .map_err(|e| e.to_string())?;
    Ok(vec![Content::Image {
        data: base64::engine::general_purpose::STANDARD.encode(png),
        mime_type: "image/png".to_string(),
    }])
}

fn query_entities(world: &World, args: &Json) -> Result<Vec<Content>, String> {
    let component = args.get("component").and_then(Json::as_str);
    let prefab = args.get("prefab").and_then(Json::as_str);
    let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(100) as usize;
    let matches: Vec<Json> = world
        .entities()
        .filter_map(|id| world.entity_info(id))
        .filter(|info| component.is_none_or(|c| info.components.contains_key(c)))
        .filter(|info| {
            prefab.is_none_or(|p| info.prefab.as_deref().is_some_and(|name| name.contains(p)))
        })
        .map(|info| {
            json!({
                "id": info.id,
                "prefab": info.prefab,
                "parent": info.parent,
                "components": info.components.keys().collect::<Vec<_>>(),
                "behaviours": info.behaviours,
            })
        })
        .collect();
    let total = matches.len();
    let entities: Vec<Json> = matches.into_iter().take(limit).collect();
    Ok(json_text(&json!({ "total": total, "entities": entities })))
}

fn inspect_entity(world: &World, args: &Json) -> Result<Vec<Content>, String> {
    let id = entity_arg(args)?;
    let info = world
        .entity_info(id)
        .ok_or_else(|| format!("no entity {id}"))?;
    let mut entity = serde_json::to_value(info).map_err(|e| e.to_string())?;
    let placed = world.world_transform(id);
    entity["world_transform"] = json!({
        "position": { "x": placed.position.x, "y": placed.position.y },
        "rotation": placed.rotation,
        "scale": { "x": placed.scale.x, "y": placed.scale.y },
    });
    Ok(json_text(&entity))
}

fn string_arg<'a>(args: &'a Json, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("`{name}` is required and must be a string"))
}

fn text(text: String) -> Vec<Content> {
    vec![Content::Text { text }]
}

fn json_text(value: &Json) -> Vec<Content> {
    text(serde_json::to_string_pretty(value).unwrap_or_default())
}

fn round(ms: f64) -> f64 {
    (ms * 1000.0).round() / 1000.0
}

fn entity_arg(args: &Json) -> Result<EntityId, String> {
    args.get("entity")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .map(EntityId)
        .ok_or_else(|| "`entity` must be an entity id".to_string())
}

fn outcome(result: Result<Vec<Content>, String>) -> ToolOutcome {
    match result {
        Ok(content) => ToolOutcome::Ok { content },
        Err(message) => ToolOutcome::Error { message },
    }
}

/// A report as `game/file:line: message`, or just the message.
fn located(label: &str, report: &Diagnostic) -> String {
    match (report.file.as_str(), report.line) {
        ("", _) => report.message.clone(),
        (file, Some(line)) => format!("{label}{file}:{line}: {}", report.message),
        (file, None) => format!("{label}{file}: {}", report.message),
    }
}

fn or_none<T: AsRef<str>>(items: &[T]) -> String {
    if items.is_empty() {
        return "none".into();
    }
    items
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Declared fields as `name: "Type = default"`.
fn fields(fields: &[FieldDef]) -> Json {
    let fields: serde_json::Map<String, Json> = fields
        .iter()
        .map(|field| {
            let text = format!("{} = {}", field.ty, value_text(&field.default));
            (field.name.clone(), json!(text))
        })
        .collect();
    Json::Object(fields)
}

/// A value as it is written in RON.
fn value_text(value: &Value) -> String {
    match value {
        Value::Vec2(x, y) => format!("({x:?}, {y:?})"),
        Value::Float(x) => format!("{x:?}"),
        Value::Entity(None) => "None".into(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn test_report(label: &str, report: &TestReport) -> Vec<Content> {
    let failed = report.tests.iter().filter(|test| !test.passed).count();
    let tests: Vec<Json> = report
        .tests
        .iter()
        .map(|test| {
            let mut out = json!({
                "name": test.name,
                "passed": test.passed,
                "at": format!("{label}{}:{}", test.file, test.line),
                "diagnostics": test.diagnostics.iter().map(|d| located(label, d)).collect::<Vec<_>>(),
            });
            if let Some(failure) = &test.failure {
                let line = failure.line.map(|l| format!(":{l}")).unwrap_or_default();
                out["failure"] = json!({
                    "at": format!("{label}{}{line}", failure.file),
                    "message": failure.message,
                    "expected": failure.expected,
                    "actual": failure.actual,
                });
            }
            out
        })
        .collect();
    let mut out = json!({
        "passed": report.tests.len() - failed,
        "failed": failed,
        "tests": tests,
        "problems": report.problems.iter().map(|d| located(label, d)).collect::<Vec<_>>(),
        "content": report.content.iter().map(|d| located(label, d)).collect::<Vec<_>>(),
    });
    compact(&mut out);
    vec![Content::Text {
        text: serde_json::to_string_pretty(&out).unwrap_or_default(),
    }]
}

/// Drop nulls, empty strings, and empty lists and objects, inside objects:
/// they say nothing an agent needs to read. A change's `old` and `new` are
/// kept whatever they hold.
fn compact(value: &mut Json) {
    match value {
        Json::Object(map) => {
            for item in map.values_mut() {
                compact(item);
            }
            map.retain(|key, item| match item {
                _ if key == "old" || key == "new" => true,
                Json::Null => false,
                Json::String(s) => !s.is_empty(),
                Json::Array(items) => !items.is_empty(),
                Json::Object(items) => !items.is_empty(),
                _ => true,
            });
        }
        Json::Array(items) => items.iter_mut().for_each(compact),
        _ => {}
    }
}
