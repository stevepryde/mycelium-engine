//! The MCP endpoint: lifecycle tools run here, game-side tools are forwarded.

use std::sync::Arc;

use mycelium_protocol::{Content, ToolOutcome, game_tools};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::Target;
use crate::host::Host;

const INSTRUCTIONS: &str = "Mycelium dev host for one game project. Call `read_guide` with \
topic `overview` first: it explains how to build, run and check the game with these tools.";

/// The engine's guides for agents, by topic, from `docs/guide/` at the repository root.
const GUIDES: [(&str, &str); 7] = [
    ("overview", include_str!("../../../docs/guide/overview.md")),
    ("world", include_str!("../../../docs/guide/world.md")),
    ("builtins", include_str!("../../../docs/guide/builtins.md")),
    ("3d", include_str!("../../../docs/guide/3d.md")),
    ("audio", include_str!("../../../docs/guide/audio.md")),
    ("workflow", include_str!("../../../docs/guide/workflow.md")),
    (
        "multiplayer",
        include_str!("../../../docs/guide/multiplayer.md"),
    ),
];

/// Default number of log lines `read_logs` returns.
const DEFAULT_TAIL: usize = 200;

#[derive(Clone)]
pub struct McpHandler {
    pub host: Arc<Host>,
}

fn schema(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map),
        _ => Arc::new(JsonObject::new()),
    }
}

const PROCESS_PARAM: &str =
    "Process id from list_processes. Defaults to the only process, or the only running one.";

fn host_tools() -> Vec<Tool> {
    let process = json!({ "process": { "type": "string", "description": PROCESS_PARAM } });
    vec![
        Tool::new(
            "list_processes",
            "List the host's canonical project_root, the roles defined in myce.ron and every game process: its id (`<role>-<n>` or custom `name`, what other tools take as `process`), its role, its state (running or exited), pid, whether its control channel is connected, and a native process's durable `data_dir`. A browser role's process is a page: no pid or `data_dir`, its address in `url`, connected while a tab has it open.",
            schema(json!({ "type": "object", "properties": {} })),
        ),
        Tool::new(
            "start_process",
            "Build the role's shell with the editor feature and start a new process in that role, beside any already running (e.g. a server and two clients). Pass `name` to give the process a stable id; native processes receive a durable per-process directory in `MYCELIUM_DATA_DIR` (reported in `data_dir`) that survives restarts and stop/re-start under the same id. A browser role's shell is built for the browser and served as a page, which is opened in a browser; the result gives its `url`. Returns once it has connected (or after 10 s).",
            schema(json!({
                "type": "object",
                "properties": {
                    "role": { "type": "string", "description": "Role name from myce.ron." },
                    "name": { "type": "string", "description": "Optional stable process id (1-64 ASCII alphanumeric, `-` or `_` characters). Defaults to `<role>-<n>`. Reusing the name of an exited process starts a fresh run with its durable data directory." }
                },
                "required": ["role"],
            })),
        ),
        Tool::new(
            "stop_process",
            "Kill a game process, or stop a page and close its tab's control channel. Its logs stay readable.",
            schema(json!({ "type": "object", "properties": process })),
        ),
        Tool::new(
            "restart_process",
            "Stop a process, rebuild its shell and start it again under the same id; a page reloads in its tab. Use after changing Rust code.",
            schema(json!({ "type": "object", "properties": process })),
        ),
        Tool::new(
            "rebuild",
            "Build shells with the editor feature without starting anything, a browser role's for the browser. Returns compiler errors on failure.",
            schema(json!({
                "type": "object",
                "properties": { "role": { "type": "string", "description": "Role to build; all roles if omitted." } },
            })),
        ),
        Tool::new(
            "export",
            "Build a release of the game for one target (native: the standalone role's executable; macos-app: a macOS .app bundle with Contents/Resources/game.bundle; web: the same shell for the browser; server: the server role's headless executable), without the editor feature, into export/<target>/ in the project with the game bundle (game/ without tests). Builds that target only. Returns the directory and every file with its size, or the compiler's errors.",
            schema(json!({
                "type": "object",
                "properties": { "target": { "type": "string", "enum": Target::NAMES } },
                "required": ["target"],
            })),
        ),
        Tool::new(
            "read_guide",
            "Read one of the engine's guides: overview (start here), world (content files, scripts, the step), builtins (engine components and events), 3d (setup, scene and model authoring), audio (listener, 3D/ambient emitters, one-shot cues, hot reload, multiplayer), workflow (building and checking a game with these tools), multiplayer (a server and clients: sides, replicated components, players).",
            schema(json!({
                "type": "object",
                "properties": {
                    "topic": { "type": "string", "enum": GUIDES.map(|(topic, _)| topic), "description": "Default overview." }
                },
            })),
        ),
        Tool::new(
            "read_logs",
            "Read a process's captured stdout and stderr (a page has none), game log lines and diagnostics (errors with file and line).",
            schema(json!({
                "type": "object",
                "properties": {
                    "process": { "type": "string", "description": PROCESS_PARAM },
                    "tail": { "type": "integer", "minimum": 1, "description": "Most recent lines to return (default 200)." },
                    "errors_only": { "type": "boolean", "description": "Only diagnostics, error logs and exits." }
                },
            })),
        ),
    ]
}

