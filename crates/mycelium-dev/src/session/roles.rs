//! Resolve the requested window in the owning host, including MCP-launched games.
use super::{Action, DevHost, Reply, Request, SocketAddr};
use crate::delivery::DirectorRoute;
use crate::host_launch::LaunchError;
use mycelium_protocol::{AgentConnection, AgentStatus, HostMessage};
use std::collections::HashMap;
use std::fmt::Write;
use std::time::Duration;

impl DevHost {
    pub(super) async fn session_request(
        &self,
        addr: SocketAddr,
        request: &Request,
    ) -> Result<Reply, LaunchError> {
        if request
            .port
            .is_some_and(|port| port != 0 && port != addr.port())
        {
            return Err(format!(
                "This checkout already uses port {}. Stop it before changing ports.",
                addr.port()
            )
            .into());
        }
        let role = match request.action {
            Action::Native => Some("standalone"),
            Action::Web => Some("web"),
            _ => None,
        };
        let mut open_url = None;
        if let Some(role) = role {
            let id = self.ensure_game(role, request.thread.as_deref()).await?;
            if role == "web" {
                let mut processes = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let game = processes
                    .get_mut(&id)
                    .ok_or("Browser process disappeared")?;
                if game.link.is_none() {
                    // A closed tab cannot share sessionStorage with its replacement.
                    let starting = game.last_pong_at.is_none()
                        && game
                            .director_route
                            .as_ref()
                            .is_some_and(|r| r.browser_launch.issued());
                    if !starting {
                        if let Some(route) = &game.director_route
                            && route.browser_launch.issued()
                        {
                            game.director_route =
                                Some(DirectorRoute::for_session(route.bound_thread())?);
                            game.last_pong_at = None;
                        }
                        open_url = game.page_url.clone();
                    }
                }
            }
        }
        let mut summary = format!("{} · http://{addr}/mcp", self.config().title);
        if self.inner.compiler.active_build_failure().is_some() {
            summary.push_str("\nBuild failed. Watching for edits.");
        }
        let snapshot = self.list_processes();
        let mut statuses = HashMap::new();
        for record in snapshot["processes"].as_array().into_iter().flatten() {
            let id = record["id"].as_str().unwrap_or_default();
            if record["state"] != "running" {
                let _ = write!(summary, "\n{id} · stopped");
                continue;
            }
            let state = if record["connected"] == true {
                "connected"
            } else if record["browser"] == true {
                "waiting for tab"
            } else {
                "connecting"
            };
            let _ = write!(summary, "\n{id} · {state}");
            if let Some(pid) = record["pid"].as_u64() {
                let _ = write!(summary, " · PID {pid}");
            }
            if let Some(url) = record["url"].as_str() {
                let _ = write!(summary, " · {url}");
            }
            if record["role"] == "server" {
                continue;
            }
            let status = self.status_for(id, &mut statuses).await;
            let label = match status.connection {
                AgentConnection::Offline => "offline",
                AgentConnection::Busy => "busy",
                AgentConnection::NeedsInput => "needs input",
                AgentConnection::Connected => "connected",
            };
            let _ = write!(summary, "\n  Agent {label} · {} queued", status.queued);
            if let Some(text) = status.active {
                let text: String = text.chars().filter(|c| !c.is_control()).take(160).collect();
                let _ = write!(summary, "\n  Working on {text}");
            }
        }
        if snapshot["processes"].as_array().is_none_or(Vec::is_empty) {
            summary.push_str("\nHost only");
        }
        Ok(Reply { summary, open_url })
    }

    async fn ensure_game(&self, role: &str, thread: Option<&str>) -> Result<String, LaunchError> {
        let existing = {
            let processes = self
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut games = processes
                .values()
                .filter(|game| game.running && game.role == role);
            let first = games.next().map(|game| {
                (
                    game.id.clone(),
                    game.director_route
                        .as_ref()
                        .map(|route| route.thread.clone()),
                )
            });
            if games.next().is_some() {
                return Err(format!(
                    "Multiple {role} games running. Select the intended process with MCP."
                )
                .into());
            }
            first
        };
        if let Some((id, bound)) = existing {
            if let Some(thread) = thread
                && bound.as_deref() != Some(thread)
            {
                if bound.is_none() {
                    return Err(format!(
                        "{id} is running without agent credentials. Use myce stop before starting a connected session."
                    ).into());
                }
                let status = self.agent_status(&id).await;
                let mut processes = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let game = processes.get_mut(&id).ok_or("Game stopped")?;
                let old = game.director_route.as_ref().ok_or("Game disconnected")?;
                if (old.bound_thread().is_some() && status.connection != AgentConnection::Connected)
                    || !self.inner.deliveries.queue_idle(&old.thread)
                    || Some(&old.thread) != bound.as_ref()
                {
                    return Err(format!(
                        "{id} is bound to another thread. Reconnect it and finish its work first."
                    )
                    .into());
                }
                game.director_route = Some(DirectorRoute::rebind(thread, old)?);
            }
            return Ok(id);
        }
        let result = self
            .start_routed_process(role, Some(role), Some(DirectorRoute::for_session(thread)?))
            .await?;
        Ok(result["id"].as_str().unwrap_or(role).to_owned())
    }

    async fn status_for(&self, id: &str, cache: &mut HashMap<String, AgentStatus>) -> AgentStatus {
        let thread = self
            .inner
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .and_then(|game| game.director_route.as_ref())
            .map(|route| route.thread.clone());
        let Some(thread) = thread else {
            return AgentStatus::default();
        };
        if let Some(status) = cache.get(&thread) {
            return status.clone();
        }
        let status = self.agent_status(id).await;
        cache.insert(thread, status.clone());
        status
    }

    pub(crate) async fn monitor_agents(self) {
        loop {
            let links: Vec<_> = {
                let processes = self
                    .inner
                    .processes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                processes
                    .values()
                    .filter(|p| p.running && p.director_route.is_some() && p.role != "server")
                    .filter_map(|p| p.link.as_ref().map(|link| (p.id.clone(), link.tx.clone())))
                    .collect()
            };
            let mut statuses = HashMap::new();
            for (id, tx) in links {
                let status = self.status_for(&id, &mut statuses).await;
                let _ = tx.send(HostMessage::AgentStatus { status });
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}
