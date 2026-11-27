//! Live scripted play: a Nybl controller compiled once and called before each
//! fixed step to read the live world and choose input actions.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use nybl::parser::StmtKind;
use nybl::{NyblError, NyblHost, NyblInstance, PreparedEntry, Stmt, Value as Nv};
use serde_json::Value as Json;

use crate::eval::EvalError;
use crate::script::{self, Budget, Failure, HOST_API, HostFunction};
use crate::value::PlayerId;
use crate::world::World;

/// Internal entry-point name wrapping the user's per-tick controller snippet.
const PLAY_TICK_ENTRY: &str = "__mycelium_play_tick__";

/// Fatal sentinel message used by `stop(value?)` to unwind out of the tick
/// immediately without being caught by `try_call`.
const STOP_SENTINEL: &str = "__mycelium_play_stop__";

/// What a `play_script` controller can call on top of the read-only host API.
pub const PLAY_SCRIPT_API: &[HostFunction] = &[
    HostFunction {
        name: "set_action",
        signature: "set_action(action, held, value?, player?)",
        description: "Set an input action declared in game.ron before this step. `value` is its analog value from 0 to 1 (defaults to 1 when held, 0 when not). `player` defaults to 1. Any action left held is released when `play_script` ends.",
    },
    HostFunction {
        name: "stop",
        signature: "stop(value?)",
        description: "Stop the `play_script` run immediately without advancing this step, returning `value` (or null) as the tool's `result`.",
    },
];

/// Outcome of running one tick of a [`PlayScript`] controller before `World::step`.
#[derive(Clone, Debug, PartialEq)]
pub enum PlayTick {
    /// Continue and advance the simulation by one fixed step.
    Continue,
    /// The script called `stop(value?)`: do not advance this step and end the run.
    Stop(Json),
}

/// A compiled live controller script run before each fixed step of a [`World`].
pub struct PlayScript {
    instance: NyblInstance,
    entry: PreparedEntry,
    /// `(player, action)` pairs modified by the script via `set_action`.
    touched_actions: BTreeSet<(PlayerId, String)>,
    /// Lines printed by `print(...)` across all ticks of this run.
    output: Vec<String>,
    /// Accumulated byte length of printed output across all ticks.
    output_bytes: usize,
}

impl PlayScript {
    /// Parse and load `source` once against `world`'s definitions and modules.
    ///
    /// Leading `use` statements are hoisted to the top level so modules resolve
    /// once at compile time while preserving 1-to-1 line numbers for the body.
    pub fn compile(world: &World, source: &str) -> Result<Self, EvalError> {
        let statements = nybl::parse(source)
            .map_err(|error| eval_error(&Failure::from_nybl(&error), Vec::new()))?;
        let wrapped = wrap_source(source, &statements);
        let instance = script::load_functions(&world.defs, &wrapped)
            .map_err(|failure| eval_error(&failure, Vec::new()))?;
        let entry = instance
            .prepare_entry(PLAY_TICK_ENTRY)
            .map_err(|error| eval_error(&Failure::from_nybl(&error), Vec::new()))?;
        Ok(Self {
            instance,
            entry,
            touched_actions: BTreeSet::new(),
            output: Vec::new(),
            output_bytes: 0,
        })
    }

    /// Run one controller tick before `world.step()`, with `step` bound to
    /// `step_index` (0-based within this run).
    pub fn run_tick(&mut self, world: &mut World, step_index: u64) -> Result<PlayTick, EvalError> {
        let budget = Budget::new(&world.defs.settings, 0);
        let mut host = PlayHost {
            world,
            touched_actions: &mut self.touched_actions,
            output: &mut self.output,
            output_bytes: &mut self.output_bytes,
            budget,
            stopped: None,
        };
        let step_arg = Nv::Int(i64::try_from(step_index).unwrap_or(i64::MAX));
        let result = self
            .instance
            .call_prepared(&self.entry, &[step_arg], &mut host);
        if let Some(value) = host.stopped.take() {
            return Ok(PlayTick::Stop(value));
        }
        match result {
            Ok(_) => Ok(PlayTick::Continue),
            Err(error) => Err(eval_error(&Failure::from_nybl(&error), self.output.clone())),
        }
    }