fn forwarded_tools() -> Vec<Tool> {
    game_tools()
        .into_iter()
        .map(|def| {
            let mut input = def.input_schema;
            if let Some(props) = input["properties"].as_object_mut() {
                props.insert(
                    "process".into(),
                    json!({ "type": "string", "description": PROCESS_PARAM }),
                );
            }
            Tool::new(def.name, def.description, schema(input))
        })
        .collect()
}

fn text(value: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(value)])
}

fn error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message)])
}

fn json_result(result: Result<Value, String>) -> CallToolResult {
    match result {
        Ok(value) => text(serde_json::to_string_pretty(&value).unwrap_or_default()),
        Err(e) => error(e),
    }
}

impl McpHandler {
    async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ErrorData> {
        let host = &self.host;
        let str_arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
        let process = str_arg("process");
        Ok(match name {
            "list_processes" => json_result(Ok(host.list())),
            "start_process" => match str_arg("role") {
                Some(role) => {
                    let proc_name = match args.get("name") {
                        None | Some(Value::Null) => Ok(None),
                        Some(Value::String(s)) => Ok(Some(s.as_str())),
                        Some(_) => Err("`name` must be a string".to_string()),
                    };
                    match proc_name {
                        Ok(proc_name) => json_result(host.start(&role, proc_name).await),
                        Err(e) => error(e),
                    }
                }
                None => error("`role` is required"),
            },
            "stop_process" => match host.resolve(process.as_deref()) {
                Ok(id) => json_result(host.stop(&id).await),
                Err(e) => error(e),
            },
            "restart_process" => match host.resolve(process.as_deref()) {
                Ok(id) => json_result(host.restart(&id).await),
                Err(e) => error(e),
            },
            "rebuild" => {
                let roles: Vec<String> = match str_arg("role") {
                    Some(role) => vec![role],
                    None => host.config.roles.keys().cloned().collect(),
                };
                let mut built = Vec::new();
                for role in roles {
                    match host.build(&role).await {
                        Ok(exe) => built.push(format!("{role}: built {}", exe.display())),
                        Err(e) => return Ok(error(e)),
                    }
                }
                text(built.join("\n"))
            }
            "export" => match str_arg("target").as_deref().map(Target::parse) {
                Some(Ok(target)) => {
                    json_result(crate::export(&host.root, &host.config, target).await.map(
                        |exported| {
                            json!({
                                "dir": exported.dir,
                                "files": exported.files.iter().map(|(path, bytes)| {
                                    json!({ "path": path, "bytes": bytes })
                                }).collect::<Vec<_>>(),
                            })
                        },
                    ))
                }
                Some(Err(e)) => error(e),
                None => error("`target` is required"),
            },
            "read_guide" => {
                let topic = str_arg("topic").unwrap_or_else(|| "overview".into());
                match GUIDES.iter().find(|(name, _)| *name == topic) {
                    Some((_, guide)) => text(*guide),
                    None => error(format!(
                        "no guide `{topic}`; topics: {}",
                        GUIDES.map(|(name, _)| name).join(", ")
                    )),
                }
            }
            "read_logs" => match host.resolve(process.as_deref()) {
                Ok(id) => {
                    let tail = args
                        .get("tail")
                        .and_then(Value::as_u64)
                        .map_or(DEFAULT_TAIL, |t| t as usize);
                    let errors_only =
                        args.get("errors_only").and_then(Value::as_bool) == Some(true);
                    text(host.read_logs(&id, tail, errors_only))
                }
                Err(e) => error(e),
            },
            tool if game_tools().iter().any(|t| t.name == tool) => {
                let id = match host.resolve(process.as_deref()) {
                    Ok(id) => id,
                    Err(e) => return Ok(error(e)),
                };
                let mut forwarded = args.clone();
                forwarded.remove("process");
                // Edits already on disk reach the game before this call does.
                host.sync_files();
                match host.forward(&id, tool, Value::Object(forwarded)).await {
                    Ok(ToolOutcome::Ok { content }) => {
                        CallToolResult::success(content.into_iter().map(content_block).collect())
                    }
                    Ok(ToolOutcome::Error { message }) => error(message),
                    Ok(ToolOutcome::NotImplemented) => {
                        error(format!("`{tool}` is not implemented by process `{id}`"))
                    }
                    Err(e) => error(e),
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

fn content_block(content: Content) -> ContentBlock {
    match content {
        Content::Text { text } => ContentBlock::text(text),
        Content::Image { data, mime_type } => ContentBlock::image(data, mime_type),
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
        let mut tools = host_tools();
        tools.extend(forwarded_tools());
        Ok(ListToolsResult::with_all_items(tools))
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
