//! What one script call may use (ARCH-4): steps shared with the answers to
//! its asks, the bytes it queues, and how deep its calls may go.

mod common;

use common::{int, load_clean, source};
use mycelium_core::{Diagnostic, DiagnosticKind, EntityId, Target, Value, World, run_tests};

/// Every call in this game may take 2,000 interpreter steps.
const GAME: (&str, &str) = ("game.ron", "(max_script_steps: 2000)");
const LINK: (&str, &str) = (
    "link.component.ron",
    "(fields: (to: (type: Entity), n: (type: Int)))",
);
const POKE: (&str, &str) = ("poke.event.ron", "()");
const COST: (&str, &str) = ("cost.ask.ron", "(answer: (type: Int, default: 1))");

/// Asks its target for `cost` without end.
const ASKER: (&str, &str) = (
    "asker.behaviour.nybl",
    r#"components("link")

pub fn on_poke(me, event) {
    me.link.n = 1
    while true {
        me.link.n += ask(me.link.to, "cost")
    }
    return me
}
"#,
);
const ASKER_PREFAB: (&str, &str) = ("asker.prefab.ron", "(behaviours: [\"asker\"])");

/// Answers `cost` after a loop of at least 100 steps, and says so.
const WORKER: (&str, &str) = (
    "worker.behaviour.nybl",
    r#"pub fn answer_cost(me, params) {
    let n = 0
    for i in range(100) {
        n += 1
    }
    print("answered")
    return 1
}
"#,
);
const WORKER_PREFAB: (&str, &str) = ("worker.prefab.ron", "(behaviours: [\"worker\"])");

/// An answer of `WORKER` starts only while the call has steps left, and
/// takes at least 100: 20 fit in 2,000 steps, and one more may start on the
/// last of them.
const MOST_ANSWERS: usize = 21;

/// An asker pointed at an entity built from `answerer`.
fn asker_and(world: &mut World, answerer: &str) -> EntityId {
    let asker = world.spawn("asker", None).unwrap();
    let target = world.spawn(answerer, None).unwrap();
    world
        .set_field(asker, "link", "to", Value::Entity(Some(target)))
        .unwrap();
    asker
}

fn prints(diagnostics: &[Diagnostic]) -> usize {
    diagnostics
        .iter()
        .filter(|report| report.kind == DiagnosticKind::Log)
        .count()
}

fn failures(diagnostics: &[Diagnostic]) -> Vec<(&str, Option<u32>)> {
    diagnostics
        .iter()
        .filter(|report| report.kind == DiagnosticKind::Script)
        .map(|report| (report.file.as_str(), report.line))
        .collect()
}

/// A handler and the answers to its asks share one budget of steps. Each
/// answer here takes at least 100 and starts only while steps are left, so
/// 2,000 steps let at most 21 of them start however long the handler goes
/// on asking. The answer running when they run out is stopped at its loop,
/// and the handler then fails like any other: at its line, changing
/// nothing.
#[test]
fn a_handler_and_the_answers_to_its_asks_share_one_step_budget() {
    let mut world = load_clean(&[
        GAME,
        LINK,
        POKE,
        COST,
        ASKER,
        ASKER_PREFAB,
        WORKER,
        WORKER_PREFAB,
    ]);
    let asker = asker_and(&mut world, "worker");
    world.send("poke", Target::Entity(asker), &[]).unwrap();
    world.step();

    let diagnostics = world.drain_diagnostics();
    let answered = prints(&diagnostics);
    assert!(
        (1..=MOST_ANSWERS).contains(&answered),
        "2,000 steps cover {MOST_ANSWERS} answers of 100 steps at most, and {answered} ran"
    );
    assert_eq!(
        failures(&diagnostics),
        [
            ("worker.behaviour.nybl", Some(3)),
            ("asker.behaviour.nybl", Some(6))
        ]
    );
    assert_eq!(
        int(&world, asker, "link", "n"),
        0,
        "a failed handler changes nothing"
    );
}

