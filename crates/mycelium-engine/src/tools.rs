//! Editor builds only: the control channel to the dev host, hot reload,
//! and the tools the world answers in every role
//! (`mycelium_protocol::game_tools`). The tools that need a window or input
//! devices are the client's, in `client_tools.rs`.
//!
//! A role drives it once per frame or wake, between steps:
//! [`Process::begin_tools`], then [`Process::next_event`] until there is
//! none, answering each itself or with [`Process::answer`] and
//! [`Process::reload`], then [`Process::pace`].

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;
use std::time::Duration;

use mycelium_core::{
    ContentSource, Diagnostic, DiagnosticKind, EntityId, EvalError, FieldDef, HOST_API,
    HostFunction, PLAY_SCRIPT_API, PlayScript, PlayTick, RecordDef, ReloadReport, Role, Settings,
    TEST_API, TestReport, Value, World,
};
use mycelium_editor::{
    Content, EditorLink, Event, LogLevel, RELOAD_LOG, Request, Severity, ToolOutcome,
};
use serde_json::{Value as Json, json};
// The browser's clock on a page, where `std`'s panics.
use web_time::Instant;

use crate::process::Process;

/// Frames and steps the performance figures cover.
const SAMPLES: usize = 120;
/// Most ticks one `step` call may ask for.
const MAX_STEP_TICKS: u64 = 10_000;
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
#[cfg(not(target_arch = "wasm32"))]
const TEST_STACK: usize = 64 << 20;

#[derive(Default)]
pub(crate) struct Tools {
    pub(crate) link: Option<EditorLink>,
    pub(crate) paused: bool,
    /// On a client, where its session with the server stands, as last
    /// reported: `scene_info` shows it.
    pub(crate) connection: Option<String>,
    /// What the dev host sent, waiting while a `step` call runs.
    pub(crate) inbox: VecDeque<Event>,
    /// The `step` call running, over as many frames or wakes as it takes.
    pub(crate) stepping: Option<StepRun>,
    /// The `play_script` call running, over as many frames or wakes as it takes.
    pub(crate) playing: Option<PlayRun>,
    /// Recent input action changes: the tick whose step saw them, the
    /// action, whether it was held then, and whether injected input alone
    /// made the change.
    action_edges: VecDeque<(u64, String, bool, bool)>,
    last_frame: Option<Instant>,
    frame_times: VecDeque<Duration>,
    step_times: VecDeque<Duration>,
    /// Game test runs in progress, each on its own thread.
    #[cfg(not(target_arch = "wasm32"))]
    tests: Vec<(Request, JoinHandle<TestReport>)>,
    /// A page's game files, which the dev host sends: the content source,
    /// changed in place by [`Process::take_content`].
    #[cfg(target_arch = "wasm32")]
    pub(crate) files: Option<std::sync::Arc<mycelium_core::MemorySource>>,
    /// Named snapshots, oldest first.
    snapshots: VecDeque<(String, String)>,
    snapshots_taken: u64,
    reloads: u64,
    /// What the latest reload changed and did.
    last_reload: Option<Json>,
    /// Every content file whose present content is not what is running.
    pub(crate) failing: Vec<Diagnostic>,
    /// Model loading runs in the client, independently of world definition reloads.
    #[cfg(all(feature = "client", feature = "render-3d"))]
    model_failures: std::collections::BTreeMap<String, Diagnostic>,
    /// The latest reports other than prints, each with its tick and the
    /// number of reloads before it, less those about a file that has
    /// loaded since.
    recent: VecDeque<Recent>,
}

/// A `step` call in progress.
pub(crate) struct StepRun {
    request: Request,
    /// The tick it started at.
    pub(crate) from: u64,
    /// Steps still to run.
    pub(crate) left: u64,
    started: Instant,
}

/// A `play_script` call in progress.
pub(crate) struct PlayRun {
    request: Request,
    script: PlayScript,
    /// The tick it started at.
    pub(crate) from: u64,
    /// Maximum ticks requested.
    pub(crate) max_ticks: u64,
    /// Ticks actually stepped so far.
    pub(crate) ticks_run: u64,
    started: Instant,
    /// Set once the run ends (all ticks completed, `stop()`, or runtime error).
    outcome: Option<PlayDone>,
}

impl PlayRun {
    pub(crate) fn is_done(&self) -> bool {
        self.outcome.is_some()
    }
}

