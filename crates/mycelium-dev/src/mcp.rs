//! Immortal streamable HTTP MCP endpoint (`DEV-1`, `DEV-3`, `AGT-1`, `AGT-2`).

mod annotations;

use std::sync::Arc;

use mycelium_protocol::{ToolContent, ToolOutcome, game_tools};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::export::{ExportTarget, export_target};
use crate::host::DevHost;

const INSTRUCTIONS: &str = "Mycelium Engine dev host. Before changing world content, read persistent rules and notes with list_annotations. Keep new decisions alongside the world with add_annotation. Include world.annotations.json like any other source file when committing session changes. Use update_annotation to post progress, questions and results for human instructions. Use host tools (`list_processes`, `start_process`, `build_status`, `read_logs`, `export_game`) to supervise the game, and game tools (`get_director_focus`, `describe_schemas`, `observe_view`, `audit_region`, `fork_world`, `step_sim`, etc.) to inspect, verify, and playtest.";
const DEFAULT_LOG_TAIL: usize = 200;
const PROCESS_PARAM: &str =
    "Process id from `list_processes`. Defaults to the sole running process.";

#[derive(Clone)]
pub struct McpHandler {
    pub host: DevHost,
}

fn schema(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(JsonObject::new()),
    }
}

fn host_tools() -> Vec<Tool> {
    let process_prop = json!({
        "process": { "type": "string", "description": PROCESS_PARAM }
    });
    vec![
        Tool::new(
            "list_processes",
            "List configured roles in `engine.ron` and all supervised game processes (id, role, state, pid, connected, data_dir, url, watchdog_restarts).",
            schema(json!({ "type": "object", "properties": {} })),
        ),
        Tool::new(
            "start_process",
            "Build and start a supervised process for `role` (`standalone`, `server`, `client`, `web`), assigning `.mycelium/data/<id>/` and connecting its control WebSocket.",
            schema(json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Role name from engine.ron." },
                    "director_thread": { "type": "string", "description": "T3 Code thread id to receive explicit Director instructions. Defaults to the dev host launch thread." },
                    "name": { "type": "string", "description": "Optional stable process id (1..=64 ASCII alphanumeric, `-`, or `_`)." }
                },
                "required": ["role"],
            })),
        ),
        Tool::new(
            "stop_process",
            "Stop a running supervised process; its captured logs remain readable.",
            schema(json!({ "type": "object", "properties": process_prop })),
        ),
        Tool::new(
            "restart_process",
            "Stop, rebuild, and restart a supervised process under the same id and durable data directory.",
            schema(json!({ "type": "object", "properties": process_prop })),
        ),
        Tool::new(
            "build_status",
            "Return the latest dev-hot `game-logic` build generation, compile duration ms, `.ron`/`.wgsl`/asset reload summary, active `rustc` diagnostics (`file:line:col`), and recent runtime panics.",
            schema(json!({ "type": "object", "properties": {} })),
        ),
        Tool::new(
            "read_logs",
            "Read a process's 2,000-line stdout/stderr + game log + diagnostic ring buffer.",
            schema(json!({
                "type": "object",
                "properties": {
                    "process": { "type": "string", "description": PROCESS_PARAM },
                    "tail": { "type": "integer", "minimum": 1, "description": "Most recent lines to return (default 200)." },
                    "errors_only": { "type": "boolean", "description": "Return only errors and diagnostics." }
                }
            })),
        ),
        Tool::new(
            "export_game",
            "Build a standalone release export (`native`, `macos-app`, `web`, or `server`) into `export/<target>/` with `game.bundle` and `THIRD_PARTY_NOTICES.txt`.",
            schema(json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ExportTarget::NAMES }
                },
                "required": ["target"],
            })),
        ),
    ]
}

fn forwarded_tools() -> Vec<Tool> {
    game_tools()
        .into_iter()
        .map(|def| {
            let mut input = def.input_schema;
            if let Some(props) = input.get_mut("properties").and_then(Value::as_object_mut) {
                props.insert(
                    "process".into(),
                    json!({ "type": "string", "description": PROCESS_PARAM }),
                );
            }
            Tool::new(def.name, def.description, schema(input))
        })
        .collect()
}

fn text_ok(value: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(value)])
}

