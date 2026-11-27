//! Shared dev host state: supervised game processes, their logs and control links.
//!
//! A game process is a native process the host spawns and kills, or a page: a browser build
//! the host serves and opens but never spawns or kills. A page is running from
//! `start_process` until `stop_process`, whether or not a browser tab is attached to it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::prelude::{BASE64_STANDARD, Engine};
use mycelium_protocol::{
    ContentFile, ENV_CONTROL_URL, ENV_DATA_DIR, ENV_PROCESS_ID, HostMessage, QUERY_CONTROL_URL,
    QUERY_PROCESS_ID, ToolOutcome,
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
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
/// How long `run_tests` may take: a full game test suite can easily exceed
/// [`CALL_TIMEOUT`].
const RUN_TESTS_TIMEOUT: Duration = Duration::from_secs(600);
/// How long `stop` / `stop_all` waits for a native process to exit cleanly
/// after [`HostMessage::Shutdown`] before force-killing it.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

pub(crate) fn call_timeout(tool: &str) -> Duration {
    if tool == "run_tests" {
        RUN_TESTS_TIMEOUT
    } else {
        CALL_TIMEOUT
    }
}

/// What a page address percent-encodes: all but the characters URLs never reserve.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub struct Host {
    pub root: PathBuf,
    pub config: ProjectConfig,
    pub control_url: String,
    /// `http://127.0.0.1:<port>` of the web listener that serves pages: where page addresses
    /// point, and the only `Origin` the control channel accepts.
    pub web_origin: String,
    processes: Mutex<Processes>,
    next_request: AtomicU64,
    /// The files under `game/` as last sent to the processes.
    files: Mutex<BTreeMap<String, Stamp>>,
    /// The last build of each browser role, by role name.
    pages: Mutex<HashMap<String, PathBuf>>,
}

#[derive(Default)]
struct Processes {
    by_id: BTreeMap<String, Process>,
    next_index: HashMap<String, u32>,
    next_run: u64,
}

/// Maximum length of a user-supplied process name.
const MAX_PROCESS_NAME_LEN: usize = 64;

/// Validate a user-supplied process name: 1..=64 ASCII alphanumeric, `-` or `_` characters.
pub(crate) fn validate_process_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("process `name` must not be empty".into());
    }
    if name.len() > MAX_PROCESS_NAME_LEN {
        return Err(format!(
            "process `name` `{name}` is too long ({} bytes; max {MAX_PROCESS_NAME_LEN})",
            name.len()
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(format!(
            "invalid process `name` `{name}`: use only ASCII letters, digits, `-` and `_`"
        ));
    }
    Ok(())
}

struct Process {
    role: String,
    /// Distinguishes runs of the same id across restarts.
    run: u64,
    /// `None` for a page.
    pid: Option<u32>,
    /// A page's address; `None` for a native process.
    url: Option<String>,
    /// Durable per-process development data directory; `None` for a page.
    data_dir: Option<PathBuf>,
    /// `true` when this native process reconnected after a dev host restart
    /// and has no spawned `Child` handle owned by this host.
    adopted: bool,
    /// `true` once `stop` / `stop_all` / `kill_all_now` has begun stopping
    /// this process.
    stopping: bool,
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
        let mut status = json!({
            "id": id,
            "role": self.role,
            "state": if self.exit.is_none() { "running" } else { "exited" },
            "exit": self.exit,
            "pid": self.pid,
            "connected": self.link.is_some(),
            "name": self.link.as_ref().map(|l| &l.name),
        });
        if let Some(url) = &self.url {
            status["url"] = json!(url);
        }
        if let Some(data_dir) = &self.data_dir {
            status["data_dir"] = json!(data_dir.to_string_lossy());
        }
        status
    }
}

