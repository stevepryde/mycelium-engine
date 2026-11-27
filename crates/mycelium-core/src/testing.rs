//! Game tests: `<name>.test.nybl` files, run headless.
//!
//! Each `pub fn test_<name>()` runs in a world of its own, made new for it
//! from the game's content and holding nothing but the bare root entity
//! until the test puts something in (or calls `boot_game()` to boot the
//! configured `root` prefab and `start_scene` like a standalone launch). The
//! test drives that world through the test host API: the host API a handler
//! has, with every request carried out at once, plus booting, stepping,
//! input, the seed and assertions.
//!
//! A test function is not in its world's group of scripts, so that a
//! handler it runs with `step` starts with limits of its own. Its nesting
//! budget therefore comes on top of the one a game's scripts share, and
//! tests need about twice a game's native stack: run them on a thread with
//! at least 2 MiB.

use std::collections::BTreeMap;

use nybl::value::values_equal;
use nybl::{NyblError, NyblHost, Value as Nv};
use serde::Serialize;
use serde_json::Value as Json;

use crate::defs::check_name;
use crate::diagnostics::{Diagnostic, DiagnosticKind};
use crate::script::{self, Budget, Failure, HOST_API, HostFunction};
use crate::source::ContentSource;
use crate::value::PlayerId;
use crate::wiring;
use crate::world::World;

/// The seed every test's world starts from. A test changes it with
/// `seed(n)`.
const TEST_SEED: u64 = 1;

/// Most steps one `step(n)` call may take, so that a mistyped count ends
/// in a failed test and not a runner that never returns.
const MAX_STEPS: i64 = 100_000;

/// What a test can call on top of [`HOST_API`].
pub const TEST_API: &[HostFunction] = &[
    HostFunction {
        name: "boot_game",
        signature: "boot_game()",
        description: "Boot the configured game as a standalone launch does: build the `root` prefab on `root()`, load `start_scene`, and queue their startup events. Call before spawning entities or loading a scene.",
    },
    HostFunction {
        name: "step",
        signature: "step(n?)",
        description: "Advance the world by n fixed steps; one when n is left out.",
    },
    HostFunction {
        name: "set_action",
        signature: "set_action(action, held, value?, player?)",
        description: "Set an input action declared in game.ron, as the client does before a step. `value` is its analog value, from 0 to 1: 1 when held and 0 when not, if left out. `player` is whose action it is: the local player, 1, if left out.",
    },
    HostFunction {
        name: "join_player",
        signature: "join_player() -> Int",
        description: "Add a player, as a connection to a server does. Returns its number: the lowest that is free. The world of a test starts with the local player, 1.",
    },
    HostFunction {
        name: "leave_player",
        signature: "leave_player(player)",
        description: "Remove a player, as a closed connection does: the actions it holds are released first.",
    },
    HostFunction {
        name: "seed",
        signature: "seed(n)",
        description: "Restart the world's random stream from seed n. Every test starts from seed 1.",
    },
    HostFunction {
        name: "assert",
        signature: "assert(condition, message?)",
        description: "Fail the test unless `condition` is true.",
    },
    HostFunction {
        name: "assert_eq",
        signature: "assert_eq(actual, expected)",
        description: "Fail the test unless the two values are equal: as `==` has it, and a component or vector also equals a map of the same fields and values. The failure names the field that differs.",
    },
    HostFunction {
        name: "assert_near",
        signature: "assert_near(actual, expected, tolerance)",
        description: "As assert_eq, with two numbers equal when they are within `tolerance` of each other: for two numbers, vectors, components, maps or lists.",
    },
];

/// What a run of game tests came to.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestReport {
    /// Every test that ran, by file and then in the order the file declares
    /// them.
    pub tests: Vec<TestResult>,
    /// The test files that could not be run, each with why.
    pub problems: Vec<Diagnostic>,
    /// What loading the game's content reported: the same for every test,
    /// so it is given once. Empty when no test ran.
    pub content: Vec<Diagnostic>,
}

/// One test function's run.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestResult {
    /// `<file name>::<function>`: `paddle::test_moves_up` for
    /// `test_moves_up` in `paddle.test.nybl`.
    pub name: String,
    pub file: String,
    /// The line the test function is declared on.
    pub line: u32,
    pub passed: bool,
    /// Why it did not pass.
    pub failure: Option<TestFailure>,
    /// What the test's world reported while it ran, and what the test
    /// printed.
    pub diagnostics: Vec<Diagnostic>,
}

/// Why a test did not pass: an assertion that did not hold, or an error.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestFailure {
    /// The file the failing line is in: the test file, or a module.
    pub file: String,
    pub line: Option<u32>,
    pub message: String,
    /// What an assertion expected, as plain JSON; `None` for an error.
    pub expected: Option<Json>,
    /// What the assertion found.
    pub actual: Option<Json>,
}