/// An answer that never ends takes the whole budget once. It is reported
/// where it loops, and the handler that asked fails at its `ask` instead of
/// going on with the default answer and asking again.
#[test]
fn an_answer_that_never_ends_fails_the_handler_that_asked() {
    let mut world = load_clean(&[
        GAME,
        LINK,
        POKE,
        COST,
        ASKER,
        ASKER_PREFAB,
        (
            "spinner.behaviour.nybl",
            "pub fn answer_cost(me, params) {\n    print(\"asked\")\n    while true {\n    }\n    return 1\n}\n",
        ),
        ("spinner.prefab.ron", "(behaviours: [\"spinner\"])"),
    ]);
    let asker = asker_and(&mut world, "spinner");
    world.send("poke", Target::Entity(asker), &[]).unwrap();
    world.step();

    let diagnostics = world.drain_diagnostics();
    assert_eq!(prints(&diagnostics), 1, "the answer ran once");
    assert_eq!(
        failures(&diagnostics),
        [
            ("spinner.behaviour.nybl", Some(3)),
            ("asker.behaviour.nybl", Some(6))
        ]
    );
    assert_eq!(int(&world, asker, "link", "n"), 0);
}

/// A call whose answers spent most of the budget, and which then loops
/// without calling the engine, fails where it loops, not at its last `ask`.
#[test]
fn a_call_that_runs_out_between_engine_calls_fails_where_it_loops() {
    let worker = (
        "worker.behaviour.nybl",
        "pub fn answer_cost(me, params) {\n    let n = 0\n    for i in range(500) {\n        n += 1\n    }\n    return 1\n}\n",
    );
    let files = [
        GAME,
        LINK,
        POKE,
        COST,
        (
            "asker.behaviour.nybl",
            "components(\"link\")\n\npub fn on_poke(me, event) {\n    me.link.n = ask(me.link.to, \"cost\")\n    while true {\n    }\n    return me\n}\n",
        ),
        ASKER_PREFAB,
        worker,
        WORKER_PREFAB,
        (
            "loop.test.nybl",
            "pub fn test_asks_then_loops() {\n    ask(spawn(\"worker\"), \"cost\")\n    while true {\n    }\n}\n",
        ),
    ];
    let mut world = load_clean(&files);
    let asker = asker_and(&mut world, "worker");
    world.send("poke", Target::Entity(asker), &[]).unwrap();
    world.step();
    let diagnostics = world.drain_diagnostics();
    assert_eq!(failures(&diagnostics), [("asker.behaviour.nybl", Some(5))]);

    let report = run_tests(&source(&files), None);
    let [test] = report.tests.as_slice() else {
        panic!("expected one test, got {report:?}");
    };
    assert_eq!(test.failure.as_ref().unwrap().line, Some(3));
}

/// The budget is one for the whole nest: an answer that asks in a loop
/// spends its asker's steps too. Every script running when they run out
/// fails: the innermost at its loop, the others at their `ask`.
#[test]
fn nested_answers_spend_the_same_budget() {
    let mut world = load_clean(&[
        GAME,
        LINK,
        POKE,
        COST,
        ("total.ask.ron", "(answer: (type: Int))"),
        (
            "asker.behaviour.nybl",
            "components(\"link\")\n\npub fn on_poke(me, event) {\n    me.link.n = ask(me.link.to, \"total\")\n    return me\n}\n",
        ),
        ASKER_PREFAB,
        (
            "relay.behaviour.nybl",
            "components(\"link\")\n\npub fn answer_total(me, params) {\n    let total = 0\n    while true {\n        total += ask(me.link.to, \"cost\")\n    }\n    return total\n}\n",
        ),
        ("relay.prefab.ron", "(behaviours: [\"relay\"])"),
        WORKER,
        WORKER_PREFAB,
    ]);
    let asker = asker_and(&mut world, "relay");
    let relay = world
        .field(asker, "link", "to")
        .unwrap()
        .as_entity()
        .unwrap();
    let worker = world.spawn("worker", None).unwrap();
    world
        .set_field(relay, "link", "to", Value::Entity(Some(worker)))
        .unwrap();
    world.send("poke", Target::Entity(asker), &[]).unwrap();
    world.step();

    let diagnostics = world.drain_diagnostics();
    let answered = prints(&diagnostics);
    assert!(
        (1..=MOST_ANSWERS).contains(&answered),
        "{answered} answers ran"
    );
    assert_eq!(
        failures(&diagnostics),
        [
            ("worker.behaviour.nybl", Some(3)),
            ("relay.behaviour.nybl", Some(6)),
            ("asker.behaviour.nybl", Some(4))
        ]
    );
    assert_eq!(int(&world, asker, "link", "n"), 0);
}