enum PlayDone {
    Completed,
    Stopped(Json),
    Error {
        tick: u64,
        step: u64,
        error: EvalError,
    },
}

/// Whether the simulation runs, as [`Process::pace`] decides it.
pub(crate) enum Pace {
    Run,
    Pause,
    /// A `step` call still owes this many steps.
    Steps(u64),
}

/// A reload between [`Process::reload`] and [`Process::reloaded`].
pub(crate) struct Reload {
    /// The content paths that changed.
    pub(crate) changed: Vec<String>,
    /// `game.ron` as it was before.
    pub(crate) before: Settings,
    pub(crate) report: ReloadReport,
}

struct Recent {
    tick: u64,
    reload: u64,
    report: Diagnostic,
}

impl Tools {
    #[cfg(all(feature = "client", feature = "render-3d"))]
    pub(crate) fn model_result(&mut self, path: &str, result: &Result<(), String>) {
        match result {
            Ok(()) => {
                if self.model_failures.remove(path).is_some() {
                    self.recent.retain(|recent| recent.report.file != path);
                }
            }
            Err(message) => {
                self.model_failures.insert(
                    path.to_string(),
                    Diagnostic {
                        file: path.to_string(),
                        line: None,
                        kind: DiagnosticKind::Content,
                        message: message.clone(),
                    },
                );
            }
        }
    }

    fn failures(&self) -> impl Iterator<Item = &Diagnostic> {
        let iter = self.failing.iter();
        #[cfg(all(feature = "client", feature = "render-3d"))]
        let iter = iter.chain(self.model_failures.values());
        iter
    }

    #[cfg(feature = "client")]
    pub(crate) fn failing_count(&self) -> usize {
        self.failures().count()
    }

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
    /// Only a client has input devices to tell of.
    #[cfg_attr(not(feature = "client"), allow(dead_code))]
    pub(crate) fn action_changed(&mut self, tick: u64, action: &str, held: bool, injected: bool) {
        if self.action_edges.len() == ACTION_EDGES {
            self.action_edges.pop_front();
        }
        self.action_edges
            .push_back((tick, action.to_string(), held, injected));
    }

