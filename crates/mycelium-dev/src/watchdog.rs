//! Hang Watchdog (`HOT-5`) and native shell build helpers.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mycelium_protocol::{HostMessage, Severity, WireDiagnostic};
use serde_json::Value;

use crate::compiler::parse_rustc_json_diagnostics;
use crate::host::{ChildHandle, DevHost, format_compile_errors};

const STOP_GRACE: Duration = Duration::from_secs(3);

struct WedgedProcess {
    id: String,
    role: String,
    thread: Option<String>,
    pid: Option<u32>,
    child: Option<ChildHandle>,
}

impl DevHost {
    /// Spawn the periodic Hang Watchdog loop (`HOT-5`).
    pub fn spawn_watchdog(&self) -> tokio::task::JoinHandle<()> {
        let host = self.clone();
        tokio::spawn(async move {
            loop {
                let threshold = host.watchdog_threshold();
                let tick =
                    (threshold / 4).clamp(Duration::from_millis(20), Duration::from_millis(250));
                tokio::time::sleep(tick).await;
                host.watchdog_step(threshold).await;
            }
        })
    }

    fn watchdog_threshold(&self) -> Duration {
        if let Some(override_dur) = *self
            .inner
            .watchdog_timeout_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return override_dur;
        }
        let ms = self.inner.config.watchdog_ms.saturating_mul(4).max(2000);
        Duration::from_millis(ms)
    }

    async fn watchdog_step(&self, threshold: Duration) {
        let seq = self.inner.heartbeat_seq.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let mut wedged: Vec<WedgedProcess> = Vec::new();

        {
            let procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for rec in procs.values() {
                if rec.browser || !rec.running {
                    continue;
                }
                let Some(link) = &rec.link else {
                    continue;
                };
                if let Some(last_pong) = rec.last_pong_at
                    && now.duration_since(last_pong) > threshold
                {
                    wedged.push(WedgedProcess {
                        id: rec.id.clone(),
                        role: rec.role.clone(),
                        thread: rec
                            .director_route
                            .as_ref()
                            .map(|route| route.thread.clone()),
                        pid: rec.pid,
                        child: rec.child.clone(),
                    });
                } else {
                    let _ = link.tx.send(HostMessage::HeartbeatPing { seq });
                }
            }
        }

        for item in wedged {
            let sample_trace = sample_hung_process(item.pid).await;
            let msg = match &sample_trace {
                Some(trace) => format!(
                    "watchdog: process `{}` hung (> {} ms without HeartbeatPong); stack sample:\n{trace}",
                    item.id,
                    threshold.as_millis()
                ),
                None => format!(
                    "watchdog: process `{}` hung (> {} ms without HeartbeatPong); terminating and respawning",
                    item.id,
                    threshold.as_millis()
                ),
            };
            self.inner
                .compiler
                .record_runtime_diagnostic(WireDiagnostic {
                    severity: Severity::Error,
                    message: msg.clone(),
                    file: None,
                    line: None,
                    column: None,
                });
            {
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(&item.id) {
                    rec.push_log(true, msg);
                    rec.running = false;
                    rec.link = None;
                    rec.child = None;
                    rec.watchdog_restarts += 1;
                }
            }
            if let Some(child_arc) = item.child {
                terminate_child(child_arc).await;
            }
            let _ = self
                .start_process_with_thread(&item.role, Some(&item.id), item.thread.as_deref())
                .await;
        }
    }
}

pub(crate) async fn terminate_child(child_arc: ChildHandle) {
    let mut child = child_arc.lock().await;
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(STOP_GRACE, child.wait()).await;
}

async fn sample_hung_process(pid: Option<u32>) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let pid = pid?;
        let fut = tokio::process::Command::new("/usr/bin/sample")
            .args([&pid.to_string(), "1", "1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), fut).await {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let lines: Vec<&str> = combined.lines().take(60).collect();
            if !lines.is_empty() {
                return Some(lines.join("\n"));
            }
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

pub(crate) fn build_native_shell(project_root: &Path, package: &str) -> Result<PathBuf, String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let output = std::process::Command::new(cargo)
        .current_dir(project_root)
        .args([
            "build",
            "--profile",
            "dev-hot",
            "-p",
            package,
            "--features",
            "dev-hot",
            "--message-format=json",
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("failed to run cargo build for `{package}`: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let diags = parse_rustc_json_diagnostics(&stdout);
        if !diags.is_empty() {
            return Err(format_compile_errors(&diags));
        }
        return Err(format!(
            "cargo build of `{package}` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    find_bin_artifact(&stdout, package)
        .ok_or_else(|| format!("cargo build of `{package}` produced no binary artifact"))
}

fn find_bin_artifact(stdout: &str, package: &str) -> Option<PathBuf> {
    let mut found = None;
    for line in stdout.lines() {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let is_bin = val
            .get("target")
            .and_then(|t| t.get("kind"))
            .and_then(Value::as_array)
            .is_some_and(|k| k.iter().any(|item| item.as_str() == Some("bin")));
        if !is_bin {
            continue;
        }
        if let Some(exe) = val.get("executable").and_then(Value::as_str) {
            let name = val
                .get("target")
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str);
            if name == Some(package) || found.is_none() {
                found = Some(PathBuf::from(exe));
            }
        }
    }
    found
}
