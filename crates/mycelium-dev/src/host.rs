//! Shared dev host state: supervised game processes, their logs and control links.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use mycelium_protocol::{ENV_CONTROL_URL, ENV_PROCESS_ID, HostMessage, ToolOutcome};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::config::{ProjectConfig, RoleConfig};
use crate::watch::{self, Stamp};

/// Lines of output kept per process.
const LOG_CAPACITY: usize = 2000;
/// How long `start` waits for a new process to open its control channel.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a forwarded tool call may take. A long `step` call, and the
/// calls queued behind it, take as long as its steps.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);

pub struct Host {
    pub root: PathBuf,
    pub config: ProjectConfig,
    pub control_url: String,
    processes: Mutex<Processes>,
    next_request: AtomicU64,
    /// The files under `game/` as last sent to the processes.
    files: Mutex<BTreeMap<String, Stamp>>,
}

#[derive(Default)]
struct Processes {
    by_id: BTreeMap<String, Process>,
    next_index: HashMap<String, u32>,
    next_run: u64,
}

struct Process {
    role: String,
    /// Distinguishes runs of the same id across restarts.
    run: u64,
    pid: Option<u32>,
    /// `None` while running, otherwise how it ended.
    exit: Option<String>,
    kill: Option<oneshot::Sender<()>>,
    log: VecDeque<LogEntry>,
    link: Option<Link>,
}

struct LogEntry {
    error: bool,
    text: String,
}

/// An open control channel to a process.
pub struct Link {
    pub conn: u64,
    pub name: String,
    pub tx: mpsc::UnboundedSender<HostMessage>,
    pub pending: HashMap<u64, oneshot::Sender<ToolOutcome>>,
}

impl Process {
    fn push_log(&mut self, error: bool, text: String) {
        if self.log.len() == LOG_CAPACITY {
            self.log.pop_front();
        }
        self.log.push_back(LogEntry { error, text });
    }

    fn status(&self, id: &str) -> Value {
        json!({
            "id": id,
            "role": self.role,
            "state": if self.exit.is_none() { "running" } else { "exited" },
            "exit": self.exit,
            "pid": self.pid,
            "connected": self.link.is_some(),
            "name": self.link.as_ref().map(|l| &l.name),
        })
    }
}

impl Host {
    pub fn new(root: PathBuf, config: ProjectConfig, control_url: String) -> Host {
        let files = Mutex::new(watch::scan(&root));
        Host {
            root,
            config,
            control_url,
            processes: Mutex::default(),
            next_request: AtomicU64::new(1),
            files,
        }
    }