/// An eval snippet and a test function are top-level calls too.
#[test]
fn a_snippet_and_a_test_function_share_their_budget_with_answers() {
    let files = [
        GAME,
        LINK,
        POKE,
        COST,
        WORKER,
        WORKER_PREFAB,
        (
            "worker.test.nybl",
            "pub fn test_asks_for_ever() {\n    let worker = spawn(\"worker\")\n    while true {\n        ask(worker, \"cost\")\n    }\n}\n",
        ),
    ];
    let mut world = load_clean(&files);
    let worker = world.spawn("worker", None).unwrap();
    let before = world.snapshot();
    let failed = world
        .eval(&format!("while true {{\n    ask({worker}, \"cost\")\n}}"))
        .unwrap_err();
    assert!(
        (1..=MOST_ANSWERS).contains(&failed.output.len()),
        "{failed:?}"
    );
    assert_eq!(failed.line, Some(2));
    assert_eq!(world.snapshot(), before, "a failed snippet changes nothing");

    let report = run_tests(&source(&files), None);
    let [test] = report.tests.as_slice() else {
        panic!("expected one test, got {report:?}");
    };
    assert!(!test.passed);
    assert_eq!(test.failure.as_ref().unwrap().line, Some(4));
    let answered = prints(&test.diagnostics);
    assert!(
        (1..=MOST_ANSWERS).contains(&answered),
        "{answered} answers ran"
    );
}

/// What a call prints and asks for is held by the engine, outside the
/// script's own memory limit, so it has a limit of its own: 16 MiB. A
/// megabyte printed without end stops within 16 prints, long before the
/// 200 steps this game allows are taken, and the handler fails.
#[test]
fn a_call_that_queues_too_much_fails() {
    let script = r#"components("link")

fn megabyte() {
    let text = "0123456789abcdef"
    for i in range(16) {
        text = text + text
    }
    return text
}

pub fn on_poke(me, event) {
    let text = megabyte()
    me.link.n = 1
    while true {
        print(text)
    }
    return me
}

pub fn on_tell(me, event) {
    let text = megabyte()
    me.link.n = 1
    while true {
        send("note", {"text": text})
    }
    return me
}
"#;
    let mut world = load_clean(&[
        ("game.ron", "(max_script_steps: 200)"),
        LINK,
        POKE,
        ("tell.event.ron", "()"),
        ("note.event.ron", "(payload: (text: (type: Str)))"),
        ("loud.behaviour.nybl", script),
        ("loud.prefab.ron", "(behaviours: [\"loud\"])"),
    ]);
    let loud = world.spawn("loud", None).unwrap();

    world.send("poke", Target::Entity(loud), &[]).unwrap();
    world.step();
    let diagnostics = world.drain_diagnostics();
    let printed = prints(&diagnostics);
    assert!((1..=16).contains(&printed), "{printed} megabytes were kept");
    assert_eq!(failures(&diagnostics), [("loud.behaviour.nybl", Some(15))]);
    assert_eq!(int(&world, loud, "link", "n"), 0);

    world.send("tell", Target::Entity(loud), &[]).unwrap();
    world.step();
    let diagnostics = world.drain_diagnostics();
    assert_eq!(failures(&diagnostics), [("loud.behaviour.nybl", Some(24))]);
    assert_eq!(int(&world, loud, "link", "n"), 0);
}

