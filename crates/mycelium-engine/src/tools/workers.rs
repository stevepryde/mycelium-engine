//! Native control jobs. A fork stays on one FIFO worker for its entire
//! lifetime: the renderer is thread-affine and never leaves that worker.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak, mpsc};
use std::time::Duration;

use mycelium_protocol::{GameMessage, ToolOutcome};
use serde_json::Value as Json;

use super::{AgentFork, Target};
use crate::{EngineRuntime, control::ControlClient};

type Work = Box<dyn FnOnce(&mut State) -> Result<ToolOutcome, String> + Send>;
type Session = Weak<()>;

struct Job {
    id: u64,
    session: Session,
    run: Work,
}

struct Reply {
    id: u64,
    session: Session,
    outcome: ToolOutcome,
    #[cfg(feature = "render-3d")]
    view: Option<View>,
}

#[cfg(feature = "render-3d")]
struct View {
    pose: mycelium_render::AgentCameraPose,
    pixels: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Default)]
struct State {
    // Dropping the last strong reference also releases the name on the host.
    forks: BTreeMap<String, (AgentFork, Arc<()>)>,
    #[cfg(feature = "render-3d")]
    previous: Option<(u32, u32, Vec<u8>)>,
    #[cfg(feature = "render-3d")]
    view: Option<View>,
}

fn worker(rx: mpsc::Receiver<Option<Job>>, tx: mpsc::Sender<Reply>) {
    let mut state = State::default();
    loop {
        let received = rx.recv_timeout(Duration::from_secs(1));
        let now = web_time::Instant::now();
        state.forks.retain(|_, (fork, _)| !fork.expired(now));
        let job = match received {
            Ok(Some(job)) => job,
            Ok(None) => {
                state = State::default();
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let outcome = if job.session.strong_count() == 0 {
            state = State::default();
            ToolOutcome::error("agent session invalidated")
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)(&mut state)))
                .unwrap_or_else(|_| Err("agent worker panicked".into()))
                .unwrap_or_else(ToolOutcome::error)
        };
        let reply = Reply {
            id: job.id,
            session: job.session,
            outcome,
            #[cfg(feature = "render-3d")]
            view: state.view.take(),
        };
        if tx.send(reply).is_err() {
            break;
        }
    }
}

pub(crate) struct Workers {
    queues: Vec<mpsc::SyncSender<Option<Job>>>,
    routes: BTreeMap<String, (usize, Weak<()>)>,
    next: usize,
    replies: mpsc::Receiver<Reply>,
    session: Arc<()>,
}

impl Workers {
    fn start() -> Result<Self, String> {
        // Leave room for gameplay and streaming. Each worker can own a GPU
        // context, so don't scale renderer count without limit on big hosts.
        let count = std::thread::available_parallelism()
            .map_or(2, |n| n.get().saturating_sub(2).clamp(1, 4));
        let (tx, replies) = mpsc::channel();
        let mut queues = Vec::with_capacity(count);
        for i in 0..count {
            let (send, rx) = mpsc::sync_channel(8);
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(format!("mycelium-agent-{i}"))
                .stack_size(8 * 1024 * 1024)
                .spawn(move || worker(rx, tx))
                .map_err(|e| format!("starting agent worker: {e}"))?;
            queues.push(send);
        }
        Ok(Self {
            queues,
            routes: BTreeMap::new(),
            next: 0,
            replies,
            session: Arc::new(()),
        })
    }

    pub(super) fn invalidate(&mut self) {
        self.session = Arc::new(());
        self.routes.clear();
        for queue in &self.queues {
            // A full queue already contains a stale job that clears the state.
            let _ = queue.try_send(None);
        }
    }

    pub(super) fn owns(&self, id: &str) -> bool {
        self.routes
            .get(id)
            .is_some_and(|(_, token)| token.strong_count() > 0)
    }

    fn next_queue(&mut self) -> usize {
        let index = self.next;
        self.next = (index + 1) % self.queues.len();
        index
    }

    fn submit(&self, index: usize, id: u64, run: Work) -> Result<(), String> {
        let job = Job {
            id,
            session: Arc::downgrade(&self.session),
            run,
        };
        self.queues[index].try_send(Some(job)).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => "agent worker queue full; retry shortly".into(),
            mpsc::TrySendError::Disconnected(_) => "agent worker disconnected".into(),
        })
    }
}

impl EngineRuntime {
    fn agent_workers(&mut self) -> Result<&mut Workers, String> {
        if self.workers.is_none() {
            self.workers = Some(Workers::start()?);
        }
        Ok(self.workers.as_mut().unwrap())
    }