/// The test name of a content path: `paddle` for `ai/paddle.test.nybl`.
pub(crate) fn test_name(path: &str) -> Option<&str> {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".test.nybl")
}

/// Run a game's tests: every `pub fn test_*` in every `<name>.test.nybl`,
/// or only those whose name, as `<file name>::<function>`, contains
/// `filter`.
///
/// Each test runs in a new world loaded from `source`. A test that fails
/// or errors is reported and the rest still run.
pub fn run_tests(source: &dyn ContentSource, filter: Option<&str>) -> TestReport {
    let mut report = TestReport {
        tests: Vec::new(),
        problems: Vec::new(),
        content: Vec::new(),
    };
    let mut paths = match source.list() {
        Ok(paths) => paths,
        Err(problem) => {
            report.problems.push(Diagnostic::content("", None, problem));
            return report;
        }
    };
    paths.sort();
    let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
    let mut loaded = false;
    for path in &paths {
        let Some(name) = test_name(path) else {
            continue;
        };
        let problem = match (check_name(name), seen.get(name)) {
            (Err(problem), _) => Some(problem),
            (Ok(()), Some(first)) => Some(format!(
                "`{name}` is already defined by {first}; names are unique across the whole game"
            )),
            (Ok(()), None) => None,
        };
        if let Some(problem) = problem {
            report
                .problems
                .push(Diagnostic::content(path, None, problem));
            continue;
        }
        seen.insert(name, path);
        let file = TestFile { source, path, name };
        if let Err(problems) = file.run(filter, &mut report, &mut loaded) {
            report.problems.extend(problems);
        }
    }
    report
}

/// One test file being run.
struct TestFile<'a> {
    source: &'a dyn ContentSource,
    path: &'a str,
    name: &'a str,
}

impl TestFile<'_> {
    /// Run the file's tests that `filter` picks, adding each to `report`.
    /// Returns why the file cannot be run, if it cannot.
    fn run(
        &self,
        filter: Option<&str>,
        report: &mut TestReport,
        loaded: &mut bool,
    ) -> Result<(), Vec<Diagnostic>> {
        let at = |line: Option<u32>, message: String| Diagnostic::content(self.path, line, message);
        let bytes = self
            .source
            .read(self.path)
            .map_err(|problem| vec![at(None, problem)])?;
        let text = String::from_utf8(bytes)
            .map_err(|_| vec![at(None, "the file is not UTF-8 text".to_string())])?;
        let statements = nybl::parse(&text).map_err(|error| {
            let failure = Failure::from_nybl(&error);
            vec![at(failure.line, failure.message)]
        })?;
        let mut problems = Vec::new();
        let stray = script::top_level_statements(
            &statements,
            "a test file",
            "every test starts from nothing",
            "put it inside a test function",
        );
        for (line, message) in stray {
            problems.push(at(Some(line), message));
        }
        let mut tests: Vec<(u32, String)> = Vec::new();
        for (function, line) in wiring::public_functions(&statements) {
            if function.starts_with("test_") {
                tests.push((line, function));
            } else {
                problems.push(at(
                    Some(line),
                    format!(
                        "`pub fn {function}` is not a test: a test is named `test_<name>`. Drop `pub` from a helper function"
                    ),
                ));
            }
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        tests.sort();

        for (line, function) in tests {
            let name = format!("{}::{function}", self.name);
            if filter.is_some_and(|filter| !name.contains(filter)) {
                continue;
            }
            let mut world = World::new(TEST_SEED);
            world.load_content(self.source, false);
            let loading = world.drain_diagnostics();
            if !std::mem::replace(loaded, true) {
                report.content = loading;
            }
            // The file as a whole failing to load is the file's problem,
            // not each test's.
            let mut instance = script::load_functions(&world.defs, &text)
                .map_err(|failure| vec![self.located(&world, &failure)])?;
            let budget = Budget::new(&world.defs.settings, 0);
            let mut host = TestHost {
                world: &mut world,
                file: self.path,
                compared: None,
                budget,
            };
            let result = instance.call(&function, &[], &mut host);
            let compared = host.compared.take();
            let failure = result.err().map(|error| {
                let located = self.located(&world, &Failure::from_nybl(&error));
                let (expected, actual) = compared.unzip();
                TestFailure {
                    file: located.file,
                    line: located.line,
                    message: located.message,
                    expected,
                    actual,
                }
            });
            report.tests.push(TestResult {
                name,
                file: self.path.to_string(),
                line,
                passed: failure.is_none(),
                failure,
                diagnostics: world.drain_diagnostics(),
            });
        }
        Ok(())
    }

    /// A failure with the file its line is in: this file, or the module it
    /// happened in.
    fn located(&self, world: &World, failure: &Failure) -> Diagnostic {
        let file = match world.defs.modules.get(&failure.module) {
            Some(module) => module.file.as_str(),
            None => self.path,
        };
        Diagnostic::content(file, failure.line, failure.message.as_str())
    }
}