    /// Count a rendered frame, for the frame figures of `performance`.
    #[cfg_attr(not(feature = "client"), allow(dead_code))]
    pub(crate) fn frame_started(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last_frame.replace(now) {
            push_sample(&mut self.frame_times, now - last);
        }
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

impl Process {
    /// Connect to the dev host, if one started this process. A page joins
    /// its dev host before it has a world: see `web.rs`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn connect(&mut self) {
        self.tools.link = EditorLink::connect(role_name(self.world.role()), self.title());
    }

    /// Start a round of tool handling, between two steps: answer the game
    /// tests that have finished and a `step` call whose last step has run,
    /// and take what the dev host sent.
    pub(crate) fn begin_tools(&mut self) {
        self.recheck_pending_deletions();
        #[cfg(not(target_arch = "wasm32"))]
        self.finish_tests();
        // A `step` call is answered in the frame after its last step, which
        // drew the world as the steps left it.
        if self
            .tools
            .stepping
            .as_ref()
            .is_some_and(|run| run.left == 0)
            && let Some(run) = self.tools.stepping.take()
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
        // A `play_script` call is likewise answered in the frame after its
        // final step, once the frame has been drawn.
        if self.tools.playing.as_ref().is_some_and(PlayRun::is_done)
            && let Some(mut run) = self.tools.playing.take()
        {
            let seconds = run.started.elapsed().as_secs_f64();
            let to_tick = self.world.tick();
            let outcome = match run.outcome.take() {
                Some(PlayDone::Completed) => ToolOutcome::Ok {
                    content: json_text(&json!({
                        "from_tick": run.from,
                        "to_tick": to_tick,
                        "ticks_run": run.ticks_run,
                        "stopped": false,
                        "result": Json::Null,
                        "output": run.script.take_output(),
                        "seconds": seconds,
                    })),
                },
                Some(PlayDone::Stopped(result)) => ToolOutcome::Ok {
                    content: json_text(&json!({
                        "from_tick": run.from,
                        "to_tick": to_tick,
                        "ticks_run": run.ticks_run,
                        "stopped": true,
                        "result": result,
                        "output": run.script.take_output(),
                        "seconds": seconds,
                    })),
                },
                Some(PlayDone::Error { tick, step, error }) => {
                    let line = error
                        .line
                        .map(|l| format!(" at line {l}"))
                        .unwrap_or_default();
                    let mut message = format!(
                        "play_script failed at tick {tick} (step {step}){line}: {}",
                        error.message
                    );
                    if !error.output.is_empty() {
                        message += &format!("\nprinted: {}", error.output.join("\n"));
                    }
                    ToolOutcome::Error { message }
                }
                None => unreachable!("checked PlayRun::is_done"),
            };
            run.request.respond(outcome);
        }
        if let Some(link) = &self.tools.link {
            self.tools.inbox.extend(link.poll());
        }
    }

    /// The next thing the dev host sent, in order. Everything that arrives
    /// while a `step` or `play_script` call runs waits behind it.
    ///
    /// The dev host sends a change notice before any tool call made after
    /// the change, on the same channel, so a reload is applied before the
    /// tools that follow it are answered.
    pub(crate) fn next_event(&mut self) -> Option<Event> {
        if self.tools.stepping.is_some() || self.tools.playing.is_some() {
            if let Some(index) = self
                .tools
                .inbox
                .iter()
                .position(|event| matches!(event, Event::Shutdown))
            {
                self.tools.stepping = None;
                if let Some(mut run) = self.tools.playing.take() {
                    run.script.release_actions(&mut self.world);
                }
                return self.tools.inbox.remove(index);
            }
            return None;
        }
        self.tools.inbox.pop_front()
    }

    /// Whether the simulation runs until the next round.
    pub(crate) fn pace(&self) -> Pace {
        match &self.tools.stepping {
            Some(run) => Pace::Steps(run.left),
            None if self.tools.paused => Pace::Pause,
            None => Pace::Run,
        }
    }

    /// Reload what changed under the content directory. `paths` are
    /// project paths (`game/...`); others are ignored, and `None` means
    /// none of them was content. The role applies what it takes from the
    /// new `game.ron`, then calls [`Process::reloaded`].
    pub(crate) fn reload(&mut self, paths: &[String]) -> Option<Reload> {
        let changed: Vec<String> = paths
            .iter()
            .filter_map(|path| path.strip_prefix(&self.label))
            .map(str::to_string)
            .collect();
        if changed.is_empty() {
            return None;
        }
        let before = self.world.definitions().settings.clone();
        let report = self.world.reload(self.source.as_ref(), &changed);
        Some(Reload {
            changed,
            before,
            report,
        })
    }

    /// Re-evaluate pending definition deletions if any live blocker has gone,
    /// recording the resulting reload while keeping earlier diagnostics in
    /// `recent_reports`.
    pub(crate) fn recheck_pending_deletions(&mut self) {
        let before = self.world.definitions().settings.clone();
        let Some(report) = self.world.retry_pending_deletions(self.source.as_ref()) else {
            return;
        };
        let reload = Reload {
            changed: Vec::new(),
            before,
            report,
        };
        self.reloaded(reload, Vec::new());
    }

    /// Record and report a reload. `restart` names the settings this role
    /// cannot take live; those the world held back are added to it.
    pub(crate) fn reloaded(&mut self, reload: Reload, mut restart: Vec<String>) {
        let Reload {
            changed,
            before,
            report,
        } = reload;
        let after = &self.world.definitions().settings;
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
        let applied: Vec<&str> = live
            .iter()
            .filter(|(_, changed)| *changed)
            .map(|(name, _)| *name)
            .collect();
        restart.extend(report.restart.iter().cloned());

        let reloaded: Vec<String> = report
            .reloaded
            .iter()
            .map(|r| {
                let removed = if r.removed { " (removed)" } else { "" };
                format!("{:?} `{}`{removed}", r.kind, r.name).to_lowercase()
            })
            .collect();
        let failing: Vec<String> = report.failed.iter().map(|d| self.located(d)).collect();
        self.tools.reloads += 1;
        let number = self.tools.reloads;
        // Reports about a file that has now loaded describe a version that
        // no longer runs.
        self.tools.recent.retain(|recent| {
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
        if let Some(link) = &self.tools.link {
            link.log(LogLevel::Info, summary);
        }
        self.tools.last_reload = Some(json!({
            "reload": number,
            "tick": self.world.tick(),
            "changed": changed.iter().map(|path| format!("{}{path}", self.label)).collect::<Vec<_>>(),
            "reloaded": reloaded,
            "settings_applied": applied,
            "settings_need_restart": restart,
        }));
        self.tools.failing = report.failed;
        // Reports from the reload, so tools answered next see them.
        self.flush();
    }

    /// A report as `game/file:line: message`.
    fn located(&self, report: &Diagnostic) -> String {
        located(&self.label, report)
    }

    /// Answer a tool call on the world, at once or, for `step` and
    /// `run_tests`, when it is done. A tool this process does not implement
    /// is dropped unanswered: "not implemented".
    pub(crate) fn answer(&mut self, request: Request) {
        self.answer_noting(request, "");
    }

    /// [`Process::answer`], with `note` added to the text of a tool that
    /// succeeds at once: what the role did besides.
    pub(crate) fn answer_noting(&mut self, request: Request, note: &str) {
        let result = match request.tool.as_str() {
            "run_tests" => return self.start_tests(request),
            "step" => return self.start_steps(request),
            "play_script" => return self.start_play_script(request),
            tool => self.handle(tool, &request.args),
        };
        match result {
            Some(Ok(mut content)) => {
                if let Some(Content::Text { text }) = content.first_mut() {
                    text.push_str(note);
                }
                request.respond(ToolOutcome::Ok { content });
            }
            Some(Err(message)) => request.respond(ToolOutcome::Error { message }),
            None => {}
        }
    }

    /// Run one tool that answers at once, or `None` for a tool the world
    /// does not answer.
    fn handle(&mut self, tool: &str, args: &Json) -> Option<Result<Vec<Content>, String>> {
        let result = match tool {
            "pause" => {
                self.tools.paused = true;
                Ok(text(format!("paused at tick {}", self.world.tick())))
            }
            "resume" => {
                self.tools.paused = false;
                Ok(text(format!("running from tick {}", self.world.tick())))
            }
            "performance" => Ok(self.performance()),
            "query_entities" => query_entities(&self.world, args),
            "inspect_entity" => inspect_entity(&self.world, args),
            "list_exports" => Ok(text(json!(self.world.exports()).to_string())),
            "set_export" => self.set_export(args),
            "scene_info" => Ok(self.scene_info()),
            "load_scene" => string_arg(args, "scene").and_then(|scene| {
                self.world.load_scene(scene)?;
                self.flush();
                self.recheck_pending_deletions();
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
            "reload_status" => {
                self.recheck_pending_deletions();
                Ok(self.reload_status())
            }
            _ => return None,
        };
        // A tool may have made reports (a scene that failed to build).
        self.flush();
        Some(result)
    }

    /// Pause, and start running the steps a `step` call asks for: as many
    /// per frame or wake as the role's loop fits, answering once all have
    /// run.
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
        self.tools.paused = true;
        self.tools.stepping = Some(StepRun {
            request,
            from: self.world.tick(),
            left: ticks,
            started: Instant::now(),
        });
    }

    /// Pause, compile the Nybl controller script, and start running up to
    /// `ticks` scripted steps spread over frames or wakes.
    fn start_play_script(&mut self, request: Request) {
        let code = match string_arg(&request.args, "code") {
            Ok(code) => code.to_string(),
            Err(message) => return request.respond(ToolOutcome::Error { message }),
        };
        let ticks = match request
            .args
            .get("ticks")
            .and_then(Json::as_u64)
            .filter(|n| (1..=MAX_STEP_TICKS).contains(n))
        {
            Some(ticks) => ticks,
            None => {
                return request.respond(ToolOutcome::Error {
                    message: format!(
                        "`ticks` is required and must be an integer from 1 to {MAX_STEP_TICKS}"
                    ),
                });
            }
        };
        self.tools.paused = true;
        let script = match PlayScript::compile(&self.world, &code) {
            Ok(script) => script,
            Err(failed) => {
                let line = failed
                    .line
                    .map(|l| format!(" at line {l}"))
                    .unwrap_or_default();
                let mut message = format!(
                    "play_script failed to compile at tick {}{line}: {}",
                    self.world.tick(),
                    failed.message
                );
                if !failed.output.is_empty() {
                    message += &format!("\nprinted: {}", failed.output.join("\n"));
                }
                return request.respond(ToolOutcome::Error { message });
            }
        };
        self.tools.playing = Some(PlayRun {
            request,
            script,
            from: self.world.tick(),
            max_ticks: ticks,
            ticks_run: 0,
            started: Instant::now(),
            outcome: None,
        });
    }

    /// Run as many ticks of the active `play_script` as fit within `budget`
    /// (at least one, unless already finished). Calls `before_step` right
    /// before each `World::step` and `after_step` right after it.
    pub(crate) fn run_play_batch(
        &mut self,
        budget: Duration,
        mut before_step: impl FnMut(&World),
        mut after_step: impl FnMut(&mut World),
    ) {
        let started = Instant::now();
        loop {
            let Some(mut run) = self.tools.playing.take() else {
                return;
            };
            if run.is_done() {
                self.tools.playing = Some(run);
                return;
            }
            let step_index = run.ticks_run;
            match run.script.run_tick(&mut self.world, step_index) {
                Ok(PlayTick::Continue) => {
                    before_step(&self.world);
                    self.step();
                    after_step(&mut self.world);
                    run.ticks_run += 1;
                    if run.ticks_run >= run.max_ticks {
                        run.script.release_actions(&mut self.world);
                        run.outcome = Some(PlayDone::Completed);
                        self.tools.playing = Some(run);
                        return;
                    }
                    self.tools.playing = Some(run);
                    if started.elapsed() >= budget {
                        return;
                    }
                }
                Ok(PlayTick::Stop(value)) => {
                    run.script.release_actions(&mut self.world);
                    run.outcome = Some(PlayDone::Stopped(value));
                    self.tools.playing = Some(run);
                    self.flush();
                    return;
                }
                Err(error) => {
                    run.script.release_actions(&mut self.world);
                    run.outcome = Some(PlayDone::Error {
                        tick: self.world.tick(),
                        step: step_index,
                        error,
                    });
                    self.tools.playing = Some(run);
                    self.flush();
                    return;
                }
            }
        }
    }

    fn performance(&self) -> Vec<Content> {
        let figures = |samples: &VecDeque<Duration>| {
            let ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
            let mean = ms.iter().sum::<f64>() / ms.len().max(1) as f64;
            let max = ms.iter().copied().fold(0.0, f64::max);
            json!({ "samples": ms.len(), "mean_ms": round(mean), "max_ms": round(max) })
        };
        let mut out = json!({
            "tick": self.world.tick(),
            "paused": self.tools.paused,
            "entities": self.world.entities().count(),
            "step": figures(&self.tools.step_times),
        });
        // A server draws no frames.
        if self.world.role() != Role::Server {
            let frame = figures(&self.tools.frame_times);
            out["fps"] = json!(
                frame["mean_ms"]
                    .as_f64()
                    .filter(|ms| *ms > 0.0)
                    .map(|ms| round(1000.0 / ms))
            );
            out["frame"] = frame;
        }
        json_text(&out)
    }

    fn scene_info(&self) -> Vec<Content> {
        let defs = self.world.definitions();
        let prefabs: Vec<Json> = defs
            .prefabs
            .values()
            .map(|p| json!({ "name": p.name, "description": p.description, "file": format!("{}{}", self.label, p.file) }))
            .collect();
        let mut out = json!({
            "role": role_name(self.world.role()),
            "scene": self.world.scene_name(),
            "scene_entity": self.world.scene(),
            "root_entity": self.world.root(),
            "start_scene": defs.settings.start_scene,
            "active_camera3d": self.world.active_camera3d(),
            "tick": self.world.tick(),
            "paused": self.tools.paused,
            "players": self.world.players().collect::<Vec<_>>(),
            "prefabs": prefabs,
        });
        if let Some(connection) = &self.tools.connection {
            out["connection"] = json!(connection);
        }
        json_text(&out)
    }

    fn spawn_prefab(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let prefab = string_arg(args, "prefab")?;
        let parent = self.world.scene().unwrap_or(self.world.root());
        let id = self.world.spawn(prefab, Some(parent))?;
        let x = args.get("x").and_then(Json::as_f64);
        let y = args.get("y").and_then(Json::as_f64);
        let z = args.get("z").and_then(Json::as_f64);
        if z.is_some()
            || ((x.is_some() || y.is_some()) && self.world.component(id, "transform3d").is_some())
        {
            self.world.insert_component(id, "transform3d")?;
            let (px, py, pz) = self
                .world
                .field(id, "transform3d", "position")
                .and_then(Value::as_vec3)
                .unwrap_or_default();
            self.world.set_field(
                id,
                "transform3d",
                "position",
                Value::Vec3(x.unwrap_or(px), y.unwrap_or(py), z.unwrap_or(pz)),
            )?;
        } else if x.is_some() || y.is_some() {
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
            Ok(done) => {
                self.flush();
                self.recheck_pending_deletions();
                Ok(json_text(
                    &json!({ "value": done.value, "output": done.output }),
                ))
            }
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
                self.tools.action_edges.iter().rev().find(|(t, a, h, _)| {
                    Some(*t) == tick && Some(a.as_str()) == action && *h == held
                });
            if let Some((.., injected)) = edge {
                traced["input"] = json!(if *injected { "injected" } else { "real" });
            }
        }
        compact(&mut out);
        Ok(text(out.to_string()))
    }

    fn set_export(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        let behaviour = string_arg(args, "behaviour")?;
        let name = string_arg(args, "name")?;
        let value = args.get("value").ok_or("missing `value`")?;
        self.world.set_export(behaviour, name, value)?;
        Ok(text(format!(
            "set {behaviour}.{name} at tick {}",
            self.world.tick()
        )))
    }

    fn snapshot_world(&mut self, args: &Json) -> Result<Vec<Content>, String> {
        self.tools.snapshots_taken += 1;
        let name = match args.get("name").and_then(Json::as_str) {
            Some(name) => name.to_string(),
            None => format!("s{}", self.tools.snapshots_taken),
        };
        let snapshot = self.world.snapshot();
        let snapshots = &mut self.tools.snapshots;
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
        let snapshots = &self.tools.snapshots;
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
            format!("snapshot `{name}` was not restored, and the world is unchanged: {why}")
        })?;
        let name = name.clone();
        self.flush();
        self.recheck_pending_deletions();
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
            .map(|(name, def)| {
                let mut out = record(def);
                if def.replicated {
                    out["replicated"] = json!(true);
                }
                (name.clone(), out)
            })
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
                    "side": def.side,
                    "components": def.components,
                    "exports": def.exports,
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
            "play_script_api": api(PLAY_SCRIPT_API),
        });
        compact(&mut out);
        text(out.to_string())
    }

