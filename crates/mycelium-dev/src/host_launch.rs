//! Process launching (`start_process`, native & browser builds, and stdout/stderr readers).

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mycelium_protocol::{
    ENV_CONTROL_URL, ENV_DATA_DIR, ENV_PROCESS_ID, QUERY_CONTROL_URL, QUERY_PROCESS_ID, RoleConfig,
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::export::build_browser_page;
use crate::host::{DevHost, ProcessRecord, format_compile_errors};
use crate::watchdog::build_native_shell;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) enum LaunchError {
    Build(String),
    Other(String),
}

impl From<String> for LaunchError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<&str> for LaunchError {
    fn from(message: &str) -> Self {
        Self::Other(message.into())
    }
}

impl LaunchError {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Build(message) | Self::Other(message) => message,
        }
    }
}

impl DevHost {
    pub async fn start_process(&self, role: &str, name: Option<&str>) -> Result<Value, String> {
        self.start_process_with_thread(role, name, None).await
    }

    pub async fn start_process_with_thread(
        &self,
        role: &str,
        name: Option<&str>,
        director_thread: Option<&str>,
    ) -> Result<Value, String> {
        let route = crate::delivery::DirectorRoute::for_launch(director_thread)?;
        self.start_routed_process(role, name, route)
            .await
            .map_err(LaunchError::message)
    }

    pub(crate) async fn start_routed_process(
        &self,
        role: &str,
        name: Option<&str>,
        route: Option<Arc<crate::delivery::DirectorRoute>>,
    ) -> Result<Value, LaunchError> {
        let role_cfg = self.inner.config.roles.get(role).cloned().ok_or_else(|| {
            let known: Vec<&str> = self.inner.config.roles.keys().map(String::as_str).collect();
            format!("unknown role `{role}`; defined roles: {}", known.join(", "))
        })?;

        let id = match name {
            Some(custom) => {
                validate_process_id(custom)?;
                custom.to_string()
            }
            None => self.allocate_process_id(role),
        };

        {
            let procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = procs.get(&id)
                && existing.running
            {
                return Err(format!("process `{id}` is already running").into());
            }
        }

        if role_cfg.browser {
            self.start_browser_process(&id, role, &role_cfg, route)
                .await
        } else {
            self.start_native_process(&id, role, &role_cfg, route).await
        }
    }

    async fn start_browser_process(
        &self,
        id: &str,
        role: &str,
        role_cfg: &RoleConfig,
        route: Option<Arc<crate::delivery::DirectorRoute>>,
    ) -> Result<Value, LaunchError> {
        let root = self.inner.project_root.clone();
        let role_owned = role.to_string();
        let cfg_clone = role_cfg.clone();
        let title = self.inner.config.title.clone();
        let web_build = self.inner.web_build.clone();
        let page_dir = tokio::task::spawn_blocking(move || {
            let _guard = web_build.lock().unwrap_or_else(|e| e.into_inner());
            build_browser_page(&root, &role_owned, &cfg_clone, &title)
        })
        .await
        .map_err(|e| format!("browser build task failed: {e}"))?
        .map_err(LaunchError::Build)?;

        self.inner
            .page_dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(role.to_string(), page_dir.clone());

        let encoded_ws = utf8_percent_encode(&self.inner.control_url, NON_ALPHANUMERIC).to_string();
        let encoded_id = utf8_percent_encode(id, NON_ALPHANUMERIC).to_string();
        let url = format!(
            "{}/{role}/?{QUERY_CONTROL_URL}={encoded_ws}&{QUERY_PROCESS_ID}={encoded_id}",
            self.inner.web_origin
        );

        {
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let entry = procs
                .entry(id.to_string())
                .or_insert_with(|| ProcessRecord {
                    id: id.to_string(),
                    role: role.to_string(),
                    browser: true,
                    pid: None,
                    data_dir: None,
                    page_url: Some(url.clone()),
                    running: true,
                    exit_status: None,
                    child: None,
                    link: None,
                    logs: VecDeque::new(),
                    director_focus: None,
                    director_route: None,
                    last_pong_at: None,
                    last_tick: 0,
                    watchdog_restarts: 0,
                    native_executable: None,
                    last_recovery: None,
                });
            entry.native_executable = None;
            entry.last_recovery = None;
            entry.role = role.to_string();
            entry.browser = true;
            entry.link = None;
            entry.last_pong_at = None;
            entry.director_route = route.clone();
            entry.page_url = Some(url.clone());
            entry.running = true;
            entry.exit_status = None;
        }

        Ok(json!({
            "id": id,
            "role": role,
            "browser": true,
            "url": url,
            "director_bound": route.as_ref().and_then(|r| r.bound_thread()).is_some(),
            "page_dir": page_dir.display().to_string(),
        }))
    }