    /// Release any input actions left held by this script, so inputs do not
    /// stay stuck after the run finishes, stops early, or errors.
    pub fn release_actions(&mut self, world: &mut World) {
        for (player, action) in std::mem::take(&mut self.touched_actions) {
            world.release_script_action(player, &action);
        }
    }

    /// Output lines printed so far.
    pub fn output(&self) -> &[String] {
        &self.output
    }

    /// Take the accumulated printed output lines.
    pub fn take_output(&mut self) -> Vec<String> {
        self.output_bytes = 0;
        std::mem::take(&mut self.output)
    }
}

fn eval_error(failure: &Failure, output: Vec<String>) -> EvalError {
    EvalError {
        line: failure.line.filter(|line| *line > 0),
        message: match failure.module.as_str() {
            "" => failure.message.clone(),
            module => format!("in module `{module}`: {}", failure.message),
        },
        output,
    }
}

/// Wrap `source` in `pub fn __mycelium_play_tick__(step) { ... }`, hoisting
/// leading `use` statements to the top level when they sit on earlier lines,
/// while keeping every user statement on its original 1-based line number.
fn wrap_source(source: &str, statements: &[Stmt]) -> String {
    let leading_uses = statements
        .iter()
        .take_while(|stmt| matches!(stmt.kind, StmtKind::Use { .. }))
        .count();
    if leading_uses == 0 {
        return format!("pub fn {PLAY_TICK_ENTRY}(step) {{{source}\n}}");
    }
    if leading_uses == statements.len() {
        return format!("{source}\npub fn {PLAY_TICK_ENTRY}(step) {{}}\n");
    }
    let last_use_line = statements[leading_uses - 1].line;
    let body_stmt = &statements[leading_uses];
    if body_stmt.line > last_use_line
        && let Some(offset) = line_start_offset(source, body_stmt.line)
        && body_stmt
            .column
            .is_some_and(|col| starts_clean_line(&source[offset..], col.get()))
    {
        let (imports, body) = source.split_at(offset);
        return format!("{imports}pub fn {PLAY_TICK_ENTRY}(step) {{{body}\n}}");
    }
    format!("pub fn {PLAY_TICK_ENTRY}(step) {{{source}\n}}")
}

/// Byte offset of the start of 1-based `target_line` in `source`.
fn line_start_offset(source: &str, target_line: u32) -> Option<usize> {
    if target_line <= 1 {
        return Some(0);
    }
    let mut line = 1u32;
    for (index, byte) in source.bytes().enumerate() {
        if byte == b'\n' {
            line += 1;
            if line == target_line {
                return Some(index + 1);
            }
        }
    }
    None
}

/// Whether everything on the first line of `rest` before 1-based `column` is
/// whitespace (so splitting at the start of the line won't cut a multi-line
/// `use` statement that ended earlier on the same line).
fn starts_clean_line(rest: &str, column: u32) -> bool {
    let count = column.saturating_sub(1) as usize;
    rest.chars()
        .take(count)
        .all(|ch| ch != '\n' && ch.is_whitespace())
}

struct PlayHost<'a> {
    world: &'a mut World,
    touched_actions: &'a mut BTreeSet<(PlayerId, String)>,
    output: &'a mut Vec<String>,
    output_bytes: &'a mut usize,
    budget: Budget,
    stopped: Option<Json>,
}