/// What a test function can reach: its world, to drive as well as read.
struct TestHost<'a> {
    world: &'a mut World,
    /// The test file, for what the test prints and for requests that
    /// cannot be carried out.
    file: &'a str,
    /// What the assertion that failed compared: expected, then actual.
    compared: Option<(Json, Json)>,
    /// What the test function has used, with the answers to its asks. The
    /// handlers that run inside `step` are calls of their own.
    budget: Budget,
}

impl TestHost<'_> {
    /// Serve one of the functions only a test has. `None` for any other.
    fn test_call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        let function = TEST_API.iter().find(|function| function.name == name)?;
        let usage = || NyblError::runtime(format!("usage: {}", function.signature), line);
        let number = |value: &Nv| match value {
            Nv::Number(value) => Some(*value),
            Nv::Int(value) => Some(*value as f64),
            _ => None,
        };
        // A failed assertion is fatal, so that the test cannot catch it and
        // pass.
        let mut fail = |message: String, expected: Json, actual: Json| {
            self.compared = Some((expected, actual));
            Err(NyblError::fatal(message, line))
        };
        Some(match (name, args) {
            ("boot_game", []) => self
                .world
                .boot_project()
                .map(|()| Nv::None)
                .map_err(|problem| NyblError::runtime(problem, line)),
            ("step", []) => {
                self.world.step();
                Ok(Nv::None)
            }
            ("step", [Nv::Int(steps)]) if (1..=MAX_STEPS).contains(steps) => {
                for _ in 0..*steps {
                    self.world.step();
                }
                Ok(Nv::None)
            }
            ("step", [Nv::Int(_)]) => Err(NyblError::runtime(
                format!("step(n) takes between 1 and {MAX_STEPS} steps"),
                line,
            )),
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
                        .map(|()| Nv::None)
                        .map_err(|problem| NyblError::runtime(problem, line)),
                    _ => Err(usage()),
                }
            }
            ("join_player", []) => self
                .world
                .join_player()
                .map(|player| Nv::Int(i64::from(player.0)))
                .map_err(|problem| NyblError::runtime(problem, line)),
            ("leave_player", [Nv::Int(player)]) => {
                let left = u32::try_from(*player)
                    .is_ok_and(|player| self.world.leave_player(PlayerId(player)));
                match left {
                    true => Ok(Nv::None),
                    false => Err(NyblError::runtime(
                        format!("leave_player: there is no player {player}"),
                        line,
                    )),
                }
            }
            ("seed", [Nv::Int(seed)]) => {
                self.world.state.rng = *seed as u64;
                Ok(Nv::None)
            }
            ("assert", [Nv::Bool(true)] | [Nv::Bool(true), Nv::Str(_)]) => Ok(Nv::None),
            ("assert", [found] | [found, Nv::Str(_)]) => {
                let message = match args.get(1) {
                    Some(Nv::Str(message)) => format!("assertion failed: {message}"),
                    _ => "assertion failed".to_string(),
                };
                fail(message, Json::Bool(true), script::to_json(found))
            }
            ("assert_eq", [actual, expected]) => match difference(actual, expected, None) {
                None => Ok(Nv::None),
                Some(difference) => fail(
                    difference.message("assert_eq", ""),
                    script::to_json(expected),
                    script::to_json(actual),
                ),
            },
            ("assert_near", [actual, expected, tolerance]) => {
                // Two numbers, or two values made of them.
                let comparable = match (number(actual), number(expected)) {
                    (None, None) => [actual, expected]
                        .iter()
                        .all(|value| matches!(value, Nv::Struct(_) | Nv::Dict(_) | Nv::Array(_))),
                    (found, wanted) => found.is_some() && wanted.is_some(),
                };
                let (true, Some(within)) = (comparable, number(tolerance)) else {
                    return Some(Err(usage()));
                };
                match difference(actual, expected, Some(within)) {
                    None => Ok(Nv::None),
                    Some(difference) => fail(
                        difference
                            .message("assert_near", &format!(" within {}", tolerance.inspect())),
                        script::to_json(expected),
                        script::to_json(actual),
                    ),
                }
            }
            _ => Err(usage()),
        })
    }
}

/// The first place two compared values differ.
struct Difference {
    /// The way to it from the values compared: `position.y`, `tags[2]`.
    /// Empty when the values themselves differ.
    path: String,
    /// What was expected there, as Nybl shows it; `None` when the expected
    /// value has no such field.
    expected: Option<String>,
    /// What was found there; `None` when the actual value has no such field.
    actual: Option<String>,
}