impl Host {
    pub fn new(
        root: PathBuf,
        config: ProjectConfig,
        control_url: String,
        web_origin: String,
    ) -> Host {
        let files = Mutex::new(watch::scan(&root));
        Host {
            root,
            config,
            control_url,
            web_origin,
            processes: Mutex::default(),
            next_request: AtomicU64::new(1),
            files,
            pages: Mutex::default(),
        }
    }

    fn lock_files(&self) -> MutexGuard<'_, BTreeMap<String, Stamp>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Look at the files under `game/` now and send every connected process
    /// a `files_changed` notice for those that changed since the last look,
    /// a page their bytes first. A tool call forwarded after this reaches
    /// each process behind the notice, on the same channel.
    pub fn sync_files(&self) {
        let mut files = self.lock_files();
        let now = watch::scan_with_previous(&self.root, &files);
        let paths = watch::changed(&files, &now);
        *files = now;
        if !paths.is_empty() {
            // Sent while the lock is held, so notices go out in the order
            // the changes were seen.
            self.notify(paths);
        }
    }

    /// The project files at `paths` as a page is sent them: their bytes now, or none for a
    /// file that is gone. A file that is there but cannot be read is left out, so that the
    /// page keeps the version it has, as a native process does; the second list says why
    /// for each.
    fn content(&self, paths: impl IntoIterator<Item = String>) -> (Vec<ContentFile>, Vec<String>) {
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        for path in paths {
            let data = match std::fs::read(self.root.join(&path)) {
                Ok(bytes) => Some(BASE64_STANDARD.encode(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    unreadable.push(format!(
                        "[host] cannot read {path}: {e}; the page keeps the version it has"
                    ));
                    continue;
                }
            };
            files.push(ContentFile { path, data });
        }
        (files, unreadable)
    }

    fn lock(&self) -> MutexGuard<'_, Processes> {
        self.processes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn list(&self) -> Value {
        let procs = self.lock();
        json!({
            "project_root": self.root,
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

    /// Build a role's shell with the `editor` feature. Returns a native role's executable, or
    /// the directory the web listener serves a browser role from.
    pub async fn build(&self, role: &str) -> Result<PathBuf, String> {
        let config = self.role(role)?;
        if !config.browser {
            return build(&self.root, config, Build::Editor).await;
        }
        // The browser build runs cargo synchronously; keep it off the async workers.
        let (root, name, config) = (self.root.clone(), role.to_string(), config.clone());
        let dir = tokio::task::spawn_blocking(move || {
            crate::web_export::build_page(&root, &name, &config)
        })
        .await
        .map_err(|e| format!("browser build stopped: {e}"))??;
        self.set_page_dir(role, dir.clone());
        Ok(dir)
    }

    /// Serve the browser role `role` from `dir` from now on.
    pub(crate) fn set_page_dir(&self, role: &str, dir: PathBuf) {
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        pages.insert(role.to_string(), dir);
    }

    /// The directory of the last build of the browser role `role`, if it has been built.
    pub fn page_dir(&self, role: &str) -> Option<PathBuf> {
        let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        pages.get(role).cloned()
    }

    /// Build and start a new process in `role`, or for a browser role open a new page.
    /// When `name` is `Some`, uses it as the process id (reusing an exited process's id and
    /// durable data directory if it already exited, or refusing if still running).
    /// Returns its status once it has connected or [`CONNECT_TIMEOUT`] has passed.
    pub async fn start(self: &Arc<Self>, role: &str, name: Option<&str>) -> Result<Value, String> {
        let config = self.role(role)?;
        if config.browser {
            config.query(role)?;
        }
        if let Some(name) = name {
            validate_process_name(name)?;
            if self
                .lock()
                .by_id
                .get(name)
                .is_some_and(|p| p.exit.is_none())
            {
                return Err(format!("process `{name}` is already running"));
            }
        }
        let built = self.build(role).await?;
        let id = match name {
            Some(name) => {
                if self
                    .lock()
                    .by_id
                    .get(name)
                    .is_some_and(|p| p.exit.is_none())
                {
                    return Err(format!("process `{name}` is already running"));
                }
                name.to_string()
            }
            None => {
                let mut procs = self.lock();
                let procs = &mut *procs;
                let index = procs.next_index.entry(role.to_string()).or_insert(0);
                loop {
                    *index += 1;
                    let candidate = format!("{role}-{index}");
                    if !procs.by_id.contains_key(&candidate) {
                        break candidate;
                    }
                }
            }
        };
        if config.browser {
            let url = self.serve_page(&id, role)?;
            self.open_page(&id, &url);
        } else {
            self.spawn(&id, role, &built)?;
        }
        Ok(self.wait_connected(&id, None).await)
    }

    /// Register a page under `id` in the browser role `role`, running and with no tab
    /// attached yet, and return its address.
    pub(crate) fn serve_page(&self, id: &str, role: &str) -> Result<String, String> {
        let encode = |text: &str| utf8_percent_encode(text, QUERY_VALUE).to_string();
        let mut url = format!(
            "{}/{}/?{QUERY_PROCESS_ID}={}&{QUERY_CONTROL_URL}={}",
            self.web_origin,
            encode(role),
            encode(id),
            encode(&self.control_url)
        );
        for (name, value) in self.role(role)?.query(role)? {
            url.push_str(&format!("&{}={}", encode(name), encode(value)));
        }
        let mut procs = self.lock();
        procs.next_run += 1;
        let run = procs.next_run;
        let mut process = Process {
            role: role.to_string(),
            run,
            pid: None,
            url: Some(url.clone()),
            data_dir: None,
            adopted: false,
            stopping: false,
            exit: None,
            kill: None,
            log: VecDeque::new(),
            link: None,
        };
        process.push_log(false, format!("[host] serving the page at {url}"));
        procs.by_id.insert(id.to_string(), process);
        Ok(url)
    }

    /// Open `url` in a browser for process `id`: with the program `BROWSER` names, or the
    /// platform's opener when it is unset, or not at all when it is `none`. A failure is only
    /// noted in the process's log, since the address is in its status for anyone to open.
    fn open_page(self: &Arc<Self>, id: &str, url: &str) {
        let mut command = match std::env::var_os("BROWSER") {
            Some(program) if program == "none" => return,
            Some(program) => {
                let mut command = Command::new(program);
                command.arg(url);
                command
            }
            None => opener(url),
        };
        let program = command
            .as_std()
            .get_program()
            .to_string_lossy()
            .into_owned();
        let spawned = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                let text = format!("[host] cannot open the page with `{program}`: {e}");
                return self.push_log(id, true, text);
            }
        };
        self.push_log(
            id,
            false,
            format!("[host] opening the page with `{program}`"),
        );
        let host = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            match child.wait().await {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    let text = format!("[host] `{program}` could not open the page: {status}");
                    host.push_log(&id, true, text);
                }
                Err(e) => host.push_log(&id, true, format!("[host] `{program}`: {e}")),
            }
        });
    }

    /// Gracefully stop a native process (falling back to force-kill after
    /// [`GRACEFUL_SHUTDOWN_TIMEOUT`]), or stop a page: mark it exited and close
    /// its tab's channel.
    pub async fn stop(&self, id: &str) -> Result<Value, String> {
        let (is_page, sent_shutdown) = {
            let mut procs = self.lock();
            let p = procs
                .by_id
                .get_mut(id)
                .ok_or_else(|| format!("no process `{id}`"))?;
            if p.url.is_some() {
                if p.exit.is_none() {
                    p.exit = Some("stopped".into());
                    p.link = None;
                    p.push_log(true, "[host] page stopped".into());
                }
                (true, false)
            } else {
                p.stopping = true;
                let sent = p.exit.is_none()
                    && p.link
                        .as_ref()
                        .is_some_and(|link| link.tx.send(HostMessage::Shutdown).is_ok());
                (false, sent)
            }
        };
        if !is_page {
            if sent_shutdown {
                let deadline = tokio::time::Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
                while tokio::time::Instant::now() < deadline {
                    let exited = self
                        .lock()
                        .by_id
                        .get(id)
                        .is_none_or(|p| p.exit.is_some());
                    if exited {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            let (kill, adopted_pid) = {
                let mut procs = self.lock();
                if let Some(p) = procs.by_id.get_mut(id) {
                    if p.exit.is_some() {
                        p.kill.take();
                        (None, None)
                    } else if p.adopted {
                        (None, p.pid)
                    } else {
                        (p.kill.take(), None)
                    }
                } else {
                    (None, None)
                }
            };
            if let Some(pid) = adopted_pid {
                terminate_adopted_pid(pid).await;
                if let Some(p) = self.lock().by_id.get_mut(id)
                    && p.adopted
                    && p.exit.is_none()
                {
                    p.exit = Some("stopped".into());
                    p.link = None;
                    p.push_log(true, "[host] process stopped".into());
                }
            } else {
                if let Some(kill) = kill {
                    let _ = kill.send(());
                }
                // Wait for the spawned child's exit task (even if a concurrent
                // stop already took `p.kill`).
                for _ in 0..100 {
                    if self
                        .lock()
                        .by_id
                        .get(id)
                        .is_none_or(|p| p.exit.is_some())
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
        Ok(self.status(id))
    }

    /// Gracefully stop every running native child process, force-killing any
    /// that do not exit within [`GRACEFUL_SHUTDOWN_TIMEOUT`].
    pub async fn stop_all(&self) {
        let targets: Vec<(String, bool)> = {
            let mut procs = self.lock();
            procs
                .by_id
                .iter_mut()
                .filter(|(_, p)| p.url.is_none() && p.exit.is_none())
                .map(|(id, p)| {
                    p.stopping = true;
                    let sent = p
                        .link
                        .as_ref()
                        .is_some_and(|link| link.tx.send(HostMessage::Shutdown).is_ok());
                    (id.clone(), sent)
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        if targets.iter().any(|(_, sent)| *sent) {
            let deadline = tokio::time::Instant::now() + GRACEFUL_SHUTDOWN_TIMEOUT;
            while tokio::time::Instant::now() < deadline {
                let all_done = {
                    let procs = self.lock();
                    targets
                        .iter()
                        .all(|(id, _)| procs.by_id.get(id).is_none_or(|p| p.exit.is_some()))
                };
                if all_done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let mut spawned_waiting = Vec::new();
        let mut adopted_to_kill = Vec::new();
        {
            let mut procs = self.lock();
            for (id, _) in &targets {
                let Some(p) = procs.by_id.get_mut(id) else {
                    continue;
                };
                if p.exit.is_some() {
                    p.kill.take();
                    continue;
                }
                if p.adopted {
                    adopted_to_kill.push((id.clone(), p.pid));
                } else {
                    if let Some(kill) = p.kill.take() {
                        let _ = kill.send(());
                    }
                    spawned_waiting.push(id.clone());
                }
            }
        }
        for (id, pid) in adopted_to_kill {
            if let Some(pid) = pid {
                terminate_adopted_pid(pid).await;
            }
            if let Some(p) = self.lock().by_id.get_mut(&id)
                && p.adopted
                && p.exit.is_none()
            {
                p.exit = Some("stopped".into());
                p.link = None;
                p.push_log(true, "[host] process stopped".into());
            }
        }
        if !spawned_waiting.is_empty() {
            for _ in 0..100 {
                let all_exited = {
                    let procs = self.lock();
                    spawned_waiting
                        .iter()
                        .all(|id| procs.by_id.get(id).is_none_or(|p| p.exit.is_some()))
                };
                if all_exited {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    /// Synchronously trigger shutdown/kill for all tracked processes when
    /// [`crate::DevHost`] is dropped.
    pub(crate) fn kill_all_now(&self) {
        let mut adopted_pids = Vec::new();
        {
            let mut procs = self.lock();
            for p in procs.by_id.values_mut() {
                let live_native = p.url.is_none() && p.exit.is_none();
                if live_native {
                    p.stopping = true;
                }
                // Drop every control link so connected peers see the channel close.
                if let Some(link) = p.link.take()
                    && live_native
                {
                    let _ = link.tx.send(HostMessage::Shutdown);
                }
                if p.adopted {
                    if p.exit.is_none() {
                        if let Some(pid) = p.pid {
                            adopted_pids.push(pid);
                        }
                        p.exit = Some("stopped".into());
                    }
                } else if let Some(kill) = p.kill.take() {
                    let _ = kill.send(());
                }
            }
        }
        for pid in adopted_pids {
            terminate_adopted_pid_sync(pid);
        }
    }

    /// Stop, rebuild and start a process again under the same id. A page is rebuilt and its
    /// tab told to load itself again, or opened again when no tab is attached.
    pub async fn restart(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        let (role, url) = self
            .lock()
            .by_id
            .get(id)
            .map(|p| (p.role.clone(), p.url.clone()))
            .ok_or_else(|| format!("no process `{id}`"))?;
        if let Some(url) = url {
            self.build(&role).await?;
            let previous = self.reload_page(id);
            if previous.is_none() {
                self.open_page(id, &url);
            }
            return Ok(self.wait_connected(id, previous).await);
        }
        self.stop(id).await?;
        let exe = self.build(&role).await?;
        self.spawn(id, &role, &exe)?;
        Ok(self.wait_connected(id, None).await)
    }

    /// Mark page `id` running again and send its attached tab, if any, `restart`. Returns the
    /// connection of that tab, which the tab replaces once it has loaded again.
    pub(crate) fn reload_page(&self, id: &str) -> Option<u64> {
        let mut procs = self.lock();
        procs.next_run += 1;
        let run = procs.next_run;
        let p = procs.by_id.get_mut(id)?;
        p.run = run;
        p.exit = None;
        let link = p.link.as_ref()?;
        let _ = link.tx.send(HostMessage::Restart);
        let conn = link.conn;
        p.push_log(false, "[host] rebuilt; the page loads itself again".into());
        Some(conn)
    }

    fn status(&self, id: &str) -> Value {
        self.lock()
            .by_id
            .get(id)
            .map(|p| p.status(id))
            .unwrap_or(Value::Null)
    }

    /// Wait for process `id` to connect on any connection but `previous`, or exit, or
    /// [`CONNECT_TIMEOUT`] to pass, and return its status.
    async fn wait_connected(&self, id: &str, previous: Option<u64>) -> Value {
        let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            let done = self.lock().by_id.get(id).is_none_or(|p| {
                p.exit.is_some() || p.link.as_ref().is_some_and(|l| Some(l.conn) != previous)
            });
            if done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.status(id)
    }

    fn spawn(self: &Arc<Self>, id: &str, role: &str, exe: &Path) -> Result<(), String> {
        let config = self.role(role)?;
        let data_dir = self.root.join(".mycelium").join("data").join(id);
        std::fs::create_dir_all(&data_dir).map_err(|e| {
            format!(
                "cannot create data directory {} for process `{id}`: {e}",
                data_dir.display()
            )
        })?;
        let mut child = Command::new(exe)
            .args(&config.args)
            .current_dir(&self.root)
            .env(ENV_CONTROL_URL, &self.control_url)
            .env(ENV_PROCESS_ID, id)
            .env(ENV_DATA_DIR, &data_dir)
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
                    url: None,
                    data_dir: Some(data_dir.clone()),
                    adopted: false,
                    stopping: false,
                    exit: None,
                    kill: None,
                    log: VecDeque::new(),
                    link: None,
                });
            process.role = role.to_string();
            process.run = run;
            process.pid = child.id();
            process.url = None;
            process.data_dir = Some(data_dir);
            process.adopted = false;
            process.stopping = false;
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
        self: Arc<Self>,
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

    /// Attach a control link to a running process and send it `welcome`. A native process's
    /// `pid` must match the process the host spawned under `id` if `id` is already tracked;
    /// if a native process reconnects after a dev host restart with an `id` not yet present,
    /// it is adopted as a running attached process. A page has no `pid`, is sent every file
    /// under `game/` next, and replaces any tab attached before it.
    pub fn attach(
        &self,
        id: &str,
        role: &str,
        pid: Option<u32>,
        link: Link,
    ) -> Result<(), String> {
        // Held until the link is in place, so that no change falls between a page's files
        // and the notices that follow them.
        let _files = self.lock_files();
        let files = pid
            .is_none()
            .then(|| self.content(watch::list_paths(&self.root)));
        let mut procs = self.lock();
        let p = if procs.by_id.contains_key(id) {
            procs
                .by_id
                .get_mut(id)
                .filter(|p| p.exit.is_none() && p.url.is_some() == pid.is_none())
                .filter(|p| p.url.is_some() || p.pid == pid)
                .ok_or_else(|| match pid {
                    Some(pid) => format!("no running process `{id}` with pid {pid}"),
                    None => format!("no running page `{id}`"),
                })?
        } else if let Some(pid) = pid {
            validate_process_name(id)?;
            procs.next_run += 1;
            let run = procs.next_run;
            let candidate = self.root.join(".mycelium").join("data").join(id);
            let data_dir = candidate.is_dir().then_some(candidate);
            let adopted_role = self
                .config
                .roles
                .get(role)
                .filter(|cfg| !cfg.browser)
                .map(|_| role.to_string())
                .or_else(|| {
                    self.config
                        .roles
                        .iter()
                        .find(|(known, cfg)| !cfg.browser && id.starts_with(&format!("{known}-")))
                        .map(|(known, _)| known.clone())
                })
                .unwrap_or_else(|| {
                    if self.config.roles.get(role).is_some_and(|cfg| cfg.browser) {
                        self.config
                            .roles
                            .iter()
                            .find(|(_, cfg)| !cfg.browser)
                            .map(|(known, _)| known.clone())
                            .unwrap_or_else(|| format!("{role}-native"))
                    } else {
                        role.to_string()
                    }
                });
            let mut process = Process {
                role: adopted_role,
                run,
                pid: Some(pid),
                url: None,
                data_dir,
                adopted: true,
                stopping: false,
                exit: None,
                kill: None,
                log: VecDeque::new(),
                link: None,
            };
            process.push_log(
                false,
                format!("[host] adopted reconnecting process (pid {pid})"),
            );
            procs.by_id.entry(id.to_string()).or_insert(process)
        } else {
            return Err(format!("no running page `{id}`"));
        };
        let _ = link.tx.send(HostMessage::Welcome);
        if let Some((files, unreadable)) = files {
            let _ = link.tx.send(HostMessage::Content { files });
            for problem in unreadable {
                p.push_log(true, problem);
            }
        }
        if p.link.is_some() && p.url.is_some() {
            p.push_log(false, "[host] a new tab replaces the page's tab".into());
        }
        p.push_log(
            false,
            format!("[host] control channel connected: {}", link.name),
        );
        // A tab this replaces has its channel closed when its link is dropped here.
        p.link = Some(link);
        Ok(())
    }

    /// Why the host closed page `id`'s channel `conn`, which the page shows: it was stopped,
    /// or another tab took its place. `None` for a native process.
    pub fn closed_why(&self, id: &str, conn: u64) -> Option<&'static str> {
        let procs = self.lock();
        let p = procs.by_id.get(id).filter(|p| p.url.is_some())?;
        if p.exit.is_some() {
            Some("the dev host stopped this page")
        } else if p.link.as_ref().is_some_and(|l| l.conn != conn) {
            Some("this page was opened in another tab")
        } else {
            None
        }
    }

    pub fn detach(&self, id: &str, conn: u64) {
        if let Some(p) = self.lock().by_id.get_mut(id)
            && p.link.as_ref().is_some_and(|l| l.conn == conn)
        {
            p.link = None;
            if p.adopted && p.exit.is_none() {
                let reason = if p.stopping {
                    "stopped"
                } else {
                    "disconnected"
                };
                p.exit = Some(reason.into());
                p.push_log(true, format!("[host] adopted process exited: {reason}"));
            }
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

    /// Send every connected process a `files_changed` notice for `paths`, a page the
    /// files' bytes immediately before it.
    fn notify(&self, paths: Vec<String>) {
        // Read before the processes are locked, since files can be large. No page attaches
        // meanwhile: that takes the files lock, which the caller holds.
        let pages = self.lock().by_id.values().any(|p| p.url.is_some());
        let content = pages.then(|| self.content(paths.iter().cloned()));
        for p in self.lock().by_id.values_mut() {
            let Some(link) = &p.link else { continue };
            let mut problems = Vec::new();
            if p.url.is_some()
                && let Some((files, unreadable)) = &content
            {
                let _ = link.tx.send(HostMessage::Content {
                    files: files.clone(),
                });
                problems = unreadable.clone();
            }
            let _ = link.tx.send(HostMessage::FilesChanged {
                paths: paths.clone(),
            });
            for problem in problems {
                p.push_log(true, problem);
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
            let link = p.link.as_mut().ok_or_else(|| match &p.url {
                Some(url) => format!(
                    "process `{id}` has no page open; open {url}, or call read_logs if a page \
                     was open and closed"
                ),
                None => {
                    format!("process `{id}` is running but has not connected its control channel")
                }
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
        let timeout = call_timeout(tool);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err(format!("process `{id}` disconnected before answering")),
            Err(_) => {
                if let Some(link) = self.lock().by_id.get_mut(id).and_then(|p| p.link.as_mut()) {
                    link.pending.remove(&request);
                }
                Err(format!("process `{id}` did not answer within {timeout:?}"))
            }
        }
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn signal_pid(pid: u32, signal: &str) {
    let _ = std::process::Command::new("kill")
        .args([signal, &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Terminate an adopted native process by OS PID (`SIGTERM`, then `SIGKILL` if
/// still alive). Guards against signaling the dev host's own PID.
#[cfg(unix)]
async fn terminate_adopted_pid(pid: u32) {
    if pid == std::process::id() || !pid_alive(pid) {
        return;
    }
    signal_pid(pid, "-TERM");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while tokio::time::Instant::now() < deadline {
        if !pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if pid_alive(pid) {
        signal_pid(pid, "-KILL");
    }
}

#[cfg(not(unix))]
async fn terminate_adopted_pid(_pid: u32) {}

#[cfg(unix)]
fn terminate_adopted_pid_sync(pid: u32) {
    if pid == std::process::id() || !pid_alive(pid) {
        return;
    }
    signal_pid(pid, "-TERM");
    if pid_alive(pid) {
        std::thread::sleep(Duration::from_millis(50));
        if pid_alive(pid) {
            signal_pid(pid, "-KILL");
        }
    }
}

#[cfg(not(unix))]
fn terminate_adopted_pid_sync(_pid: u32) {}

/// The platform's program that opens `url` in the default browser.
fn opener(url: &str) -> Command {
    #[cfg(windows)]
    {
        // `start` is a `cmd` builtin; its first quoted argument is a window title. The
        // address is quoted as is, since `cmd` does not unquote as programs do and would
        // otherwise end the command at its `&`.
        let mut command = Command::new("cmd");
        command.raw_arg(format!("/C start \"\" \"{url}\""));
        command
    }
    #[cfg(not(windows))]
    {
        let program = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let mut command = Command::new(program);
        command.arg(url);
        command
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
