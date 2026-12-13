//! Hang Watchdog (`HOT-5`) and native shell build helpers.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mycelium_protocol::{HostMessage, Severity, WireDiagnostic};
use serde_json::Value;

use crate::compiler::parse_rustc_json_diagnostics;
use crate::host::{ChildHandle, DevHost, ProcessRecord, format_compile_errors};

const STOP_GRACE: Duration = Duration::from_secs(3);

// A bad startup state or a persistent bug must not open windows in a loop.
const RECOVERY_COOLDOWN: Duration = Duration::from_secs(30);

struct WedgedProcess {
    id: String,
    pid: Option<u32>,
    last_pong: Instant,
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
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for rec in procs.values_mut() {
                if rec.browser || !rec.running {
                    continue;
                }
                self.poll_native_exit(rec);
                if !rec.running {
                    continue;
                }
                if let Some(last_pong) = rec.last_pong_at
                    && now.duration_since(last_pong) > threshold
                    && (rec.link.is_some() || rec.child.is_some())
                {
                    wedged.push(WedgedProcess {
                        id: rec.id.clone(),
                        pid: rec.pid,
                        last_pong,
                        child: rec.child.clone(),
                    });
                } else if let Some(link) = &rec.link {
                    let _ = link.tx.send(HostMessage::HeartbeatPing { seq });
                }
            }
        }

        for item in wedged {
            let sample_trace = sample_hung_process(item.pid).await;
            {
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                // Sampling can take seconds. Respect a late heartbeat, a clean
                // window close, or an explicit stop/restart in the meantime.
                let Some(rec) = procs.get_mut(&item.id) else {
                    continue;
                };
                if !rec.running || rec.pid != item.pid || rec.last_pong_at != Some(item.last_pong) {
                    continue;
                }
                self.poll_native_exit(rec);
                if !rec.running || rec.pid != item.pid {
                    continue;
                }
            }
            if let Some(child) = item.child {
                terminate_child(child).await;
            }
            let mut procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(rec) = procs.get_mut(&item.id)
                && rec.running
                && rec.pid == item.pid
            {
                rec.running = false;
                rec.link = None;
                rec.child = None;
                rec.pid = None;
                let mut reason = format!(
                    "hung (> {} ms without HeartbeatPong)",
                    threshold.as_millis()
                );
                if let Some(trace) = sample_trace {
                    reason.push_str(&format!("; stack sample:\n{trace}"));
                }
                self.recover_native(rec, reason);
            }
        }
    }

    pub(crate) fn poll_native_exit(&self, rec: &mut ProcessRecord) {
        // A crashed game usually loses its socket before this tick.
        // Check the actual child even when the control link is gone.
        if let Some(status) = rec
            .child
            .as_ref()
            .and_then(|child| child.try_lock().ok()?.try_wait().ok().flatten())
        {
            let unexpected = !status.success() && rec.last_pong_at.is_some();
            rec.running = false;
            rec.link = None;
            rec.child = None;
            rec.pid = None;
            rec.exit_status = Some(status.to_string());
            if unexpected {
                self.recover_native(rec, format!("exited unexpectedly ({status})"));
            }
        }
    }

    fn recover_native(&self, rec: &mut ProcessRecord, reason: String) {
        let mut msg = format!("watchdog: process `{}` {reason}", rec.id);
        // A repeatedly hung game can consume the entire cooldown while
        // unresponsive. Count only time up to its last actual heartbeat.
        if rec
            .last_recovery
            .zip(rec.last_pong_at)
            .is_some_and(|(last, healthy)| {
                healthy.saturating_duration_since(last) < RECOVERY_COOLDOWN
            })
        {
            msg.push_str(". Repeated failure. Automatic restart paused.");
        } else {
            rec.watchdog_restarts += 1;
            rec.last_recovery = Some(Instant::now());
            if rec.native_executable.is_some() {
                match self.spawn_native_child(rec) {
                    Ok(_) => msg.push_str(". Restarted the last built game."),
                    Err(error) => msg.push_str(&format!(". Restart failed: {error}")),
                }
            }
        }
        rec.push_log(true, msg.clone());
        self.inner
            .compiler
            .record_runtime_diagnostic(WireDiagnostic {
                severity: Severity::Error,
                message: msg,
                file: None,
                line: None,
                column: None,
            });
    }
}

pub(crate) async fn terminate_child(child_arc: ChildHandle) {
    let mut child = child_arc.lock().await;
    // Give the game time to handle Shutdown and flush its save slot.
    if matches!(
        tokio::time::timeout(Duration::from_secs(1), child.wait()).await,
        Ok(Ok(_))
    ) {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::control::ControlLink;
    use crate::delivery::DirectorRoute;
    use mycelium_protocol::EngineConfig;
    use tokio::sync::mpsc;

    // A disconnected socket is ambiguous. Only the child's exit status
    // distinguishes an ordinary window close from a crash.
    #[tokio::test]
    async fn recover_disconnected_crash_once_and_respect_clean_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = EngineConfig::default();
        config.roles.get_mut("standalone").unwrap().args = vec![
            "-c".into(),
            "test -n \"$MYCELIUM_DIRECTOR_TICKET\" || exit 42; test -e close && exit 0; exit 1"
                .into(),
        ];
        let host = DevHost::new(dir.path().into(), config, String::new(), String::new());
        host.register_external_process("play", "standalone", false);
        let start = || {
            let mut processes = host.inner.processes.lock().unwrap();
            let game = processes.get_mut("play").unwrap();
            game.native_executable = Some("/bin/sh".into());
            game.data_dir = Some(dir.path().into());
            game.director_route = DirectorRoute::for_launch(Some("active")).unwrap();
            game.last_recovery = None;
            host.spawn_native_child(game).unwrap()
        };

        let mut child = start();
        for conn_id in 1..=3 {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let pid = child.lock().await.id();
            host.attach_connection(
                "play",
                "standalone",
                pid,
                ControlLink {
                    conn_id,
                    tx,
                    pending: Default::default(),
                },
                None,
            )
            .unwrap();
            assert!(matches!(rx.recv().await, Some(HostMessage::Welcome)));
            host.detach_connection("play", conn_id, None);
            let exit = child.lock().await.wait().await.unwrap();
            assert_eq!(exit.code(), Some(if conn_id == 3 { 0 } else { 1 }));
            host.watchdog_step(Duration::from_secs(60)).await;
            let restarted = host.inner.processes.lock().unwrap()["play"].child.clone();
            match conn_id {
                1 => child = restarted.expect("the host should recover the first crash"),
                2 => {
                    assert!(restarted.is_none(), "a crash loop must stop");
                    std::fs::write(dir.path().join("close"), "").unwrap();
                    child = start();
                }
                _ => assert!(restarted.is_none(), "a clean close must stay closed"),
            }
        }
    }
}