    /// Look at the files under `game/` now and send every connected process
    /// a `files_changed` notice for those that changed since the last look.
    /// A tool call forwarded after this reaches each process behind the
    /// notice, on the same channel.
    pub fn sync_files(&self) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        let now = watch::scan(&self.root);
        let paths = watch::changed(&files, &now);
        *files = now;
        if !paths.is_empty() {
            // Sent while the lock is held, so notices go out in the order
            // the changes were seen.
            self.broadcast(HostMessage::FilesChanged { paths });
        }
    }

    fn lock(&self) -> MutexGuard<'_, Processes> {
        self.processes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Value {
        let procs = self.lock();
        json!({
            "roles": self.config.roles.keys().collect::<Vec<_>>(),
            "processes": procs.by_id.iter().map(|(id, p)| p.status(id)).collect::<Vec<_>>(),
        })
    }

    /// Resolve an optional `process` argument: the named process, else the only process,
    /// else the only running one.
    pub fn resolve(&self, process: Option<&str>) -> Result<String, String> {
        let procs = self.lock();
        if let Some(id) = process {
            return if procs.by_id.contains_key(id) {
                Ok(id.to_string())
            } else {
                Err(format!("no process `{id}`; call list_processes"))
            };
        }
        if procs.by_id.len() == 1 {
            return Ok(procs.by_id.keys().next().cloned().unwrap_or_default());
        }
        let running: Vec<_> = procs
            .by_id
            .iter()
            .filter(|(_, p)| p.exit.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        match running.len() {
            1 => Ok(running[0].clone()),
            0 => Err("no game process is running; start one with start_process".into()),
            _ => Err(format!(
                "several processes are running ({}); pass `process`",
                running.join(", ")
            )),
        }
    }

    fn role(&self, role: &str) -> Result<&RoleConfig, String> {
        self.config.roles.get(role).ok_or_else(|| {
            let known: Vec<_> = self.config.roles.keys().cloned().collect();
            format!(
                "unknown role `{role}`; myce.ron defines: {}",
                known.join(", ")
            )
        })
    }

    /// Build a role's shell with the `editor` feature and return its executable.
    pub async fn build(&self, role: &str) -> Result<PathBuf, String> {
        build(&self.root, self.role(role)?, Build::Editor).await
    }

    /// Build and start a new process in `role`. Returns its status once it has connected or
    /// [`CONNECT_TIMEOUT`] has passed.
    pub async fn start(self: &std::sync::Arc<Self>, role: &str) -> Result<Value, String> {
        let exe = self.build(role).await?;
        let id = {
            let mut procs = self.lock();
            let index = procs.next_index.entry(role.to_string()).or_insert(0);
            *index += 1;
            format!("{role}-{index}")
        };
        self.spawn(&id, role, &exe)?;
        Ok(self.wait_connected(&id).await)
    }

    pub async fn stop(&self, id: &str) -> Result<Value, String> {
        let kill = {
            let mut procs = self.lock();
            let p = procs
                .by_id
                .get_mut(id)
                .ok_or_else(|| format!("no process `{id}`"))?;
            p.kill.take()
        };
        if let Some(kill) = kill {
            let _ = kill.send(());
            for _ in 0..100 {
                if self.lock().by_id.get(id).is_some_and(|p| p.exit.is_some()) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(self.status(id))
    }

    /// Stop, rebuild and start a process again under the same id.
    pub async fn restart(self: &std::sync::Arc<Self>, id: &str) -> Result<Value, String> {
        let role = self
            .lock()
            .by_id
            .get(id)
            .map(|p| p.role.clone())
            .ok_or_else(|| format!("no process `{id}`"))?;
        self.stop(id).await?;
        let exe = self.build(&role).await?;
        self.spawn(id, &role, &exe)?;
        Ok(self.wait_connected(id).await)
    }

    fn status(&self, id: &str) -> Value {
        self.lock()
            .by_id
            .get(id)
            .map(|p| p.status(id))
            .unwrap_or(Value::Null)
    }

    async fn wait_connected(&self, id: &str) -> Value {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            let done = self
                .lock()
                .by_id
                .get(id)
                .is_none_or(|p| p.link.is_some() || p.exit.is_some());
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.status(id)
    }

    fn spawn(self: &std::sync::Arc<Self>, id: &str, role: &str, exe: &Path) -> Result<(), String> {
        let config = self.role(role)?;
        let mut child = Command::new(exe)
            .args(&config.args)
            .current_dir(&self.root)
            .env(ENV_CONTROL_URL, &self.control_url)
            .env(ENV_PROCESS_ID, id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        let (kill_tx, kill_rx) = oneshot::channel();
        let run = {
            let mut procs = self.lock();
            procs.next_run += 1;
            let run = procs.next_run;
            let process = procs
                .by_id
                .entry(id.to_string())
                .or_insert_with(|| Process {
                    role: role.to_string(),
                    run,
                    pid: None,
                    exit: None,
                    kill: None,
                    log: VecDeque::new(),
                    link: None,
                });
            process.run = run;
            process.pid = child.id();
            process.exit = None;
            process.kill = Some(kill_tx);
            process.link = None;
            process.push_log(false, format!("[host] started {}", exe.display()));
            run
        };
        if let Some(out) = child.stdout.take() {
            tokio::spawn(self.clone().capture(id.to_string(), run, out, false));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(self.clone().capture(id.to_string(), run, err, true));
        }
        let host = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status,
                _ = kill_rx => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            let exit = match status {
                Ok(status) => status.to_string(),
                Err(e) => format!("unknown ({e})"),
            };
            host.with_run(&id, run, |p| {
                p.push_log(true, format!("[host] process exited: {exit}"));
                p.exit = Some(exit);
                p.kill = None;
                p.link = None;
            });
        });
        Ok(())
    }

    async fn capture(
        self: std::sync::Arc<Self>,
        id: String,
        run: u64,
        stream: impl AsyncRead + Unpin,
        stderr: bool,
    ) {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let text = if stderr {
                format!("[stderr] {line}")
            } else {
                line
            };
            self.with_run(&id, run, |p| p.push_log(false, text));
        }
    }

    /// Apply `f` to process `id` only if it is still on run `run`.
    fn with_run(&self, id: &str, run: u64, f: impl FnOnce(&mut Process)) {
        if let Some(p) = self.lock().by_id.get_mut(id).filter(|p| p.run == run) {
            f(p);
        }
    }

    pub fn push_log(&self, id: &str, error: bool, text: String) {
        if let Some(p) = self.lock().by_id.get_mut(id) {
            p.push_log(error, text);
        }
    }

    pub fn read_logs(&self, id: &str, tail: usize, errors_only: bool) -> String {
        let procs = self.lock();
        let Some(p) = procs.by_id.get(id) else {
            return String::new();
        };
        let entries: Vec<&str> = p
            .log
            .iter()
            .filter(|e| !errors_only || e.error)
            .map(|e| e.text.as_str())
            .collect();
        entries[entries.len().saturating_sub(tail)..].join("\n")
    }

    /// Attach a control link to a running process. `pid` must match the process the host
    /// spawned under `id`.
    pub fn attach(&self, id: &str, pid: Option<u32>, link: Link) -> Result<(), String> {
        let mut procs = self.lock();
        let p = procs
            .by_id
            .get_mut(id)
            .filter(|p| p.exit.is_none() && pid.is_some() && p.pid == pid)
            .ok_or_else(|| match pid {
                Some(pid) => format!("no running process `{id}` with pid {pid}"),
                None => format!("no running process `{id}`"),
            })?;
        p.push_log(
            false,
            format!("[host] control channel connected: {}", link.name),
        );
        p.link = Some(link);
        Ok(())
    }

    pub fn detach(&self, id: &str, conn: u64) {
        if let Some(p) = self.lock().by_id.get_mut(id)
            && p.link.as_ref().is_some_and(|l| l.conn == conn)
        {
            p.link = None;
        }
    }

    pub fn complete(&self, id: &str, conn: u64, request: u64, outcome: ToolOutcome) {
        let reply = self
            .lock()
            .by_id
            .get_mut(id)
            .and_then(|p| p.link.as_mut())
            .filter(|l| l.conn == conn)
            .and_then(|l| l.pending.remove(&request));
        if let Some(reply) = reply {
            let _ = reply.send(outcome);
        }
    }

    pub fn broadcast(&self, message: HostMessage) {
        for p in self.lock().by_id.values() {
            if let Some(link) = &p.link {
                let _ = link.tx.send(message.clone());
            }
        }
    }

    /// Run a game-side tool in process `id`.
    pub async fn forward(&self, id: &str, tool: &str, args: Value) -> Result<ToolOutcome, String> {
        let request = self.next_request.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut procs = self.lock();
            let p = procs
                .by_id
                .get_mut(id)
                .ok_or_else(|| format!("no process `{id}`"))?;
            if let Some(exit) = &p.exit {
                return Err(format!("process `{id}` is gone: exited with {exit}"));
            }
            let link = p.link.as_mut().ok_or_else(|| {
                format!("process `{id}` is running but has not connected its control channel")
            })?;
            link.tx
                .send(HostMessage::Request {
                    id: request,
                    tool: tool.to_string(),
                    args,
                })
                .map_err(|_| format!("process `{id}` disconnected"))?;
            link.pending.insert(request, tx);
        }
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err(format!("process `{id}` disconnected before answering")),
            Err(_) => {
                if let Some(link) = self.lock().by_id.get_mut(id).and_then(|p| p.link.as_mut()) {
                    link.pending.remove(&request);
                }
                Err(format!(
                    "process `{id}` did not answer within {CALL_TIMEOUT:?}"
                ))
            }
        }
    }
}