fn text_err(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

fn json_result(res: Result<Value, String>) -> CallToolResult {
    match res {
        Ok(val) => text_ok(serde_json::to_string_pretty(&val).unwrap_or_default()),
        Err(err) => text_err(err),
    }
}

fn content_block(content: ToolContent) -> ContentBlock {
    match content {
        ToolContent::Text { text } => ContentBlock::text(text),
        ToolContent::ImagePng { base64 } => ContentBlock::image(base64, "image/png"),
    }
}

impl McpHandler {
    /// Return the full catalogue of host lifecycle tools and forwarded game tools.
    #[must_use]
    pub fn list_all_tools(&self) -> Vec<Tool> {
        let mut tools = host_tools();
        tools.extend(annotations::tools());
        tools.extend(forwarded_tools());
        tools
    }

    async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ErrorData> {
        // DEV-3: Synchronize pending file edits before dispatching every MCP tool call.
        let sync_res = self.host.sync_before_tool().await;

        let str_arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
        let process = str_arg("process");

        Ok(match name {
            "list_annotations" | "add_annotation" | "update_annotation" | "delete_annotation" => {
                json_result(annotations::call(&self.host, name, Value::Object(args)).await)
            }
            "list_processes" => json_result(Ok(self.host.list_processes())),
            "start_process" => match str_arg("role") {
                Some(role) => {
                    let optional_string = |key: &str| match args.get(key) {
                        None | Some(Value::Null) => Ok(None),
                        Some(Value::String(s)) => Ok(Some(s.as_str())),
                        Some(_) => Err(format!("`{key}` must be a string")),
                    };
                    match (optional_string("name"), optional_string("director_thread")) {
                        (Ok(name), Ok(thread)) => json_result(
                            self.host
                                .start_process_with_thread(&role, name, thread)
                                .await,
                        ),
                        (Err(e), _) | (_, Err(e)) => text_err(e),
                    }
                }
                None => text_err("`role` is required"),
            },
            "stop_process" => json_result(self.host.stop_process(process.as_deref()).await),
            "restart_process" => json_result(self.host.restart_process(process.as_deref()).await),
            "build_status" => {
                let status = self.host.build_status();
                json_result(serde_json::to_value(status).map_err(|e| e.to_string()))
            }
            "read_logs" => {
                let tail = args
                    .get("tail")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .or(Some(DEFAULT_LOG_TAIL));
                let errors_only = args.get("errors_only").and_then(Value::as_bool) == Some(true);
                match self.host.read_logs(process.as_deref(), tail, errors_only) {
                    Ok(logs) => text_ok(logs),
                    Err(err) => text_err(err),
                }
            }
            "export_game" => match str_arg("target").as_deref().map(ExportTarget::parse) {
                Some(Ok(target)) => {
                    let root = self.host.project_root().to_path_buf();
                    let cfg = self.host.config().clone();
                    let res =
                        tokio::task::spawn_blocking(move || export_target(&root, &cfg, target))
                            .await
                            .map_err(|e| format!("export task failed: {e}"))
                            .and_then(|r| r)
                            .and_then(|report| {
                                serde_json::to_value(report).map_err(|e| e.to_string())
                            });
                    json_result(res)
                }
                Some(Err(e)) => text_err(e),
                None => text_err("`target` is required"),
            },
            tool if game_tools().iter().any(|t| t.name == tool) => {
                if let Err(compile_err) = sync_res {
                    return Ok(text_err(format!(
                        "dev-hot build failed; fix compiler errors before invoking `{tool}`:\n{compile_err}"
                    )));
                }
                let mut forwarded = args;
                forwarded.remove("process");
                match self
                    .host
                    .forward_tool(process.as_deref(), tool, Value::Object(forwarded))
                    .await
                {
                    Ok(ToolOutcome::Ok { content }) => {
                        CallToolResult::success(content.into_iter().map(content_block).collect())
                    }
                    Ok(ToolOutcome::Error { message }) => text_err(message),
                    Ok(ToolOutcome::NotImplemented) => {
                        if tool == "get_director_focus"
                            && let Some(cached) = self.host.director_focus(process.as_deref())
                        {
                            return Ok(json_result(
                                serde_json::to_value(cached).map_err(|e| e.to_string()),
                            ));
                        }
                        text_err(format!("`{tool}` is not implemented by the target process"))
                    }
                    Err(err) => {
                        if tool == "get_director_focus"
                            && let Some(cached) = self.host.director_focus(process.as_deref())
                        {
                            return Ok(json_result(
                                serde_json::to_value(cached).map_err(|e| e.to_string()),
                            ));
                        }
                        text_err(err)
                    }
                }
            }
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unknown tool `{other}`"),
                    None,
                ));
            }
        })
    }
}

impl ServerHandler for McpHandler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "mycelium-dev",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.list_all_tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        self.call(&request.name, args).await.map(Into::into)
    }
}

#[cfg(test)]
mod annotation_tests;