const NUMBER: (&str, &str) = ("number.component.ron", "(fields: (n: (type: Int)))");

/// Ordinary recursion works: the tenth Fibonacci number, by the textbook
/// function, is 55.
#[test]
fn a_handler_may_recurse_ten_calls_deep() {
    let mut world = load_clean(&[
        NUMBER,
        POKE,
        (
            "maths.behaviour.nybl",
            "components(\"number\")\n\nfn fib(n) {\n    if n < 2 {\n        return n\n    }\n    return fib(n - 1) + fib(n - 2)\n}\n\npub fn on_poke(me, event) {\n    me.number.n = fib(10)\n    return me\n}\n",
        ),
        ("maths.prefab.ron", "(behaviours: [\"maths\"])"),
    ]);
    let maths = world.spawn("maths", None).unwrap();
    world.send("poke", Target::Entity(maths), &[]).unwrap();
    world.step();
    assert_eq!(world.drain_diagnostics(), []);
    assert_eq!(int(&world, maths, "number", "n"), 55);
}

/// The stack a Windows main thread has, 1 MiB, less 256 KiB kept for the
/// app's own frames below the world.
const SCRIPT_STACK: usize = 768 << 10;

/// Scripts in a world.
const CHAIN: usize = 64;

/// The scripts running at once share one nesting budget, and that is what
/// keeps them within the native stack. The costliest code measured is a
/// chain of answers that each only ask the next. Here 64 scripts are lined
/// up so: the budget stops the chain well past four scripts and before the
/// 64 calls Nybl allows, on the stack a game has, and the failing answer
/// returns the default all the way back.
#[test]
fn a_chain_of_asks_is_stopped_by_the_shared_nesting_budget() {
    let mut files = vec![
        ("link.component.ron".to_string(), LINK.1.to_string()),
        ("poke.event.ron".to_string(), "()".to_string()),
    ];
    for level in 0..CHAIN {
        let next = format!("ask(me.link.to, \"d{}\")", level + 1);
        let script = match level {
            0 => format!(
                "components(\"link\")\n\npub fn on_poke(me, event) {{\n    me.link.n = {next}\n    return me\n}}\n"
            ),
            _ => {
                files.push((
                    format!("d{level}.ask.ron"),
                    "(answer: (type: Int, default: -1))".to_string(),
                ));
                let answer = if level + 1 == CHAIN { "7" } else { &next };
                format!(
                    "components(\"link\")\n\npub fn answer_d{level}(me, params) {{\n    return {answer}\n}}\n"
                )
            }
        };
        files.push((format!("s{level}.behaviour.nybl"), script));
        files.push((
            format!("s{level}.prefab.ron"),
            format!("(behaviours: [\"s{level}\"])"),
        ));
    }

    let run = move || {
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let mut world = load_clean(&files);
        let chain: Vec<EntityId> = (0..CHAIN)
            .map(|level| world.spawn(&format!("s{level}"), None).unwrap())
            .collect();
        for pair in chain.windows(2) {
            world
                .set_field(pair[0], "link", "to", Value::Entity(Some(pair[1])))
                .unwrap();
        }
        world.send("poke", Target::Entity(chain[0]), &[]).unwrap();
        world.step();
        (
            world.drain_diagnostics(),
            int(&world, chain[0], "link", "n"),
        )
    };
    let (diagnostics, answer) = std::thread::Builder::new()
        .stack_size(SCRIPT_STACK)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
    let [failure] = diagnostics.as_slice() else {
        panic!("one answer fails, and only it is reported: {diagnostics:?}");
    };
    assert!(
        failure
            .message
            .starts_with("Too much nested code across active function calls"),
        "{}",
        failure.message
    );
    let level: usize = failure
        .file
        .trim_start_matches('s')
        .trim_end_matches(".behaviour.nybl")
        .parse()
        .unwrap();
    assert!(
        (5..CHAIN - 1).contains(&level),
        "the chain stopped at script {level}"
    );
    assert_eq!(answer, -1);
}
