//! Exercise the real subprocess, stdin, web socket dispatch and durable reply
//! paths with an isolated CLI fixture. No network or real agent turns.
use std::fs;
use std::os::unix::fs::PermissionsExt;

use mycelium_protocol::{AgentConnection, EngineConfig, GameMessage};
use tokio::sync::mpsc;

use super::*;
use crate::control::ControlLink;

pub(crate) fn fixture(root: &Path) -> Arc<DirectorRoute> {
    let executable = root.join("fixture t3");
    fs::write(&executable, r#"#!/bin/sh
set -eu
case "$1 $2" in
"thread list")
    if [ -f unavailable ]; then
        touch probe-failed
        exit 1
    fi
    if [ -f child ]; then
        echo '[{"threadId":"attached","projectId":"game"},{"parentThreadId":"attached","threadId":"worker","status":"running"}]'
    else
        echo '[{"threadId":"attached","projectId":"game"}]'
    fi ;;
"thread show")
    if [ -f child ]; then
        touch observed
    elif [ -f observed ]; then
        rm observed
    fi
    if [ -f question ]; then
        echo '{"thread":{"threadId":"attached","projectId":"game","worktreePath":null,"pendingRequestCount":1,"status":"waiting","activeRunId":"turn-a"}}'
    else
        echo '{"thread":{"threadId":"attached","projectId":"game","worktreePath":null,"pendingRequestCount":0,"status":"completed"}}'
    fi ;;
"thread send")
    [ "$4" = "-" ] || exit 1
    cat > "$3.prompt"
    cat "$3.prompt" >> submissions
    echo >> submissions
    if [ -f observed ]; then exit 1; fi
    if [ -f batch ]; then
        mkdir in-flight || exit 1
        while [ -f hold ]; do sleep 0.02; done
        sleep 0.05
        rmdir in-flight
        echo '{"threadId":"attached","status":"completed","reply":"Done"}'
        exit 0
    fi
    if [ -f question ]; then
        if [ -f offline ]; then exit 1; fi
        if [ "$(cat "$3.prompt")" = "Blue" ]; then
            rm question
            touch batch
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

async fn send_direct(
    route: &DirectorRoute,
    root: &Path,
    note: &DirectorAnnotation,
) -> Result<(), String> {
    let (state, _) = route.target(root).await?.ok_or("T3 offline")?;
    route
        .send(root, "play", &note.id, note.revision, &state)
        .await?
        .ok_or_else(|| "T3 offline".into())
}

fn instruction(root: &Path) -> DirectorAnnotation {
    instruction_text(root, "Repaint this door. $(touch injected)")
}

