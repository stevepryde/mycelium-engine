//! Supervised process manager, log ring buffer, and tool dispatcher (`DEV-4`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mycelium_protocol::{
    DirectorFocusState, EngineConfig, HostMessage, Severity, ToolOutcome, WireDiagnostic,
};
use serde_json::{Value, json};
use tokio::process::Child;
use tokio::sync::oneshot;

use crate::compiler::{BuildStatusSnapshot, Compiler, SyncReport};
use crate::control::ControlLink;
use crate::watchdog::terminate_child;

pub const LOG_RING_CAPACITY: usize = 2_000;
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) type ChildHandle = Arc<tokio::sync::Mutex<Child>>;

#[derive(Clone, Debug)]
pub struct LogLine {
    pub is_error: bool,
    pub text: String,
}

pub(crate) struct ProcessRecord {
    pub id: String,
    pub role: String,
    pub browser: bool,
    pub pid: Option<u32>,
    pub data_dir: Option<PathBuf>,
    pub page_url: Option<String>,
    pub running: bool,
    pub exit_status: Option<String>,
    pub native_executable: Option<PathBuf>,
    pub last_recovery: Option<Instant>,
    pub child: Option<ChildHandle>,
    pub link: Option<ControlLink>,
    pub logs: VecDeque<LogLine>,
    pub director_focus: Option<DirectorFocusState>,
    pub director_route: Option<Arc<crate::delivery::DirectorRoute>>,
    pub last_pong_at: Option<Instant>,
    pub last_tick: u64,
    pub watchdog_restarts: u64,
}

impl ProcessRecord {
    pub(crate) fn push_log(&mut self, is_error: bool, text: String) {
        if self.logs.len() >= LOG_RING_CAPACITY {
            self.logs.pop_front();
        }
        self.logs.push_back(LogLine { is_error, text });
    }
}

pub(crate) struct HostInner {
    pub project_root: PathBuf,
    pub config: EngineConfig,
    pub control_url: String,
    pub web_origin: String,
    pub compiler: Arc<Compiler>,
    pub processes: Mutex<HashMap<String, ProcessRecord>>,
    pub deliveries: Arc<crate::delivery::Queues>,
    pub web_build: Arc<Mutex<()>>,
    pub edits: tokio::sync::watch::Sender<()>,
    pub rebuild_web: tokio::sync::watch::Sender<u64>,
    pub page_dirs: Mutex<HashMap<String, PathBuf>>,
    pub role_counters: Mutex<HashMap<String, u64>>,
    pub latest_focus: Mutex<Option<DirectorFocusState>>,
    pub next_request_id: AtomicU64,
    pub heartbeat_seq: AtomicU64,
    pub watchdog_timeout_override: Mutex<Option<Duration>>,
}

/// Shared coordinator for supervised processes, compilation, and WebSocket control hub.
#[derive(Clone)]
pub struct DevHost {
    pub(crate) inner: Arc<HostInner>,
}

impl DevHost {
    #[must_use]
    pub fn new(
        project_root: PathBuf,
        config: EngineConfig,
        control_url: String,
        web_origin: String,
    ) -> Self {
        let compiler = Arc::new(Compiler::new(project_root.clone()));
        Self {
            inner: Arc::new(HostInner {
                project_root,
                config,
                control_url,
                web_origin,
                compiler,
                processes: Mutex::new(HashMap::new()),
                deliveries: Arc::default(),
                web_build: Arc::default(),
                edits: tokio::sync::watch::channel(()).0,
                rebuild_web: tokio::sync::watch::channel(0).0,
                page_dirs: Mutex::new(HashMap::new()),
                role_counters: Mutex::new(HashMap::new()),
                latest_focus: Mutex::new(None),
                next_request_id: AtomicU64::new(1),
                heartbeat_seq: AtomicU64::new(1),
                watchdog_timeout_override: Mutex::new(None),
            }),
        }
    }