    async fn start_native_process(
        &self,
        id: &str,
        role: &str,
        role_cfg: &RoleConfig,
        route: Option<Arc<crate::delivery::DirectorRoute>>,
    ) -> Result<Value, LaunchError> {
        let root = self.inner.project_root.clone();
        let package = role_cfg.package.clone();
        let exe_path = tokio::task::spawn_blocking(move || build_native_shell(&root, &package))
            .await
            .map_err(|e| format!("build task failed: {e}"))?
            .map_err(LaunchError::Build)?;

        if self
            .inner
            .project_root
            .join("crates/game-logic-dylib/Cargo.toml")
            .is_file()
            && self.inner.compiler.current_dylib().is_none()
        {
            let compiler = self.inner.compiler.clone();
            let res = tokio::task::spawn_blocking(move || compiler.build_dev_hot())
                .await
                .map_err(|e| format!("dev-hot build task failed: {e}"))?;
            if !res.success {
                return Err(LaunchError::Build(format_compile_errors(&res.diagnostics)));
            }
        }

        let data_dir = self.inner.project_root.join(".mycelium/data").join(id);
        std::fs::create_dir_all(&data_dir)
            .map_err(|e| format!("creating {}: {e}", data_dir.display()))?;

        // Register the child under the same lock as spawn. Even a very fast
        // Hello must see the new PID, rather than the previous launch.
        {
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let rec = procs
                .entry(id.to_string())
                .or_insert_with(|| ProcessRecord {
                    id: id.to_string(),
                    role: role.to_string(),
                    browser: false,
                    pid: None,
                    data_dir: None,
                    page_url: None,
                    running: false,
                    exit_status: None,
                    child: None,
                    link: None,
                    logs: VecDeque::new(),
                    director_focus: None,
                    director_route: None,
                    last_pong_at: None,
                    last_tick: 0,
                    watchdog_restarts: 0,
                    native_executable: None,
                    last_recovery: None,
                });
            if rec.running {
                return Err(format!("process `{id}` is already running").into());
            }
            rec.role = role.to_string();
            rec.browser = false;
            rec.director_route = route.clone();
            rec.data_dir = Some(data_dir.clone());
            rec.page_url = None;
            rec.native_executable = Some(exe_path);
            rec.last_recovery = None;
            self.spawn_native_child(rec)?;
        }

        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let (connected, pid) = loop {
            {
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let rec = procs.get_mut(id).ok_or("process removed during launch")?;
                self.poll_native_exit(rec);
                if !rec.running {
                    return Err(format!(
                        "process `{id}` exited before connecting to control channel ({})",
                        rec.exit_status.as_deref().unwrap_or("stopped")
                    )
                    .into());
                }
                if rec.link.is_some() || Instant::now() >= deadline {
                    break (rec.link.is_some(), rec.pid);
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };

        Ok(json!({
            "id": id,
            "role": role,
            "browser": false,
            "pid": pid,
            "connected": connected,
            "director_bound": route.as_ref().and_then(|r| r.bound_thread()).is_some(),
            "data_dir": data_dir.display().to_string(),
        }))
    }

    /// Cold launch and watchdog recovery both start the last built binary.
    /// The running host supplies its last good logic on the new connection,
    /// even if the source on disk no longer compiles.
    pub(crate) fn spawn_native_child(
        &self,
        rec: &mut ProcessRecord,
    ) -> Result<crate::host::ChildHandle, String> {
        let id = &rec.id;
        let exe_path = rec
            .native_executable
            .as_ref()
            .ok_or("missing native executable")?;
        let data_dir = rec
            .data_dir
            .as_ref()
            .ok_or("missing native data directory")?;
        let mut cmd = Command::new(exe_path);
        cmd.current_dir(&self.inner.project_root)
            .args(&self.config().roles[&rec.role].args)
            .env(ENV_CONTROL_URL, &self.inner.control_url)
            .env(ENV_PROCESS_ID, id)
            .env(ENV_DATA_DIR, data_dir)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(route) = &rec.director_route {
            cmd.env("MYCELIUM_DIRECTOR_TICKET", &route.ticket);
        } else {
            cmd.env_remove("MYCELIUM_DIRECTOR_TICKET");
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawning {}: {e}", exe_path.display()))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child = Arc::new(tokio::sync::Mutex::new(child));
        rec.pid = pid;
        rec.running = true;
        rec.exit_status = None;
        rec.child = Some(child.clone());
        rec.link = None;
        // Include startup in hang detection, even before the first Hello.
        rec.last_pong_at = Some(Instant::now());
        rec.last_tick = 0;
        rec.director_focus = None;
        if let Some(out) = stdout {
            self.spawn_log_reader(id.to_string(), false, out);
        }
        if let Some(err) = stderr {
            self.spawn_log_reader(id.to_string(), true, err);
        }
        Ok(child)
    }

    fn spawn_log_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
        &self,
        id: String,
        is_err: bool,
        reader: R,
    ) {
        let host = self.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut procs = host
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(&id) {
                    let prefixed = if is_err {
                        format!("[stderr] {line}")
                    } else {
                        line
                    };
                    rec.push_log(is_err, prefixed);
                }
            }
        });
    }

    fn allocate_process_id(&self, role: &str) -> String {
        let mut counters = self
            .inner
            .role_counters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let counter = counters.entry(role.to_string()).or_insert(0);
        loop {
            *counter += 1;
            let candidate = format!("{role}-{counter}");
            if !procs.contains_key(&candidate) {
                return candidate;
            }
        }
    }
}

fn validate_process_id(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return Err(format!(
            "invalid process name `{name}`: must be 1..=64 ASCII alphanumeric, `-`, or `_` characters"
        ));
    }
    Ok(())
}