fn instruction_text(root: &Path, text: &str) -> DirectorAnnotation {
    annotations::insert(
        root,
        DirectorAnnotation {
            author: "human".into(),
            kind: AnnotationKind::Instruction,
            text: text.into(),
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
    // A still-running game keeps its initial credentials after switching to
    // another thread. A different browser tab must not claim a second proof.
    let mut previous = fixture(root);
    Arc::get_mut(&mut previous).unwrap().thread = "previous".into();
    let proof =
        mycelium_protocol::wire::BrowserProof(previous.browser_launch.issue().unwrap().into());
    let route = DirectorRoute::rebind("attached", &previous).unwrap();
    assert!(route.browser_launch.accepts(Some(&proof)));
    assert!(route.browser_launch.issue().is_none());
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
    submit(previous.ticket.clone(), note.revision);
    assert!(next(rx.recv().await).is_none());
    let question = read_note(root, &note.id).unwrap();
    assert_eq!(question.status, AnnotationStatus::NeedsInput);
    let waiting = host.agent_status("play").await;
    assert_eq!(waiting.connection, AgentConnection::NeedsInput);
    assert_eq!(waiting.active.as_deref(), Some(question.text.as_str()));
    assert_eq!(question.replies.last().unwrap().author, "agent");
    assert!(!root.join("injected").exists());
    let first = fs::read_to_string(root.join("attached.prompt")).unwrap();
    assert!(first.contains("Repaint this door. $(touch injected)"));
    let unrelated = instruction(root);
    assert!(send_direct(&route, root, &unrelated).await.is_err());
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
    // T3 received stdin, so even a failed child may have submitted the answer.
    assert!(host.inner.deliveries.queue_idle(&route.thread));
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
    assert!(send_direct(&route, root, &rule).await.is_err());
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
    assert!(send_direct(&route, root, &note).await.is_err());
    let saved = read_note(root, &note.id).unwrap();
    assert_eq!(saved.status, AnnotationStatus::Queued);
    let mut retry = saved.clone();
    retry.replies.push(AnnotationReply {
        author: "human".into(),
        text: "Blue".into(),
    });
    let retry = annotations::replace(root, &saved, retry).unwrap();
    assert!(send_direct(&route, root, &retry).await.is_err());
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
    assert!(send_direct(&route, root, &note).await.is_err());
    assert!(!root.join("attached.prompt").exists());
}

// Drive two independent game launches through the host. The simulated agent
// rejects overlap and records what actually reached its stdin.
#[tokio::test]
async fn game_windows_share_one_queue_and_wait_for_delegated_work() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let host = DevHost::new(
        root.to_owned(),
        EngineConfig::default(),
        String::new(),
        String::new(),
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut windows = Vec::new();
    for process in ["one", "two"] {
        let route = fixture(root);
        host.register_external_process(process, "standalone", false);
        let mut processes = host.inner.processes.lock().unwrap();
        let game = processes.get_mut(process).unwrap();
        game.director_route = Some(route.clone());
        game.link = Some(ControlLink {
            conn_id: 1,
            tx: tx.clone(),
            pending: Default::default(),
        });
        windows.push((process, route));
    }
    let submit = |i: usize, note: &DirectorAnnotation| {
        let (process, route) = &windows[i];
        host.deliver_instruction(process, 1, note.id.clone(), note.revision, &route.ticket);
    };
    let first = instruction(root);
    let second = instruction(root);
    let third = instruction(root);
    fs::write(root.join("child"), "").unwrap();
    fs::write(root.join("batch"), "").unwrap();
    submit(0, &first);
    submit(1, &second);
    submit(1, &first);
    submit(0, &third);
    tokio::time::timeout(Duration::from_secs(7), async {
        // Wait until T3 has reported a running child. End it outside Director.
        while !root.join("observed").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fs::remove_file(root.join("child")).unwrap();
        for item in [&first, &second, &third] {
            let result = rx.recv().await;
            assert!(matches!(&result, Some(HostMessage::DirectorDelivery { id, error: None }) if id == &item.id), "{result:?}");
            assert_eq!(read_note(root, &item.id).unwrap().status, AnnotationStatus::Ready);
        }
    }).await.unwrap();
    let sent: Vec<DirectorAnnotation> = fs::read_to_string(root.join("submissions"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert_eq!(
        sent.iter().map(|n| &n.id).collect::<Vec<_>>(),
        [&first.id, &second.id, &third.id]
    );
}

#[tokio::test]
async fn answer_unblocks_the_queue_and_deleted_work_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let route = fixture(root);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let queue = Arc::new(Queues::default());
    let submit = |note: &DirectorAnnotation| {
        queue.enqueue(
            root,
            Submission {
                route: route.clone(),
                process: "play".into(),
                id: note.id.clone(),
                revision: note.revision,
                tx: tx.clone(),
            },
        )
    };
    let first = instruction(root);
    let deleted = instruction(root);
    let next = instruction(root);
    submit(&first);
    submit(&deleted);
    submit(&next);
    annotations::remove(root, &deleted).unwrap();
    tokio::time::timeout(Duration::from_secs(7), async {
        let delivery = |message| match message {
            Some(HostMessage::DirectorDelivery { id, error }) => (id, error),
            other => panic!("Unexpected response {other:?}"),
        };
        assert_eq!(delivery(rx.recv().await), (first.id.clone(), None));
        let question = read_note(root, &first.id).unwrap();
        let mut reply = question.clone();
        reply.status = AnnotationStatus::Queued;
        reply.replies.push(AnnotationReply {
            author: "human".into(),
            text: "Blue".into(),
        });
        submit(&annotations::replace(root, &question, reply).unwrap());
        assert_eq!(delivery(rx.recv().await), (first.id.clone(), None));
        let (id, error) = delivery(rx.recv().await);
        assert_eq!(id, deleted.id);
        assert!(error.is_some());
        assert_eq!(delivery(rx.recv().await), (next.id.clone(), None));
    })
    .await
    .unwrap();
    assert_eq!(
        read_note(root, &first.id)
            .unwrap()
            .replies
            .last()
            .unwrap()
            .text,
        "Repainted the door."
    );
    assert_eq!(
        read_note(root, &next.id)
            .unwrap()
            .replies
            .last()
            .unwrap()
            .text,
        "Done"
    );
}

// If T3 restarts, losing a queued item or counting the active item twice
// would both be invisible to tests that send only when the CLI is available.
#[tokio::test]
async fn outage_holds_explicit_submissions_then_reports_active_and_pending() {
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
        let mut processes = host.inner.processes.lock().unwrap();
        let game = processes.get_mut("play").unwrap();
        game.director_route = Some(route.clone());
        game.link = Some(ControlLink {
            conn_id: 1,
            tx,
            pending: Default::default(),
        });
    }
    let _unscheduled = instruction_text(root, "Saved for later");
    let first = instruction_text(root, "Move the crate");
    let second = instruction_text(root, "Repaint the entrance");
    fs::write(root.join("unavailable"), "").unwrap();
    fs::write(root.join("batch"), "").unwrap();
    fs::write(root.join("hold"), "").unwrap();
    for note in [&first, &second] {
        host.deliver_instruction("play", 1, note.id.clone(), note.revision, &route.ticket);
    }
    tokio::time::timeout(Duration::from_secs(7), async {
        while !root.join("probe-failed").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let offline = host.agent_status("play").await;
        assert_eq!(offline.connection, AgentConnection::Offline);
        assert_eq!(offline.queued, 2);
        assert!(!host.inner.deliveries.queue_idle(&route.thread));
        fs::remove_file(root.join("unavailable")).unwrap();
        while !root.join("in-flight").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let busy = host.agent_status("play").await;
        assert_eq!(busy.connection, AgentConnection::Busy);
        assert_eq!(busy.active.as_deref(), Some(first.text.as_str()));
        assert_eq!(busy.queued, 1);
        fs::remove_file(root.join("hold")).unwrap();
        for job in [&first, &second] {
            let response = rx.recv().await;
            assert!(matches!(response, Some(HostMessage::DirectorDelivery { id, error:None }) if id == job.id));
        }
        assert!(host.inner.deliveries.queue_idle(&route.thread));
        let idle = host.agent_status("play").await;
        assert_eq!(idle.connection, AgentConnection::Connected);
        assert_eq!(idle.queued, 0);
        assert!(idle.active.is_none());
    }).await.unwrap();
}