    fn reload_status(&self) -> Vec<Content> {
        let failing: Vec<String> = self.tools.failures().map(|d| self.located(d)).collect();
        let recent: Vec<String> = self
            .tools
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
            "reloads": self.tools.reloads,
            "last_reload": self.tools.last_reload,
            "failing": failing,
            "recent_reports": recent,
        }))
    }

    /// Run the game's tests on a thread of their own; the answer goes back
    /// from a later frame, when they are done.
    #[cfg(not(target_arch = "wasm32"))]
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
            Ok(running) => self.tools.tests.push((request, running)),
            Err(e) => request.respond(ToolOutcome::Error {
                message: format!("cannot start the test thread: {e}"),
            }),
        }
    }

    /// Run the game's tests now and answer: a page has no threads, so the
    /// game waits for them.
    #[cfg(target_arch = "wasm32")]
    fn start_tests(&mut self, request: Request) {
        let filter = request.args.get("filter").and_then(Json::as_str);
        let report = mycelium_core::run_tests(self.source.as_ref(), filter);
        let content = test_report(&self.label, &report);
        request.respond(ToolOutcome::Ok { content });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish_tests(&mut self) {
        let (done, running) = std::mem::take(&mut self.tools.tests)
            .into_iter()
            .partition(|(_, run)| run.is_finished());
        self.tools.tests = running;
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

/// A page's content: the dev host sends the game's files on the channel,
/// as a page cannot read them.
#[cfg(target_arch = "wasm32")]
impl Process {
    /// Join the dev host a page connected to: `link` is the channel, and
    /// `files` the source the world was loaded from, which the host's
    /// changes go to.
    pub(crate) fn attach(
        &mut self,
        link: EditorLink,
        files: std::sync::Arc<mycelium_core::MemorySource>,
    ) {
        self.tools.link = Some(link);
        self.tools.files = Some(files);
    }

    /// Take the files the dev host sent ahead of the notice that they
    /// changed, so that the reload reads them.
    pub(crate) fn take_content(&mut self, files: Vec<mycelium_editor::ContentFile>) {
        let Some(held) = &mut self.tools.files else {
            return;
        };
        // Let go of the source the world runs from, so that the files
        // change in place rather than in a copy.
        self.source = std::sync::Arc::new(mycelium_core::MemorySource::new());
        let problems = put_files(std::sync::Arc::make_mut(held), &self.label, files);
        self.source = held.clone();
        self.reports.extend(problems);
    }
}

/// Put files the dev host sent a page into `source`: their bytes, or gone.
/// Paths are project paths; those outside the content directory, which
/// `label` names, are not the game's. A file that cannot be decoded is left
/// as it was and reported.
#[cfg(target_arch = "wasm32")]
pub(crate) fn put_files(
    source: &mut mycelium_core::MemorySource,
    label: &str,
    files: Vec<mycelium_editor::ContentFile>,
) -> Vec<Diagnostic> {
    use base64::Engine as _;

    let mut problems = Vec::new();
    for file in files {
        let Some(path) = file.path.strip_prefix(label) else {
            continue;
        };
        let Some(data) = file.data else {
            source.remove(path);
            continue;
        };
        match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(bytes) => source.insert(path, bytes),
            Err(error) => problems.push(Diagnostic {
                kind: DiagnosticKind::Content,
                file: path.to_string(),
                line: None,
                message: format!(
                    "the dev host sent this file as base64 that does not decode: {error}"
                ),
            }),
        }
    }
    problems
}

fn query_entities(world: &World, args: &Json) -> Result<Vec<Content>, String> {
    let component = args.get("component").and_then(Json::as_str);
    let prefab = args.get("prefab").and_then(Json::as_str);
    let name = args.get("name").and_then(Json::as_str);
    let limit = args.get("limit").and_then(Json::as_u64).unwrap_or(100) as usize;
    let matches: Vec<Json> = world
        .entities()
        .filter_map(|id| world.entity_info(id))
        .filter(|info| component.is_none_or(|c| info.components.contains_key(c)))
        .filter(|info| {
            prefab.is_none_or(|p| info.prefab.as_deref().is_some_and(|name| name.contains(p)))
        })
        .filter(|info| {
            name.is_none_or(|n| info.name.as_deref().is_some_and(|en| en.contains(n)))
        })
        .map(|info| {
            json!({
                "id": info.id,
                "name": info.name,
                "visible": info.visible,
                "enabled": info.enabled,
                "persistent": info.persistent,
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
    let has_3d = [
        "mesh3d",
        "camera3d",
        "directional_light3d",
        "light3d",
        "environment3d",
        "dynamic_gi_volume3d",
        "fog_volume3d",
        "mist3d",
        "planar_reflector3d",
        "reflection_probe3d",
        "collider3d",
        "walk_surface",
        "material_override",
        "particles3d",
        "audio_listener",
        "audio_source3d",
    ]
    .iter()
    .any(|kind| world.component(id, kind).is_some())
        || std::iter::successors(Some(id), |ancestor| world.parent(*ancestor))
            .any(|ancestor| world.component(ancestor, "transform3d").is_some());
    if has_3d {
        let matrix = world.world_transform3d(id);
        let p = matrix.w_axis;
        entity["world_transform3d"] = json!({
            "position": { "x": p.x, "y": p.y, "z": p.z },
            "matrix": matrix.to_cols_array_2d(),
        });
    }
    Ok(json_text(&entity))
}

pub(crate) fn string_arg<'a>(args: &'a Json, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("`{name}` is required and must be a string"))
}

pub(crate) fn text(text: String) -> Vec<Content> {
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

/// The role as the control channel and the tools name it.
pub(crate) fn role_name(role: Role) -> &'static str {
    match role {
        Role::Standalone => "standalone",
        Role::Server => "server",
        Role::Client => "client",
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
        Value::Vec3(x, y, z) => format!("({x:?}, {y:?}, {z:?})"),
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
/// preserve declared defaults and both sides of a traced change.
fn compact(value: &mut Json) {
    match value {
        Json::Object(map) => {
            for item in map.values_mut() {
                compact(item);
            }
            map.retain(|key, item| match item {
                _ if matches!(key.as_str(), "old" | "new" | "default") => true,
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
