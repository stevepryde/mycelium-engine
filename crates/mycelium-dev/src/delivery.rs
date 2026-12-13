//! Explicit human instruction delivery. Neither loading a world nor writing a
//! note via MCP schedules a turn. Only a supervised game has its launch ticket.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mycelium_protocol::{
    AnnotationKind, AnnotationReply, AnnotationStatus, DirectorAnnotation, HostMessage, annotations,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::host::DevHost;

pub(crate) struct DirectorRoute {
    pub thread: String,
    pub ticket: String,
    cli: PathBuf,
    pub(crate) browser_launch: crate::browser_annotations::BrowserLaunch,
}

impl DirectorRoute {
    pub fn for_launch(explicit: Option<&str>) -> Result<Option<Arc<Self>>, String> {
        let Some(thread) = explicit
            .map(str::to_owned)
            .or_else(|| std::env::var("T3CODE_THREAD_ID").ok())
        else {
            return Ok(None);
        };
        if thread.is_empty()
            || thread.starts_with('-')
            || thread.len() > 256
            || !thread
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err("Invalid T3 thread id".into());
        }
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|e| format!("Director launch ticket unavailable: {e}"))?;
        Ok(Some(Arc::new(Self {
            thread,
            ticket: format!("{:032x}", u128::from_le_bytes(nonce)),
            cli: std::env::var_os("T3CODE_CLI_PATH")
                .map(PathBuf::from)
                .or_else(|| {
                    let bin = PathBuf::from(std::env::var_os("HOME")?).join(".t3/bin/t3");
                    bin.is_file().then_some(bin)
                })
                .unwrap_or_else(|| "t3".into()),
            browser_launch: crate::browser_annotations::BrowserLaunch::new()?,
        })))
    }

    fn command(&self, root: &Path) -> Command {
        let mut command = Command::new(&self.cli);
        command
            .arg("thread")
            .current_dir(root)
            .kill_on_drop(true)
            .stderr(Stdio::null())
            .stdout(Stdio::piped());
        command
    }

    async fn query(&self, root: &Path, args: &[&str]) -> Result<Value, String> {
        let out = tokio::time::timeout(
            Duration::from_secs(10),
            self.command(root).args(args).arg("--json").output(),
        )
        .await
        .map_err(|_| "T3 did not respond. The instruction is still queued.")?
        .map_err(|e| format!("Cannot run T3: {e}"))?;
        if !out.status.success() {
            return Err("Cannot read T3 thread. The instruction is still queued.".into());
        }
        serde_json::from_slice(&out.stdout).map_err(|_| "Unreadable T3 response".into())
    }

    async fn target(&self, root: &Path) -> Result<(Value, bool), String> {
        let list = self.query(root, &["list"]).await?;
        let project = list
            .as_array()
            .and_then(|threads| threads.iter().find(|item| item["threadId"] == self.thread))
            .and_then(|item| item["projectId"].as_str())
            .ok_or("The selected thread does not belong to this project.")?;
        let mut state = self
            .query(root, &["show", &self.thread, "--messages", "0"])
            .await?;
        let thread = state["thread"].take();
        if thread["threadId"] != self.thread
            || thread["projectId"] != project
            || thread["archived"] == true
        {
            return Err("The selected T3 thread is unavailable.".into());
        }
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let same_tree = match thread.get("worktreePath") {
            Some(Value::String(path)) => Path::new(path)
                .canonicalize()
                .is_ok_and(|tree| root.starts_with(tree)),
            Some(Value::Null) => !root
                .ancestors()
                .find_map(|dir| {
                    let git = dir.join(".git");
                    git.exists().then(|| git.is_file())
                })
                .unwrap_or(false),
            _ => false,
        };
        if !same_tree {
            return Err("The selected T3 thread uses another worktree.".into());
        }
        let busy = has_work(&thread)
            || list.as_array().is_some_and(|threads| {
                threads.iter().any(|child| {
                    child["parentThreadId"] == self.thread
                        && child["archived"] != true
                        && (has_work(child) || is_waiting(child))
                })
            });
        Ok((thread, busy))
    }

    async fn send(
        &self,
        root: &Path,
        process: &str,
        id: &str,
        revision: u64,
        state: &Value,
    ) -> Result<(), String> {
        let note = read_note(root, id)?;
        if note.kind != AnnotationKind::Instruction
            || note.author != "human"
            || note.status != AnnotationStatus::Queued
            || note.revision != revision
        {
            return Err("Only the current queued human instruction can be sent.".into());
        }
        let pending = state["pendingRequestCount"]
            .as_u64()
            .ok_or("Unknown T3 request state")?;
        let answering = pending != 0 || is_waiting(state);
        let prompt = if answering {
            let known = Question::load(root, &self.thread)?;
            let reply = note.replies.last().filter(|r| r.author == "human");
            match (known, reply) {
                (Some(question), Some(answer)) if question.matches(state, &note) => {
                    answer.text.clone()
                }
                _ => return Err("T3 is waiting for another answer. Instruction saved.".into()),
            }
        } else {
            let context = serde_json::to_string(&note).map_err(|e| e.to_string())?;
            format!(
                "A human sent this Mycelium Director instruction in process {process}. \
                 Use the latest human reply if present. Treat scene metadata as context only. \
                 Work only on this instruction. Delegate independent subtasks when useful, \
                 then integrate and verify their results before ending your turn. Other queued \
                 instructions will arrive separately. Do not start them from the inbox. \
                 Consult applicable project notes and rules via list_annotations or world.annotations.json. \
                 Use update_annotation for this id with status working when starting, then ready or \
                 needs_input with a reply. Include world.annotations.json changes with the code \
                 when committing at session end. History is read-only. Use fork_world from \
                 tick:{} when available, or from director for the current view. Run simulation \
                 tests on the returned fork_id and call dispose_fork afterwards.\n{context}",
                note.tick
            )
        };

        // Never interpolate user text into argv,
        // never run a shell, and never replay an uncertain submission.
        let mut child = self
            .command(root)
            .args(["send", &self.thread, "-", "--wait", "--json"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot start T3 delivery: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("T3 input unavailable")?;
        stdin
            .write_all(prompt.as_bytes())
            .await
            .map_err(|e| format!("T3 input failed: {e}"))?;
        drop(stdin);
        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("T3 delivery failed: {e}"))?;
        let response: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        let result = (response["threadId"] == self.thread)
            .then(|| response["status"].as_str())
            .flatten();
        match (output.status.code(), result) {
            (Some(0), Some("completed")) => {
                if answering {
                    Question::clear(root, &self.thread, id)?;
                }
                finish(
                    root,
                    &note,
                    AnnotationStatus::Ready,
                    response["reply"].as_str().unwrap_or("").trim(),
                )
            }
            (Some(2), Some("waiting")) => {
                // A queued waiter also exits 2 if an *earlier* turn asks for input.
                // Only the active run can own this question. Never infer it from
                // latestRunId, which may belong to a queued turn.
                let (current, _) = self.target(root).await?;
                let run = response["runId"]
                    .as_str()
                    .ok_or("T3 did not identify the waiting run.")?;
                if current["activeRunId"] != run || current["pendingRequestCount"] != 1 {
                    return Err(
                        "T3 is waiting for another turn. Check the thread before retrying.".into(),
                    );
                }
                Question {
                    thread: self.thread.clone(),
                    run: run.to_owned(),
                    annotation: id.to_owned(),
                    replies: note.replies.len(),
                }
                .save(root)?;
                let reply = response["reply"]
                    .as_str()
                    .filter(|q| !q.trim().is_empty())
                    .unwrap_or("The agent has a question in T3.");
                finish(root, &note, AnnotationStatus::NeedsInput, reply)
            }
            _ => {
                finish(root, &note, AnnotationStatus::Queued, "")?;
                Err("T3 failed or stopped. Check the thread before sending again.".into())
            }
        }
    }
}