impl Difference {
    /// The failure message of the assertion `what`. `within` is put after
    /// the expected value: the tolerance of `assert_near`.
    fn message(&self, what: &str, within: &str) -> String {
        let at = match self.path.trim_start_matches('.') {
            "" => String::new(),
            path => format!(" at `{path}`"),
        };
        let expected = match &self.expected {
            Some(expected) => format!("{expected}{within}"),
            None => "no such field".to_string(),
        };
        let actual = self.actual.as_deref().unwrap_or("no such field");
        format!("{what} failed{at}: expected {expected}, found {actual}")
    }
}

/// Where what a test found first differs from what it expected, if it
/// does. Values are equal as `==` has them, except that a record (a
/// component, a payload, a Vec2) also equals a map with the same fields,
/// which is how a test writes one down, and that with a `tolerance` two
/// numbers are equal when they are that close.
fn difference(actual: &Nv, expected: &Nv, tolerance: Option<f64>) -> Option<Difference> {
    let differ = |equal: bool| {
        (!equal).then(|| Difference {
            path: String::new(),
            expected: Some(expected.inspect()),
            actual: Some(actual.inspect()),
        })
    };
    let below = |step: String, difference: Option<Difference>| {
        difference.map(|mut difference| {
            difference.path.insert_str(0, &step);
            difference
        })
    };
    let number = |value: &Nv| match value {
        Nv::Number(value) => Some(*value),
        Nv::Int(value) => Some(*value as f64),
        _ => None,
    };
    match (actual, expected) {
        (Nv::Array(found), Nv::Array(wanted)) if found.len() == wanted.len() => {
            let mut items = found.iter().zip(wanted.iter()).enumerate();
            items.find_map(|(index, (found, wanted))| {
                below(format!("[{index}]"), difference(found, wanted, tolerance))
            })
        }
        // Two records of different types are different values.
        (Nv::Struct(found), Nv::Struct(wanted))
            if (found.module_path(), found.type_name())
                != (wanted.module_path(), wanted.type_name()) =>
        {
            differ(false)
        }
        (Nv::Struct(_) | Nv::Dict(_), Nv::Struct(_) | Nv::Dict(_)) => {
            let found = script::members(actual).unwrap_or_default();
            let wanted = script::members(expected).unwrap_or_default();
            let shared = found.iter().find_map(|(name, value)| {
                let difference = match script::member(expected, name) {
                    Some(wanted) => difference(value, wanted, tolerance),
                    None => Some(Difference {
                        path: String::new(),
                        expected: None,
                        actual: Some(value.inspect()),
                    }),
                };
                below(format!(".{name}"), difference)
            });
            shared.or_else(|| {
                let (name, value) = wanted
                    .iter()
                    .find(|(name, _)| script::member(actual, name).is_none())?;
                Some(Difference {
                    path: format!(".{name}"),
                    expected: Some(value.inspect()),
                    actual: None,
                })
            })
        }
        _ => match (tolerance, number(actual), number(expected)) {
            // Written so that a NaN differs.
            (Some(tolerance), Some(found), Some(wanted)) => {
                differ((found - wanted).abs() <= tolerance)
            }
            _ => differ(values_equal(actual, expected)),
        },
    }
}

impl NyblHost for TestHost<'_> {
    fn call(&mut self, name: &str, args: &[Nv], line: u32) -> Option<Result<Nv, NyblError>> {
        if let Some(result) = self.test_call(name, args, line) {
            return Some(result);
        }
        // The host API a handler has, each request carried out at once.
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
            for message in world.carry_out(requests, self.file) {
                self.on_print(&message);
            }
            if let Some(error) = self.print_error(line) {
                return Some(Err(error));
            }
        }
        Some(result)
    }

    fn on_print(&mut self, message: &str) {
        self.budget.queue(message.len());
        // The print that goes over is not kept: `print_error` ends the test.
        if self.budget.exceeded().is_none() {
            self.world
                .diagnostics
                .push(DiagnosticKind::Log, self.file, None, message);
        }
    }

    fn print_error(&self, line: u32) -> Option<NyblError> {
        self.budget
            .exceeded()
            .map(|why| NyblError::fatal(why, line))
    }

    fn on_tick(&mut self) -> Result<(), NyblError> {
        self.budget.tick();
        // Line 0: Nybl reports it where its own step limit would be.
        match self.budget.exceeded() {
            Some(why) => Err(NyblError::fatal(why, 0)),
            None => Ok(()),
        }
    }

    fn function_hint(&self) -> &str {
        static HINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        HINT.get_or_init(|| {
            let names: Vec<&str> = TEST_API
                .iter()
                .chain(HOST_API)
                .map(|function| function.name)
                .collect();
            format!("a test can call: {}", names.join(", "))
        })
    }

    fn resolve_module(&mut self, name: &str) -> Option<Result<String, NyblError>> {
        script::module_source(&self.world.defs, name).map(Ok)
    }
}
