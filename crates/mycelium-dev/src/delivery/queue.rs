//! One active Director request per T3 thread across native and web sessions.
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mycelium_protocol::{
    AgentConnection, AgentStatus, AnnotationKind, AnnotationStatus, HostMessage, annotations,
};
use serde_json::Value;

use super::{DevHost, Question, Submission, is_waiting, read_note};

#[derive(Default)]
struct ThreadQueue {
    items: VecDeque<Arc<Submission>>,
    active: Option<Arc<Submission>>,
}

/// All game windows bound to a thread share one worker. Keep the active item
/// in the deque so a retry cannot duplicate a send already waiting on T3.
#[derive(Default)]
pub(crate) struct Queues(Mutex<HashMap<String, ThreadQueue>>);

impl Queues {
    pub(crate) fn queue_idle(&self, thread: &str) -> bool {
        !self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(thread)
    }

    pub(super) fn enqueue(self: &Arc<Self>, root: &Path, job: Submission) {
        let mut queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let thread = job.route.thread.clone();
        if queues
            .values()
            .flat_map(|queue| &queue.items)
            .any(|item| item.id == job.id && item.revision == job.revision)
        {
            return;
        }
        let queue = &mut queues.entry(thread.clone()).or_default().items;
        queue.push_back(Arc::new(job));
        if queue.len() == 1 {
            tokio::spawn(self.clone().drain(root.to_owned(), thread));
        }
    }

    async fn drain(self: Arc<Self>, root: PathBuf, thread: String) {
        loop {
            let head = {
                let queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
                queues[&thread].items[0].clone()
            };
            let (job, outcome) = match self.next(&root, &head).await {
                Ok(None) => {
                    // T3 also accepts work and answers outside Director.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                Ok(Some((job, state))) => {
                    self.0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_mut(&thread)
                        .expect("worker owns active queue")
                        .active = Some(job.clone());
                    let outcome = job
                        .route
                        .send(&root, &job.process, &job.id, job.revision, &state)
                        .await;
                    match outcome {
                        Ok(None) => {
                            self.0
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .get_mut(&thread)
                                .expect("active queue")
                                .active = None;
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            continue;
                        }
                        Ok(Some(())) => (job, Ok(())),
                        Err(error) => (job, Err(error)),
                    }
                }
                Err(error) => (head, Err(error)),
            };
            let mut queues = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let queue = queues
                .get_mut(&thread)
                .expect("active worker owns this queue");
            queue.active = None;
            queue.items.retain(|item| !Arc::ptr_eq(item, &job));
            let _ = job.tx.send(HostMessage::DirectorDelivery {
                id: job.id.clone(),
                error: outcome.err(),
            });
            if queue.items.is_empty() {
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
        let Some((state, busy)) = head.route.target(root).await? else {
            // A deleted or changed request must not pin the old thread while offline.
            let note = read_note(root, &head.id)?;
            if note.revision != head.revision || note.status != AnnotationStatus::Queued {
                return Err("Queued instruction changed.".into());
            }
            return Ok(None);
        };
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
                .items
                .iter()
                .rev()
                .find(|job| job.id == question.annotation)
                .map(|job| (job.clone(), state)));
        }
        Ok((!busy).then(|| (head.clone(), state)))
    }
}

impl DevHost {
    pub(crate) async fn agent_status(&self, process: &str) -> AgentStatus {
        let current_route = || {
            self.inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(process)
                .and_then(|rec| rec.director_route.clone())
                .filter(|r| r.bound_thread().is_some())
        };
        let Some(route) = current_route() else {
            return AgentStatus::default();
        };
        let root = self.project_root();
        let target = route.target(root).await;
        if !current_route().is_some_and(|current| Arc::ptr_eq(&route, &current)) {
            return AgentStatus::default();
        }

        let (mut active, pending) = {
            let queues = self
                .inner
                .deliveries
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            queues
                .get(&route.thread)
                .map(|q| {
                    let pending = q
                        .items
                        .iter()
                        .filter(|item| !q.active.as_ref().is_some_and(|a| Arc::ptr_eq(a, item)))
                        .cloned()
                        .collect::<Vec<_>>();
                    (q.active.as_ref().map(|job| job.id.clone()), pending)
                })
                .unwrap_or_default()
        };
        let connection = match target {
            Ok(Some((state, _)))
                if is_waiting(&state)
                    || state["pendingRequestCount"].as_u64().is_some_and(|n| n > 0) =>
            {
                if let Ok(Some(question)) = Question::load(root, &route.thread)
                    && state["activeRunId"] == question.run
                    && question.thread == route.thread
                {
                    active = Some(question.annotation);
                }
                AgentConnection::NeedsInput
            }
            Ok(Some((_, busy))) if busy || active.is_some() => AgentConnection::Busy,
            Ok(Some(_)) => AgentConnection::Connected,
            _ => AgentConnection::Offline,
        };
        // Queue membership comes from explicit sends. Read the project only to
        // get display text and exclude deleted or superseded revisions.
        let mut status = AgentStatus {
            connection,
            active: None,
            queued: pending.len(),
        };
        if (active.is_some() || !pending.is_empty())
            && let Ok(notes) = annotations::load(root)
        {
            status.queued = 0;
            for note in notes
                .into_iter()
                .filter(|n| n.kind == AnnotationKind::Instruction && n.author == "human")
            {
                if active.as_deref() == Some(&note.id) {
                    status.active = Some(note.text);
                }
                if note.status == AnnotationStatus::Queued
                    && pending
                        .iter()
                        .any(|job| job.id == note.id && job.revision == note.revision)
                {
                    status.queued += 1;
                }
            }
        }
        status
    }
}
