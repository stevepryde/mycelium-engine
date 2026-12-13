//! `DevHost` WebSocket message handlers (`DEV-2`, `DIR-4`, `HOT-4`).

use std::time::Instant;

use mycelium_protocol::{GameMessage, HostMessage, LogLevel, Severity, WireDiagnostic};

use crate::compiler::RuntimePanicRecord;
use crate::control::ControlLink;
use crate::host::DevHost;

impl DevHost {
    pub(crate) fn attach_connection(
        &self,
        id: &str,
        role: &str,
        pid: Option<u32>,
        link: ControlLink,
        proof: Option<&mycelium_protocol::wire::BrowserProof>,
    ) -> Result<(), String> {
        let is_browser = {
            let procs = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(rec) = procs.get(id) else {
                return Err(format!(
                    "unknown process id `{id}`; start it via DevHost first"
                ));
            };
            if !self.role_matches(&rec.role, role) {
                return Err(format!(
                    "process `{id}` expected role `{}`, got `{role}`",
                    rec.role
                ));
            }
            rec.browser
        };
        let initial_files = if is_browser {
            Some(self.inner.compiler.all_content_files())
        } else {
            None
        };

        let mut procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(rec) = procs.get_mut(id) else {
            return Err(format!(
                "unknown process id `{id}`; start it via DevHost first"
            ));
        };
        if !self.role_matches(&rec.role, role) {
            return Err(format!(
                "process `{id}` expected role `{}`, got `{role}`",
                rec.role
            ));
        }
        if !rec.running || (rec.child.is_some() && rec.pid != pid) {
            return Err(format!("process `{id}` does not match the current launch"));
        }
        if rec.browser
            && let Some(route) = &rec.director_route
        {
            if !route.browser_launch.accepts(proof) {
                return Err("This Director session belongs to a different browser launch".into());
            }
        } else if proof.is_some() {
            return Err("No matching browser launch".into());
        }
        if pid.is_some() {
            rec.pid = pid;
        }
        rec.running = true;
        rec.last_pong_at = Some(Instant::now());
        let _ = link.tx.send(HostMessage::Welcome);
        if let Some(files) = initial_files {
            let _ = link.tx.send(HostMessage::Content { files });
        } else if !rec.browser
            && let Some((gen_num, path)) = self.inner.compiler.current_dylib()
        {
            let _ = link.tx.send(HostMessage::SwapLogic {
                generation: gen_num,
                dylib_path: path.display().to_string(),
            });
        }
        if let Some(errors) = self.inner.compiler.active_build_failure() {
            let error_count = errors
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .count()
                .max(1);
            let _ = link.tx.send(HostMessage::BuildDiagnostics { error_count });
        }
        rec.link = Some(link);
        Ok(())
    }

    fn role_matches(&self, expected_role: &str, reported_role: &str) -> bool {
        if expected_role == reported_role {
            return true;
        }
        let Some(role_cfg) = self.inner.config.roles.get(expected_role) else {
            return false;
        };
        let client_pkg = crate::export::client_package(&self.inner.config);
        let server_pkg = crate::export::server_package(&self.inner.config);
        let is_client_shell = role_cfg.package == "client"
            || (role_cfg.package == client_pkg && client_pkg != server_pkg)
            || role_cfg.browser
            || role_cfg.args.iter().any(|a| a == "--connect");
        let is_server_shell = role_cfg.package == "server"
            || (role_cfg.package == server_pkg && server_pkg != client_pkg)
            || role_cfg.args.iter().any(|a| a == "--listen");

        if is_client_shell {
            matches!(reported_role, "client" | "standalone")
        } else if is_server_shell {
            reported_role == "server"
        } else {
            false
        }
    }

