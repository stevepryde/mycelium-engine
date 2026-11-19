//! Editor builds only: the control channel to the dev host, hot reload,
//! and the game-side tools it forwards (`mycelium_protocol::game_tools`).

use std::collections::VecDeque;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine as _;
use mycelium_client::{Ctx, Stepping};
use mycelium_core::{
    ContentSource, Diagnostic, DiagnosticKind, EntityId, FieldDef, HOST_API, HostFunction,
    RecordDef, Settings, TEST_API, TestReport, Value, World,
};
use mycelium_editor::{Content, EditorLink, Event, LogLevel, Request, Severity, ToolOutcome};
use serde_json::{Value as Json, json};

use crate::{Game, title};

/// Frames and steps the performance figures cover.
const SAMPLES: usize = 120;
/// Most ticks one `step` call may ask for.
const MAX_STEP_TICKS: u64 = 10_000;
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
    /// Steps to run in the current frame, then stay paused.
    steps: u32,
    /// Tapped actions and the tick they were pressed at. Each is released
    /// once a step has seen it held.
    taps: Vec<(String, u64)>,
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
    /// The latest reports other than prints, each with its tick.
    recent: VecDeque<(u64, Diagnostic)>,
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
    }

    /// Keep a report for `reload_status` and send it to the dev host's logs.
    pub(crate) fn send_report(&mut self, label: &str, tick: u64, report: Diagnostic) {
        if report.kind != DiagnosticKind::Log {
            if self.recent.len() == RECENT_REPORTS {
                self.recent.pop_front();
            }
            self.recent.push_back((tick, report.clone()));
        }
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
        let tick = self.world.tick();
        self.editor.taps.retain(|(action, pressed_at)| {
            let done = tick > *pressed_at;
            if done {
                ctx.input().inject_release(action);
            }
            !done
        });

        let events: Vec<Event> = match &self.editor.link {
            Some(link) => link.poll().collect(),
            None => Vec::new(),
        };
        for event in events {
            match event {
                Event::FilesChanged(paths) => self.files_changed(&paths, ctx),
                Event::Request(request) => match request.tool.as_str() {
                    "screenshot" => self.editor.screenshots.push(request),
                    "run_tests" => self.start_tests(request),
                    _ => {
                        if let Some(outcome) = self.handle(&request.tool, &request.args, ctx) {
                            request.respond(outcome);
                        }
                        // Dropped unanswered: "not implemented".
                    }
                },
            }
        }

        match std::mem::take(&mut self.editor.steps) {
            0 if self.editor.paused => Stepping::Pause,
            0 => Stepping::Run,
            n => Stepping::Steps(n),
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
        let (applied, restart) = self.settings_changed(&before, ctx);

        let reloaded: Vec<String> = report
            .reloaded
            .iter()
            .map(|r| {
                let removed = if r.removed { " (removed)" } else { "" };
                format!("{:?} `{}`{removed}", r.kind, r.name).to_lowercase()
            })
            .collect();
        let failing: Vec<String> = report.failed.iter().map(|d| self.located(d)).collect();
        let mut summary = format!("reload: {}", or_none(&reloaded));
        if !failing.is_empty() {
            summary += &format!("; failing, last good version kept: {}", failing.join("; "));
        }
        if !restart.is_empty() {
            summary += &format!("; needs a restart: {}", restart.join(", "));
        }
        if let Some(link) = &self.editor.link {
            link.log(LogLevel::Info, summary);
        }
        self.editor.reloads += 1;
        self.editor.last_reload = Some(json!({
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
    /// name what takes a restart.
    fn settings_changed(
        &mut self,
        before: &Settings,
        ctx: &mut Ctx<'_>,
    ) -> (Vec<&'static str>, Vec<&'static str>) {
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
        let later = [
            ("canvas", before.canvas != after.canvas),
            ("tick_rate", before.tick_rate != after.tick_rate),
            ("start_scene", before.start_scene != after.start_scene),
            ("root", before.root != after.root),
        ];
        restart.extend(
            later
                .iter()
                .filter(|(_, changed)| *changed)
                .map(|(name, _)| *name),
        );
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
                Ok(text(format!("running from tick {}", self.world.tick())))
            }
            "step" => self.step_ticks(args),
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
            "restore_world" => self.restore_world(args, ctx),
            "describe_game" => Ok(self.describe_game()),
            "reload_status" => Ok(self.reload_status()),
            _ => return None,
        };
        // A tool may have made reports (a scene that failed to build).
        self.flush();
        Some(outcome(result))
    }

    fn step_ticks(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let ticks = match args.get("ticks") {
            None | Some(Json::Null) => 1,
            Some(value) => value
                .as_u64()
                .filter(|n| (1..=MAX_STEP_TICKS).contains(n))
                .ok_or_else(|| format!("`ticks` must be an integer from 1 to {MAX_STEP_TICKS}"))?,
        };
        self.editor.paused = true;
        let from = self.world.tick() + u64::from(self.editor.steps);
        self.editor.steps += ticks as u32;
        Ok(text(format!(
            "stepping from tick {from} to tick {}, then paused",
            from + ticks
        )))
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
            "release" => {
                input.inject_release(action);
                self.editor.taps.retain(|(tapped, _)| tapped != action);
            }
            "tap" => {
                input.inject_press(action);
                self.editor
                    .taps
                    .push((action.to_string(), self.world.tick()));
            }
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
        let mut events = self.world.trace(entity, event);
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

    fn restore_world(&mut self, args: &Json, ctx: &mut Ctx<'_>) -> Result<Vec<Content>, String> {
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
        // Taps are timed by tick, which just moved.
        for (action, _) in self.editor.taps.drain(..) {
            ctx.input().inject_release(&action);
        }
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
            .map(|(tick, report)| {
                format!("tick {tick}: {:?} {}", report.kind, self.located(report))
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
/// they say nothing an agent needs to read.
fn compact(value: &mut Json) {
    match value {
        Json::Object(map) => {
            for item in map.values_mut() {
                compact(item);
            }
            map.retain(|_, item| match item {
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