    pub(crate) fn poll_agent_replies(
        &mut self,
        client: &ControlClient,
        #[cfg(feature = "client")] mut bridge: Option<&mut mycelium_render::RenderBridge>,
    ) {
        let Some(pool) = &mut self.workers else {
            return;
        };
        #[cfg(all(feature = "client", not(feature = "render-3d")))]
        let _ = &mut bridge;
        while let Ok(reply) = pool.replies.try_recv() {
            let outcome = if reply.session.strong_count() == 0 {
                ToolOutcome::error("agent session invalidated")
            } else {
                #[cfg(feature = "render-3d")]
                if let Some(view) = reply.view {
                    self.last_agent_pose = Some(view.pose);
                    if let Some(bridge) = bridge.as_deref_mut() {
                        bridge.last_agent_rgba = view.pixels;
                        self.agent_view_updated = true;
                    }
                }
                reply.outcome
            };
            client.send(GameMessage::Response {
                id: reply.id,
                outcome,
            });
        }
    }

    /// Returns false for operations owned by the game thread, including
    /// intentional live mutations and the synchronous API's local forks.
    pub(crate) fn queue_agent_request(
        &mut self,
        id: u64,
        tool: &str,
        args: &Json,
    ) -> Result<bool, String> {
        let target = self.resolve_target(tool, args)?;
        if target != "live" {
            let Some(index) = self
                .workers
                .as_ref()
                .filter(|pool| pool.owns(target))
                .and_then(|pool| pool.routes.get(target))
                .map(|(i, _)| *i)
            else {
                return Ok(false);
            };
            let baseline = (tool == "observe_view" && args["preset"] == "before_after")
                .then(|| self.prepare_fork(&Json::Null, false))
                .transpose()?;
            let focus = self.director_focus.clone();
            let (name, tool, args) = (target.to_owned(), tool.to_owned(), args.clone());
            self.agent_workers()?.submit(
                index,
                id,
                Box::new(move |state| {
                    let (fork, token) = state
                        .forks
                        .remove(&name)
                        .ok_or_else(|| format!("unknown or expired fork `{name}`"))?;
                    let before = baseline.map(|plan| plan()).transpose()?;
                    let (fork, outcome) = fork.run(&name, &tool, &args, &focus, before.as_ref())?;
                    if let Some(fork) = fork {
                        state.forks.insert(name, (fork, token));
                    }
                    Ok(outcome)
                }),
            )?;
        } else if tool == "fork_world" {
            let name = self.fork_name(args)?;
            let plan = self.prepare_fork(args, true)?;
            let pool = self.agent_workers()?;
            let index = pool.next_queue();
            let token = Arc::new(());
            let route = (index, Arc::downgrade(&token));
            let key = name.clone();
            pool.submit(
                index,
                id,
                Box::new(move |state| {
                    let fork = AgentFork::new(plan()?);
                    let outcome = fork.description(&name);
                    state.forks.insert(name, (fork, token));
                    Ok(outcome)
                }),
            )?;
            pool.routes.retain(|_, (_, token)| token.strong_count() > 0);
            pool.routes.insert(key, route);
        } else if matches!(
            tool,
            "run_probe" | "sim_batch" | "replay_tape" | "observe_view" | "audit_region"
        ) || (tool == "capture_clip" && args.get("target").is_none())
        {
            let plan = self.prepare_fork(&Json::Null, false)?;
            let focus = self.director_focus.clone();
            let clip_counter = self.clip_counter;
            if tool == "capture_clip" {
                self.clip_counter += 1;
            }
            let pool = self.agent_workers()?;
            // Keep successive observations ordered for before_after. A batch
            // already parallelises seeds, so admit only one batch at a time.
            let index = match tool {
                "observe_view" => 0,
                "sim_batch" => pool.queues.len() - 1,
                _ => pool.next_queue(),
            };
            let (tool, args) = (tool.to_owned(), args.clone());
            pool.submit(
                index,
                id,
                Box::new(move |state| {
                    let mut rt = plan()?;
                    rt.director_focus = focus;
                    rt.clip_counter = clip_counter;
                    #[cfg(not(feature = "render-3d"))]
                    let _ = state;
                    #[cfg(feature = "render-3d")]
                    if tool == "observe_view" {
                        let mut bridge = rt.new_observation_bridge(&args)?;
                        bridge.last_agent_rgba = state.previous.take();
                        let result = rt.tool_observe_view(&args, None, Some(&mut bridge));
                        state.previous = bridge.last_agent_rgba.take();
                        let outcome = result?;
                        if let Some(pose) = rt.last_agent_pose {
                            state.view = Some(View {
                                pose,
                                pixels: state.previous.clone(),
                            });
                        }
                        return Ok(outcome);
                    }
                    rt.dispatch_tool(
                        &tool,
                        &args,
                        Target::Fork { baseline: None },
                        #[cfg(feature = "client")]
                        None,
                    )
                }),
            )?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
