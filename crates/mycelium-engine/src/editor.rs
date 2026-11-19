//! Editor builds only: the control channel to the dev host and the
//! game-side tools it forwards (`mycelium_protocol::game_tools`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use base64::Engine as _;
use mycelium_client::{Ctx, Stepping};
use mycelium_core::{Diagnostic, DiagnosticKind, EntityId, Value, World};
use mycelium_editor::{Content, EditorLink, Event, LogLevel, Severity, ToolOutcome};
use serde_json::{Value as Json, json};

use crate::{Game, seams};

/// Frames and steps the performance figures cover.
const SAMPLES: usize = 120;
/// Most ticks one `step` call may ask for.
const MAX_STEP_TICKS: u64 = 10_000;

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
}

impl Editor {
    pub(crate) fn stepped(&mut self, took: Duration) {
        push_sample(&mut self.step_times, took);
    }

    /// Send a report to the dev host's logs.
    pub(crate) fn send_report(&self, label: &str, report: Diagnostic) {
        let Some(link) = &self.link else { return };
        let severity = match report.kind {
            DiagnosticKind::Log => return link.log(LogLevel::Info, report.message),
            DiagnosticKind::EventDropped => Severity::Warning,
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
    /// Per frame, stepping or not: answer the dev host and decide whether
    /// the simulation runs.
    pub(crate) fn editor_frame(&mut self, ctx: &mut Ctx<'_>) -> Stepping {
        let now = Instant::now();
        if let Some(last) = self.editor.last_frame.replace(now) {
            push_sample(&mut self.editor.frame_times, now - last);
        }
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
                Event::Request(request) => {
                    if let Some(outcome) = self.handle(&request.tool, &request.args, ctx) {
                        request.respond(outcome);
                    }
                    // Dropped unanswered: "not implemented".
                }
                Event::FilesChanged(paths) => {
                    let changed: Vec<String> = paths
                        .iter()
                        .filter_map(|path| path.strip_prefix(&self.label))
                        .map(str::to_string)
                        .collect();
                    if !changed.is_empty() {
                        self.drawing.forget_textures(&changed);
                        seams::reload(&mut self.world, self.source.as_ref(), &changed);
                    }
                }
            }
        }

        match std::mem::take(&mut self.editor.steps) {
            0 if self.editor.paused => Stepping::Pause,
            0 => Stepping::Run,
            n => Stepping::Steps(n),
        }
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
            _ => return None,
        };
        // A tool may have made reports (a scene that failed to build).
        self.flush();
        Some(match result {
            Ok(content) => ToolOutcome::Ok { content },
            Err(message) => ToolOutcome::Error { message },
        })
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
        if !self.bindings.actions.contains_key(action) {
            let known: Vec<&str> = self.bindings.actions.keys().map(String::as_str).collect();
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
    let id = args
        .get("entity")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .map(EntityId)
        .ok_or("`entity` must be an entity id")?;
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