impl PlayHost<'_> {
    fn play_call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        let function = PLAY_SCRIPT_API.iter().find(|f| f.name == name)?;
        let usage = || NyblError::runtime(format!("usage: {}", function.signature), line);
        let number = |value: &Nv| match value {
            Nv::Number(value) => Some(*value),
            Nv::Int(value) => Some(*value as f64),
            _ => None,
        };
        Some(match (name, args) {
            ("stop", []) | ("stop", [_]) => {
                self.stopped = Some(args.first().map_or(Json::Null, script::to_json));
                Err(NyblError::fatal(STOP_SENTINEL, line))
            }
            ("set_action", [Nv::Str(action), Nv::Bool(held), rest @ ..]) if rest.len() <= 2 => {
                let value = match rest.first() {
                    Some(value) => number(value).filter(|value| value.is_finite()),
                    None => Some(f64::from(u8::from(*held))),
                };
                let player = match rest.get(1) {
                    Some(Nv::Int(player)) => u32::try_from(*player).ok().map(PlayerId),
                    Some(_) => None,
                    None => Some(PlayerId(1)),
                };
                let declared = self
                    .world
                    .defs
                    .settings
                    .actions
                    .contains_key(action.as_str());
                match (declared, value, player) {
                    (false, ..) => Err(NyblError::runtime(
                        format!("unknown action `{action}`: add it to `actions` in game.ron"),
                        line,
                    )),
                    (true, Some(value), Some(player)) => self
                        .world
                        .set_player_action(player, action.as_str(), *held, value)
                        .map(|()| {
                            self.touched_actions.insert((player, action.to_string()));
                            Nv::None
                        })
                        .map_err(|problem| NyblError::runtime(problem, line)),
                    _ => Err(usage()),
                }
            }
            _ => Err(usage()),
        })
    }
}

impl NyblHost for PlayHost<'_> {
    fn call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        if let Some(why) = self.budget.exceeded() {
            return Some(Err(NyblError::fatal(why, line)));
        }
        if let Some(result) = self.play_call(name, args, line) {
            return Some(result);
        }
        if script::changes_the_world(name) {
            return Some(Err(NyblError::fatal(
                format!(
                    "`{name}` is refused in `play_script`: a play script only reads the world and drives input with `set_action`"
                ),
                line,
            )));
        }
        let world = &mut *self.world;
        let (result, requests) = script::call_outside(
            &world.defs,
            &world.state,
            &world.caches,
            &world.scripts,
            world.role,
            name,
            args,
            line,
            self.budget.steps(),
        );
        let result = result?;
        self.budget.set_steps(requests.steps);
        if result.is_ok() {
            for message in world.carry_out(requests, "") {
                self.on_print(&message);
            }
            if let Some(error) = self.print_error(line) {
                return Some(Err(error));
            }
        }
        Some(result)
    }

    fn on_print(&mut self, message: &str) {
        let next = self.output_bytes.saturating_add(message.len());
        self.budget.queue(message.len());
        if next > script::MAX_QUEUED {
            *self.output_bytes = next;
            return;
        }
        if self.budget.exceeded().is_none() {
            *self.output_bytes = next;
            self.output.push(message.to_string());
        }
    }

    fn print_error(&self, line: u32) -> Option<NyblError> {
        if *self.output_bytes > script::MAX_QUEUED {
            return Some(NyblError::fatal(
                format!(
                    "play_script queued more than {} MiB of printed text",
                    script::MAX_QUEUED / (1024 * 1024)
                ),
                line,
            ));
        }
        self.budget
            .exceeded()
            .map(|why| NyblError::fatal(why, line))
    }

    fn on_tick(&mut self) -> Result<(), NyblError> {
        self.budget.tick();
        match self.budget.exceeded() {
            Some(why) => Err(NyblError::fatal(why, 0)),
            None => Ok(()),
        }
    }

    fn function_hint(&self) -> &str {
        static HINT: OnceLock<String> = OnceLock::new();
        HINT.get_or_init(|| {
            let names: Vec<&str> = PLAY_SCRIPT_API
                .iter()
                .map(|function| function.name)
                .chain(
                    HOST_API
                        .iter()
                        .map(|function| function.name)
                        .filter(|name| {
                            !script::changes_the_world(name)
                                && !matches!(
                                    *name,
                                    "components" | "side" | "export_var" | "get_var"
                                )
                        }),
                )
                .collect();
            format!("a play_script can call: {}", names.join(", "))
        })
    }

    fn resolve_module(&mut self, name: &str) -> Option<Result<String, NyblError>> {
        script::module_source(&self.world.defs, name).map(Ok)
    }
}
