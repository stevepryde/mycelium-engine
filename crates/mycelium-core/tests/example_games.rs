//! Run the headless `.test.nybl` test suites of the shipped example games.

use std::path::PathBuf;

use mycelium_core::{DiskSource, TestReport, run_tests};

const TEST_STACK: usize = 16 * 1024 * 1024;

fn run_example(name: &str) -> TestReport {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
        .join("game");
    assert!(
        dir.is_dir(),
        "example game directory missing: {}",
        dir.display()
    );
    let report = std::thread::Builder::new()
        .name(format!("example-tests-{name}"))
        .stack_size(TEST_STACK)
        .spawn(move || run_tests(&DiskSource::new(dir), None))
        .expect("spawn test runner thread")
        .join()
        .expect("test runner thread panicked");

    assert_eq!(
        report.problems,
        [],
        "{name}: test file problems: {:#?}",
        report.problems
    );
    assert_eq!(
        report.content,
        [],
        "{name}: content diagnostics: {:#?}",
        report.content
    );
    assert!(
        !report.tests.is_empty(),
        "{name}: expected at least one .test.nybl test"
    );
    for test in &report.tests {
        assert!(
            test.passed,
            "{name}::{} failed: {:?}",
            test.name, test.failure
        );
    }
    report
}

#[test]
fn pong_game_tests_pass() {
    let report = run_example("pong");
    eprintln!("pong: {}/{} passed", report.tests.len(), report.tests.len());
}

#[test]
fn breakout_game_tests_pass() {
    let report = run_example("breakout");
    eprintln!(
        "breakout: {}/{} passed",
        report.tests.len(),
        report.tests.len()
    );
}

#[test]
fn switch_room_game_tests_pass() {
    let report = run_example("switch-room");
    eprintln!(
        "switch-room: {}/{} passed",
        report.tests.len(),
        report.tests.len()
    );
}