/// How a shell is built.
#[derive(Clone, Copy)]
pub enum Build {
    /// With the `editor` feature, in the dev profile: what the dev host runs.
    Editor,
    /// Without features, in the release profile with these cargo `--config` values: what
    /// export ships.
    Release(&'static [&'static str]),
}

/// Build a role's shell and return its executable, or the compiler's errors.
pub async fn build(root: &Path, role: &RoleConfig, kind: Build) -> Result<PathBuf, String> {
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(root)
        .args(["build", "--message-format=json-render-diagnostics"]);
    match kind {
        Build::Editor => cmd.args(["--features", "editor"]),
        Build::Release(profile) => cmd
            .arg("--release")
            .args(profile.iter().flat_map(|value| ["--config", value])),
    };
    cmd.args(["-p", &role.package]);
    if let Some(bin) = &role.bin {
        cmd.args(["--bin", bin]);
    }
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let lines: Vec<&str> = stderr.lines().collect();
        let tail = lines[lines.len().saturating_sub(200)..].join("\n");
        return Err(format!("build of `{}` failed:\n{tail}", role.package));
    }
    let executables: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|msg| msg["reason"] == "compiler-artifact")
        .filter(|msg| {
            msg["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|k| k == "bin"))
        })
        .filter_map(|msg| msg["executable"].as_str().map(PathBuf::from))
        .collect();
    match executables.as_slice() {
        [exe] => Ok(exe.clone()),
        [] => Err(format!("package `{}` has no binary", role.package)),
        _ => Err(format!(
            "package `{}` has several binaries; set `bin` in myce.ron",
            role.package
        )),
    }
}