    pub(crate) fn handle_game_message(&self, id: &str, conn_id: u64, msg: GameMessage) {
        match msg {
            // Browser annotation edits require the origin and session of the socket.
            GameMessage::Hello(_)
            | GameMessage::BrowserHello { .. }
            | GameMessage::BrowserAnnotations { .. } => {}
            GameMessage::Response {
                id: req_id,
                outcome,
            } => {
                let sender = {
                    let procs = self
                        .inner
                        .processes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    procs
                        .get(id)
                        .and_then(|r| r.link.as_ref())
                        .filter(|l| l.conn_id == conn_id)
                        .and_then(|l| {
                            l.pending
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&req_id)
                        })
                };
                if let Some(tx) = sender {
                    let _ = tx.send(outcome);
                }
            }
            GameMessage::Log { level, message } => {
                let is_err = matches!(level, LogLevel::Error);
                let tag = match level {
                    LogLevel::Info => "info",
                    LogLevel::Warn => "warn",
                    LogLevel::Error => "error",
                };
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id) {
                    rec.push_log(is_err, format!("[{tag}] {message}"));
                }
            }
            GameMessage::Diagnostic(diag) => {
                let is_err = matches!(diag.severity, Severity::Error);
                let loc = match (&diag.file, diag.line, diag.column) {
                    (Some(f), Some(l), Some(c)) => format!("{f}:{l}:{c}: "),
                    (Some(f), Some(l), None) => format!("{f}:{l}: "),
                    (Some(f), None, _) => format!("{f}: "),
                    _ => String::new(),
                };
                let formatted = format!("[diag] {loc}{}", diag.message);
                self.inner.compiler.record_runtime_diagnostic(diag);
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id) {
                    rec.push_log(is_err, formatted);
                }
            }
            GameMessage::LogicSwapped {
                generation,
                tick,
                migrated_components,
                notices,
            } => {
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id) {
                    rec.last_tick = tick;
                    rec.push_log(
                        false,
                        format!(
                            "[hot] swapped logic gen={generation} at tick={tick} migrated={:?} notices={:?}",
                            migrated_components, notices
                        ),
                    );
                }
            }
            GameMessage::SystemPanicked {
                tick,
                system_slug,
                message,
                rolled_back,
            } => {
                self.inner
                    .compiler
                    .record_runtime_panic(RuntimePanicRecord {
                        process_id: id.to_string(),
                        tick,
                        system_slug: system_slug.clone(),
                        message: message.clone(),
                        rolled_back,
                    });
                self.inner.compiler.record_runtime_diagnostic(WireDiagnostic {
                    severity: Severity::Error,
                    message: format!(
                        "system `{system_slug}` panicked at tick {tick} (rolled_back={rolled_back}): {message}"
                    ),
                    file: None,
                    line: None,
                    column: None,
                });
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id) {
                    rec.last_tick = tick;
                    rec.push_log(
                        true,
                        format!("[panic] `{system_slug}` @ tick {tick}: {message}"),
                    );
                }
            }
            GameMessage::DirectorInstruction {
                id: annotation,
                revision,
                ticket,
            } => {
                self.deliver_instruction(id, conn_id, annotation, revision, &ticket);
            }
            GameMessage::DirectorFocus(focus) => {
                *self
                    .inner
                    .latest_focus
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(focus.clone());
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id) {
                    rec.last_tick = focus.tick;
                    rec.director_focus = Some(focus);
                }
            }
            GameMessage::HeartbeatPong { seq: _, tick } => {
                let mut procs = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = procs.get_mut(id)
                    && rec
                        .link
                        .as_ref()
                        .is_some_and(|link| link.conn_id == conn_id)
                {
                    rec.last_pong_at = Some(Instant::now());
                    rec.last_tick = tick;
                }
            }
        }
    }

    pub(crate) fn record_protocol_error(&self, id: &str, err: &str) {
        let mut procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = procs.get_mut(id) {
            rec.push_log(true, format!("[protocol-error] {err}"));
        }
    }

    pub(crate) fn detach_connection(&self, id: &str, conn_id: u64, reason: Option<&str>) {
        let mut procs = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = procs.get_mut(id)
            && rec.link.as_ref().is_some_and(|l| l.conn_id == conn_id)
        {
            if let Some(link) = rec.link.take() {
                link.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
            }
            if let Some(r) = reason {
                rec.push_log(false, format!("[control] disconnected: {r}"));
            }
        }
    }
}