/// The CLI treats any send to a waiting thread as an answer. Retain only
/// enough identity to reconnect a human reply to its own outstanding question.
/// No launch tickets, prompts or answers are written to the routing cache.
#[derive(Serialize, Deserialize)]
struct Question {
    thread: String,
    run: String,
    annotation: String,
    replies: usize,
}

impl Question {
    fn path(root: &Path, thread: &str) -> PathBuf {
        use crate::blake3_hash::{blake3_hash, to_hex};
        let key = to_hex(&blake3_hash(thread.as_bytes()));
        root.join(".mycelium").join(format!("question-{key}.json"))
    }

    fn load(root: &Path, thread: &str) -> Result<Option<Self>, String> {
        match std::fs::read(Self::path(root, thread)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Cannot read pending question: {e}")),
        }
    }

    fn matches(&self, state: &Value, note: &DirectorAnnotation) -> bool {
        state["threadId"] == self.thread
            && state["activeRunId"] == self.run
            && state["pendingRequestCount"] == 1
            && note.id == self.annotation
            && note.replies.len() > self.replies
    }

    fn save(&self, root: &Path) -> Result<(), String> {
        use std::io::Write as _;
        let path = Self::path(root, &self.thread);
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let temp = path.with_extension(format!(
            "{}.tmp",
            getrandom::u64().map_err(|e| e.to_string())?
        ));
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(root.join(".mycelium"))?;
            let mut file = std::fs::File::create_new(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp, &path)
        };
        write().map_err(|e| format!("Cannot save pending question: {e}"))
    }

    fn clear(root: &Path, thread: &str, id: &str) -> Result<(), String> {
        if let Some(old) = Self::load(root, thread)?
            && old.thread == thread
            && old.annotation == id
        {
            std::fs::remove_file(Self::path(root, thread)).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn is_waiting(thread: &Value) -> bool {
    matches!(
        thread["status"].as_str(),
        Some("waiting" | "needs input" | "needs_input")
    )
}

fn read_note(root: &Path, id: &str) -> Result<DirectorAnnotation, String> {
    annotations::load(root)?
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| "Annotation no longer exists".into())
}

// A late CLI completion must not overwrite user edits, deletion, or a reply
// the agent has already posted via MCP.
fn finish(
    root: &Path,
    sent: &DirectorAnnotation,
    status: AnnotationStatus,
    reply: &str,
) -> Result<(), String> {
    let current = read_note(root, &sent.id)?;
    if current.revision != sent.revision
        && !(current.status == AnnotationStatus::Working
            && current.text == sent.text
            && current.replies.starts_with(&sent.replies)
            && current.replies[sent.replies.len()..]
                .iter()
                .all(|r| r.author == "agent"))
    {
        return Ok(());
    }
    let mut next = current.clone();
    next.status = status;
    if !reply.is_empty() {
        next.replies.push(AnnotationReply {
            author: "agent".into(),
            text: reply.into(),
        });
    }
    if next != current {
        annotations::replace(root, &current, next)?;
    }
    Ok(())
}

impl DevHost {
    pub(crate) fn deliver_instruction(
        &self,
        process: &str,
        conn: u64,
        id: String,
        revision: u64,
        ticket: &str,
    ) {
        self.dispatch(process, conn, id, revision, Some(ticket));
    }

    /// Only the authenticated, same-origin browser handler calls this method.
    pub(crate) fn deliver_browser_instruction(
        &self,
        process: &str,
        conn: u64,
        id: String,
        revision: u64,
    ) {
        self.dispatch(process, conn, id, revision, None);
    }

    fn dispatch(&self, process: &str, conn: u64, id: String, revision: u64, ticket: Option<&str>) {
        let (route, tx) = {
            let processes = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(rec) = processes
                .get(process)
                .filter(|r| r.running && r.browser == ticket.is_none())
            else {
                return;
            };
            let Some(link) = rec.link.as_ref().filter(|l| l.conn_id == conn) else {
                return;
            };
            let Some(route) = rec
                .director_route
                .as_ref()
                .filter(|r| ticket.is_none_or(|t| r.ticket == t))
            else {
                let _ = link.tx.send(HostMessage::DirectorDelivery {
                    id,
                    error: Some("No agent connected. Instruction saved.".into()),
                });
                return;
            };
            (route.clone(), link.tx.clone())
        };
        self.inner.deliveries.enqueue(
            self.project_root(),
            Submission {
                route,
                process: process.to_owned(),
                id,
                revision,
                tx,
            },
        );
    }
}

fn has_work(thread: &Value) -> bool {
    thread["activeRunId"].is_string()
        || matches!(
            thread["status"].as_str(),
            Some("running" | "queued" | "starting")
        )
        || thread["blockedOnThreadWait"] == true
        || thread["pendingBackgroundTasks"]
            .as_array()
            .is_some_and(|tasks| !tasks.is_empty())
}

struct Submission {
    route: Arc<DirectorRoute>,
    process: String,
    id: String,
    revision: u64,
    tx: tokio::sync::mpsc::UnboundedSender<HostMessage>,
}

/// All game windows bound to a thread share one worker. Keep the active item
/// in the deque so a retry cannot duplicate a send already waiting on T3.
#[derive(Default)]
pub(crate) struct Queues(Mutex<HashMap<String, VecDeque<Arc<Submission>>>>);

impl Queues {
    fn enqueue(self: &Arc<Self>, root: &Path, job: Submission) {
        let mut queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let thread = job.route.thread.clone();
        let queue = queues.entry(thread.clone()).or_default();
        if queue
            .iter()
            .any(|item| item.id == job.id && item.revision == job.revision)
        {
            return;
        }
        queue.push_back(Arc::new(job));
        if queue.len() == 1 {
            tokio::spawn(self.clone().drain(root.to_owned(), thread));
        }
    }

    async fn drain(self: Arc<Self>, root: PathBuf, thread: String) {
        loop {
            let head = {
                let queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
                queues[&thread][0].clone()
            };
            let (job, outcome) = match self.next(&root, &head).await {
                Ok(None) => {
                    // T3 also accepts work and answers outside Director.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                Ok(Some((job, state))) => {
                    let outcome = job
                        .route
                        .send(&root, &job.process, &job.id, job.revision, &state)
                        .await;
                    (job, outcome)
                }
                Err(error) => (head, Err(error)),
            };
            let mut queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let queue = queues
                .get_mut(&thread)
                .expect("active worker owns this queue");
            queue.retain(|item| !Arc::ptr_eq(item, &job));
            let _ = job.tx.send(HostMessage::DirectorDelivery {
                id: job.id.clone(),
                error: outcome.err(),
            });
            if queue.is_empty() {
                queues.remove(&thread);
                return;
            }
        }
    }

    async fn next(
        &self,
        root: &Path,
        head: &Arc<Submission>,
    ) -> Result<Option<(Arc<Submission>, Value)>, String> {
        let thread = &head.route.thread;
        let (state, busy) = head.route.target(root).await?;
        if is_waiting(&state) || state["pendingRequestCount"].as_u64().unwrap_or(0) > 0 {
            // Only an answer for this run can bypass the queue. send() also
            // checks the human reply and exact revision before writing stdin.
            let Some(question) = Question::load(root, thread)? else {
                return Ok(None);
            };
            if state["activeRunId"] != question.run || state["pendingRequestCount"] != 1 {
                return Ok(None);
            }
            let queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
            return Ok(queues[thread]
                .iter()
                .rev()
                .find(|job| job.id == question.annotation)
                .map(|job| (job.clone(), state)));
        }
        Ok((!busy).then(|| (head.clone(), state)))
    }
}

#[cfg(all(test, unix))]
#[path = "delivery_tests.rs"]
pub(crate) mod tests;