    /// Override the Hang Watchdog timeout (used in integration tests).
    pub fn set_watchdog_timeout(&self, timeout: Option<Duration>) {
        *self
            .inner
            .watchdog_timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = timeout;
    }

    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.inner.project_root
    }

    #[must_use]
    pub fn config(&self) -> &EngineConfig {
        &self.inner.config
    }

    #[must_use]
    pub fn control_url(&self) -> &str {
        &self.inner.control_url
    }

    #[must_use]
    pub fn web_origin(&self) -> &str {
        &self.inner.web_origin
    }

    #[must_use]
    pub fn compiler(&self) -> &Arc<Compiler> {
        &self.inner.compiler
    }

    #[must_use]
    pub fn page_dir(&self, role: &str) -> Option<PathBuf> {
        self.inner
            .page_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(role)
            .cloned()
    }

    #[must_use]
    pub fn build_status(&self) -> BuildStatusSnapshot {
        self.inner.compiler.status()
    }

    #[must_use]
    pub fn director_focus(&self, process: Option<&str>) -> Option<DirectorFocusState> {
        if let Some(id) = process {
            let guard = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = guard.get(id)
                && rec.director_focus.is_some()
            {
                return rec.director_focus.clone();
            }
        }
        self.inner
            .latest_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Register an external or test process slot so it can connect over the control WebSocket.
    pub fn register_external_process(&self, id: &str, role: &str, browser: bool) {
        let mut procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        procs
            .entry(id.to_string())
            .or_insert_with(|| ProcessRecord {
                id: id.to_string(),
                role: role.to_string(),
                browser,
                pid: None,
                data_dir: None,
                page_url: None,
                running: true,
                exit_status: None,
                native_executable: None,
                last_recovery: None,
                child: None,
                link: None,
                logs: VecDeque::new(),
                director_focus: None,
                director_route: None,
                last_pong_at: None,
                last_tick: 0,
                watchdog_restarts: 0,
            });
    }

    /// Synchronize pending file edits and broadcast `FilesChanged` / `SwapLogic` before
    /// any MCP tool call executes (`DEV-3`).
    pub async fn sync_before_tool(&self) -> Result<(), String> {
        let compiler = self.inner.compiler.clone();
        let report = tokio::task::spawn_blocking(move || compiler.sync_changes_detailed())
            .await
            .map_err(|e| format!("sync task failed: {e}"))?;
        self.broadcast_sync_report(&report);
        if let Some(rust) = report.rust
            && !rust.success
        {
            return Err(format_compile_errors(&rust.diagnostics));
        }
        if let Some(diags) = self.inner.compiler.active_build_failure() {
            return Err(format_compile_errors(&diags));
        }
        Ok(())
    }

    /// Synchronous helper for the background `notify` watcher.
    pub fn sync_from_watcher(&self) {
        let report = self.inner.compiler.sync_changes_detailed();
        self.broadcast_sync_report(&report);
        self.inner.edits.send_replace(());
    }

    pub(crate) fn broadcast_sync_report(&self, report: &SyncReport) {
        let procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Some(content) = &report.content {
            for rec in procs.values() {
                if let Some(link) = &rec.link {
                    if rec.browser {
                        let _ = link.tx.send(HostMessage::Content {
                            files: content.content_files.clone(),
                        });
                    }
                    let _ = link.tx.send(HostMessage::FilesChanged {
                        paths: content.paths.clone(),
                    });
                }
            }
        }

        if let Some(rust) = &report.rust {
            if rust.success
                && let Some(dylib_path) = &rust.dylib_path
            {
                if procs.values().any(|p| p.browser && p.running) {
                    self.inner.rebuild_web.send_replace(rust.generation);
                }
                let path_str = dylib_path.display().to_string();
                for rec in procs.values() {
                    if !rec.browser
                        && let Some(link) = &rec.link
                    {
                        let _ = link.tx.send(HostMessage::SwapLogic {
                            generation: rust.generation,
                            dylib_path: path_str.clone(),
                        });
                    }
                }
            } else if !rust.success {
                let err_count = rust
                    .diagnostics
                    .iter()
                    .filter(|d| d.severity == Severity::Error)
                    .count()
                    .max(1);
                for rec in procs.values() {
                    if let Some(link) = &rec.link {
                        let _ = link.tx.send(HostMessage::BuildDiagnostics {
                            error_count: err_count,
                        });
                    }
                }
            }
        }
    }

    /// List all configured roles and supervised processes.
    #[must_use]
    pub fn list_processes(&self) -> Value {
        let procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<_> = procs.values().collect();
        items.sort_by(|a, b| a.id.cmp(&b.id));
        let processes_json: Vec<Value> = items
            .into_iter()
            .map(|rec| {
                json!({
                    "id": rec.id,
                    "role": rec.role,
                    "browser": rec.browser,
                    "state": if rec.running { "running" } else { "exited" },
                    "exit_status": rec.exit_status,
                    "pid": rec.pid,
                    "connected": rec.link.is_some(),
                    "director_bound": rec.director_route.as_ref().and_then(|r| r.bound_thread()).is_some(),
                    "data_dir": rec.data_dir.as_ref().map(|p| p.display().to_string()),
                    "url": rec.page_url,
                    "last_tick": rec.last_tick,
                    "watchdog_restarts": rec.watchdog_restarts,
                })
            })
            .collect();

        json!({
            "project_root": self.inner.project_root.display().to_string(),
            "roles": self.inner.config.roles,
            "processes": processes_json,
        })
    }

    pub async fn stop_process(&self, process: Option<&str>) -> Result<Value, String> {
        let id = self.resolve_process_id(process)?;
        let (child_opt, link_tx) = {
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rec = procs
                .get_mut(&id)
                .ok_or_else(|| format!("unknown process `{id}`"))?;
            rec.running = false;
            (rec.child.take(), rec.link.take().map(|l| l.tx))
        };

        if let Some(tx) = link_tx {
            let _ = tx.send(HostMessage::Shutdown);
        }
        if let Some(child_arc) = child_opt {
            terminate_child(child_arc).await;
        }
        Ok(json!({ "stopped": id }))
    }

    pub async fn restart_process(&self, process: Option<&str>) -> Result<Value, String> {
        let id = self.resolve_process_id(process)?;
        let (role, route) = {
            let procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            procs
                .get(&id)
                .map(|r| (r.role.clone(), r.director_route.clone()))
                .ok_or_else(|| format!("unknown process `{id}`"))?
        };
        let _ = self.stop_process(Some(&id)).await?;
        let fresh = route
            .map(|r| crate::delivery::DirectorRoute::for_session(r.bound_thread()))
            .transpose()?;
        self.start_routed_process(&role, Some(&id), fresh)
            .await
            .map_err(crate::host_launch::LaunchError::message)
    }

    pub fn read_logs(
        &self,
        process: Option<&str>,
        tail: Option<usize>,
        errors_only: bool,
    ) -> Result<String, String> {
        let id = self.resolve_process_id(process)?;
        let procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let rec = procs
            .get(&id)
            .ok_or_else(|| format!("unknown process `{id}`"))?;
        let filtered: Vec<&str> = rec
            .logs
            .iter()
            .filter(|l| !errors_only || l.is_error)
            .map(|l| l.text.as_str())
            .collect();
        let limit = tail.unwrap_or(200);
        let start = filtered.len().saturating_sub(limit);
        Ok(filtered[start..].join("\n"))
    }

    pub async fn forward_tool(
        &self,
        process: Option<&str>,
        tool: &str,
        args: Value,
    ) -> Result<ToolOutcome, String> {
        let id = self.resolve_process_id(process)?;
        let (tx, pending_map) = {
            let procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rec = procs
                .get(&id)
                .ok_or_else(|| format!("unknown process `{id}`"))?;
            let link = rec
                .link
                .as_ref()
                .ok_or_else(|| format!("process `{id}` control channel is not connected"))?;
            (link.tx.clone(), link.pending.clone())
        };

        let req_id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();
        pending_map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(req_id, resp_tx);

        if tx
            .send(HostMessage::Request {
                id: req_id,
                tool: tool.to_string(),
                args,
            })
            .is_err()
        {
            pending_map
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id);
            return Err(format!("failed to send `{tool}` to process `{id}`"));
        }

        match tokio::time::timeout(TOOL_TIMEOUT, resp_rx).await {
            Ok(Ok(outcome)) => Ok(outcome),
            Ok(Err(_)) => Err(format!(
                "process `{id}` disconnected while answering `{tool}`"
            )),
            Err(_) => {
                pending_map
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&req_id);
                Err(format!("timed out waiting for `{tool}` from `{id}`"))
            }
        }
    }

    pub fn resolve_process_id(&self, requested: Option<&str>) -> Result<String, String> {
        let procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(id) = requested {
            if procs.contains_key(id) {
                return Ok(id.to_string());
            }
            return Err(format!("unknown process `{id}`"));
        }
        let running: Vec<&str> = procs
            .values()
            .filter(|r| r.running)
            .map(|r| r.id.as_str())
            .collect();
        if running.len() == 1 {
            return Ok(running[0].to_string());
        }
        if procs.len() == 1 {
            return Ok(procs.keys().next().unwrap().clone());
        }
        if procs.is_empty() {
            return Err("no game processes running; call `start_process` first".to_string());
        }
        Err("multiple processes exist; specify `process`".to_string())
    }

    pub async fn stop_all(&self) {
        let mut children: Vec<ChildHandle> = Vec::new();
        let mut senders = Vec::new();
        {
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for rec in procs.values_mut() {
                rec.running = false;
                if let Some(link) = rec.link.take() {
                    senders.push(link.tx);
                }
                if let Some(child) = rec.child.take() {
                    children.push(child);
                }
            }
        }
        for tx in senders {
            let _ = tx.send(HostMessage::Shutdown);
        }
        for child_arc in children {
            terminate_child(child_arc).await;
        }
    }

    pub fn kill_all_now(&self) {
        let mut procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for rec in procs.values_mut() {
            rec.running = false;
            if let Some(link) = rec.link.take() {
                let _ = link.tx.send(HostMessage::Shutdown);
            }
            if let Some(child_arc) = rec.child.take()
                && let Ok(mut guard) = child_arc.try_lock()
            {
                let _ = guard.start_kill();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn inject_failed_build_for_test(&self, diagnostics: Vec<WireDiagnostic>) {
        self.inner.compiler.set_build_failure_for_test(diagnostics);
    }
}

pub(crate) fn format_compile_errors(diags: &[WireDiagnostic]) -> String {
    if diags.is_empty() {
        return "build failed with unknown error".to_string();
    }
    diags
        .iter()
        .map(|d| {
            let sev = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            let loc = match (&d.file, d.line, d.column) {
                (Some(f), Some(l), Some(c)) => format!("{f}:{l}:{c}: "),
                (Some(f), Some(l), None) => format!("{f}:{l}: "),
                _ => String::new(),
            };
            format!("{sev}: {loc}{}", d.message)
        })
        .collect::<Vec<_>>()
        .join("\n")
}
