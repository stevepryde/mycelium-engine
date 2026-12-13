//! Exercise the real subprocess, stdin, web socket dispatch and durable reply
//! paths with an isolated CLI fixture. No network or real agent turns.
use std::fs;
use std::os::unix::fs::PermissionsExt;

use mycelium_protocol::{EngineConfig, GameMessage};
use tokio::sync::mpsc;

use super::*;
use crate::control::ControlLink;

pub(crate) fn fixture(root: &Path) -> Arc<DirectorRoute> {
    let executable = root.join("fixture t3");
    fs::write(&executable, r#"#!/bin/sh
set -eu
case "$1 $2" in
"thread list") echo '[{"threadId":"attached","projectId":"game"}]' ;;
"thread show")
    if [ -f question ]; then
        echo '{"thread":{"threadId":"attached","projectId":"game","worktreePath":null,"pendingRequestCount":1,"status":"waiting","activeRunId":"turn-a"}}'
    else
        echo '{"thread":{"threadId":"attached","projectId":"game","worktreePath":null,"pendingRequestCount":0,"status":"running"}}'
    fi ;;
"thread send")
    [ "$4" = "-" ] || exit 1
    cat > "$3.prompt"
    if [ -f question ]; then
        if [ -f offline ]; then exit 1; fi
        if [ "$(cat "$3.prompt")" = "Blue" ]; then
            echo '{"threadId":"attached","status":"completed","runId":"turn-a","reply":"Repainted the door."}'
            exit 0
        fi
        exit 1
    fi
    touch question
    if [ -f queued ]; then
        echo '{"threadId":"attached","status":"waiting","runId":"turn-b","reply":null}'
        exit 2
    fi
    echo '{"threadId":"attached","status":"waiting","runId":"turn-a","reply":null}'
    exit 2 ;;
*) exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let mut route = DirectorRoute::for_launch(Some("attached"))
        .unwrap()
        .unwrap();
    Arc::get_mut(&mut route).unwrap().cli = executable;
    route
}

fn instruction(root: &Path) -> DirectorAnnotation {
    annotations::insert(
        root,
        DirectorAnnotation {
            author: "human".into(),
            kind: AnnotationKind::Instruction,
            text: "Repaint this door. $(touch injected)".into(),
            status: AnnotationStatus::Queued,
            ..DirectorAnnotation::default()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn only_launch_ticket_and_current_instruction_can_start_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let host = DevHost::new(
        root.to_owned(),
        EngineConfig::default(),
        String::new(),
        String::new(),
    );
    host.register_external_process("play", "standalone", false);
    let route = fixture(root);
    let (tx, mut rx) = mpsc::unbounded_channel();
    {
        let mut records = host.inner.processes.lock().unwrap();
        let game = records.get_mut("play").unwrap();
        game.director_route = Some(route.clone());
        game.link = Some(ControlLink {
            conn_id: 1,
            tx,
            pending: Default::default(),
        });
    }
    let note = instruction(root);
    let submit = |ticket: String, revision| {
        host.handle_game_message(
            "play",
            1,
            GameMessage::DirectorInstruction {
                ticket,
                id: note.id.clone(),
                revision,
            },
        );
    };
    let next = |msg| match msg {
        Some(HostMessage::DirectorDelivery { error, .. }) => error,
        _ => panic!("Missing Director delivery result"),
    };
    submit(String::new(), note.revision);
    assert!(next(rx.recv().await).is_some());
    submit(route.ticket.clone(), note.revision - 1);
    assert!(next(rx.recv().await).is_some());
    assert!(!root.join("attached.prompt").exists());
    submit(route.ticket.clone(), note.revision);
    assert!(next(rx.recv().await).is_none());
    let question = read_note(root, &note.id).unwrap();
    assert_eq!(question.status, AnnotationStatus::NeedsInput);
    assert_eq!(question.replies.last().unwrap().author, "agent");
    assert!(!root.join("injected").exists());
    let first = fs::read_to_string(root.join("attached.prompt")).unwrap();
    assert!(first.contains("Repaint this door. $(touch injected)"));
    let unrelated = instruction(root);
    assert!(
        route
            .send(root, "play", &unrelated.id, unrelated.revision)
            .await
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(root.join("attached.prompt")).unwrap(),
        first
    );
    let mut reply = question.clone();
    reply.status = AnnotationStatus::Queued;
    reply.replies.push(AnnotationReply {
        author: "human".into(),
        text: "Blue".into(),
    });
    let answer = annotations::replace(root, &question, reply).unwrap();
    fs::write(root.join("offline"), "").unwrap();
    submit(route.ticket.clone(), answer.revision);
    assert!(next(rx.recv().await).is_some());
    fs::remove_file(root.join("offline")).unwrap();

    // Restarting the game rotates the ticket. The retry must still answer the
    // same question without running the request again as a new turn.
    let relaunched = fixture(root);
    host.inner
        .processes
        .lock()
        .unwrap()
        .get_mut("play")
        .unwrap()
        .director_route = Some(relaunched.clone());
    submit(relaunched.ticket.clone(), answer.revision);
    assert!(next(rx.recv().await).is_none());
    let result = read_note(root, &note.id).unwrap();
    assert_eq!(result.status, AnnotationStatus::Ready);
    assert_eq!(result.replies.last().unwrap().text, "Repainted the door.");
}

#[tokio::test]
async fn rules_are_never_executed_and_late_completions_preserve_review() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let route = fixture(root);
    let note = instruction(root);
    let mut rule = note.clone();
    rule.kind = AnnotationKind::Rule;
    let rule = annotations::replace(root, &note, rule).unwrap();
    assert!(
        route
            .send(root, "play", &rule.id, rule.revision)
            .await
            .is_err()
    );
    assert!(!root.join("attached.prompt").exists());

    let sent = instruction(root);
    let mut reviewed = sent.clone();
    reviewed.status = AnnotationStatus::Resolved;
    annotations::replace(root, &sent, reviewed).unwrap();
    finish(root, &sent, AnnotationStatus::Ready, "Outdated reply").unwrap();
    let latest = read_note(root, &sent.id).unwrap();
    assert!(latest.replies.is_empty());
    assert_eq!(latest.status, AnnotationStatus::Resolved);
}

#[tokio::test]
async fn busy_thread_question_does_not_belong_to_a_queued_turn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let route = fixture(root);
    let note = instruction(root);
    fs::write(root.join("queued"), "").unwrap();
    assert!(
        route
            .send(root, "play", &note.id, note.revision)
            .await
            .is_err()
    );
    let saved = read_note(root, &note.id).unwrap();
    assert_eq!(saved.status, AnnotationStatus::Queued);
    let mut retry = saved.clone();
    retry.replies.push(AnnotationReply {
        author: "human".into(),
        text: "Blue".into(),
    });
    let retry = annotations::replace(root, &saved, retry).unwrap();
    assert!(
        route
            .send(root, "play", &retry.id, retry.revision)
            .await
            .is_err()
    );
    assert_eq!(
        read_note(root, &retry.id).unwrap().status,
        AnnotationStatus::Queued
    );
}

#[tokio::test]
async fn linked_checkout_refuses_main_checkout_thread() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let route = fixture(root);
    fs::write(
        root.join(".git"),
        "gitdir: /another/game/.git/worktrees/test\n",
    )
    .unwrap();
    let note = instruction(root);
    assert!(
        route
            .send(root, "play", &note.id, note.revision)
            .await
            .is_err()
    );
    assert!(!root.join("attached.prompt").exists());
}
