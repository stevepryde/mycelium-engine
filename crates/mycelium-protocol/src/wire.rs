//! Loopback WebSocket control-channel messages and Director focus state (`DEV-2`..`DEV-4`, `DIR-4`..`DIR-6`).

use glam::Vec3;
use mycelium_schema::ChunkCoord;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

pub const PROTOCOL_VERSION: u32 = 5;
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const ENV_CONTROL_URL: &str = "MYCELIUM_CONTROL_URL";
pub const ENV_PROCESS_ID: &str = "MYCELIUM_PROCESS_ID";
pub const ENV_DATA_DIR: &str = "MYCELIUM_DATA_DIR";

pub const QUERY_CONTROL_URL: &str = "control";
pub const QUERY_PROCESS_ID: &str = "process";

/// First message sent by a game process when connecting out to `mycelium-dev` (`DEV-2`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub engine_version: String,
    pub process_id: Option<String>,
    pub role: String,
    pub pid: Option<u32>,
    pub title: String,
}

impl Hello {
    #[must_use]
    pub fn incompatibility(&self) -> Option<String> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Some(format!(
                "control protocol version {} != dev host {}",
                self.protocol_version, PROTOCOL_VERSION
            ));
        }
        if self.engine_version != ENGINE_VERSION {
            return Some(format!(
                "engine version {} != dev host {}; rebuild game and dev host from matching revision",
                self.engine_version, ENGINE_VERSION
            ));
        }
        None
    }
}

/// The agent bound to this game's Director inbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentConnection {
    #[default]
    Offline,
    Connected,
    Busy,
    NeedsInput,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub connection: AgentConnection,
    pub active: Option<String>,
    pub queued: usize,
}

/// Message from `mycelium-dev` to a supervised game process.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Welcome,
    AgentStatus {
        status: AgentStatus,
    },
    BrowserAnnotations {
        submitted: bool,
        result: Result<Vec<DirectorAnnotation>, String>,
    },
    DirectorDelivery {
        id: String,
        error: Option<String>,
    },
    Refused {
        reason: String,
    },
    Request {
        id: u64,
        tool: String,
        args: Json,
    },
    /// Swap in a newly compiled `game-logic` `cdylib` generation at the next tick barrier (`HOT-2`).
    SwapLogic {
        generation: u64,
        dylib_path: String,
    },
    /// Notify that `.ron`, `.wgsl`, or compiled assets changed on disk (`DEV-3`).
    FilesChanged {
        paths: Vec<String>,
    },
    /// In-memory file payload delivery for browser WASM tabs (`DEV-2`).
    Content {
        files: Vec<ContentFile>,
    },
    /// Push active compiler / shader / asset error count to the in-game Director status bar (`DIR-1`, `HOT-2`).
    BuildDiagnostics {
        error_count: usize,
    },
    /// Heartbeat ping for infinite-loop watchdog detection (`HOT-5`).
    HeartbeatPing {
        seq: u64,
    },
    Restart,
    Shutdown,
}

/// Message from a supervised game process to `mycelium-dev`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GameMessage {
    Hello(Hello),
    BrowserHello {
        hello: Hello,
        proof: BrowserProof,
    },
    Response {
        id: u64,
        outcome: ToolOutcome,
    },
    Log {
        level: LogLevel,
        message: String,
    },
    Diagnostic(WireDiagnostic),
    LogicSwapped {
        generation: u64,
        tick: u64,
        migrated_components: Vec<String>,
        notices: Vec<String>,
    },
    SystemPanicked {
        tick: u64,
        system_slug: String,
        message: String,
        rolled_back: bool,
    },
    DirectorFocus(DirectorFocusState),
    BrowserAnnotations {
        request: BrowserAnnotationRequest,
    },
    DirectorInstruction {
        revision: u64,
        ticket: String,
        id: String,
    },
    HeartbeatPong {
        seq: u64,
        tick: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFile {
    pub path: String,
    pub bytes_base64: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireDiagnostic {
    pub severity: Severity,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Outcome of a forwarded game-side MCP tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolOutcome {
    Ok { content: Vec<ToolContent> },
    Error { message: String },
    NotImplemented,
}

impl ToolOutcome {
    #[must_use]
    pub fn text(s: impl Into<String>) -> Self {
        Self::Ok {
            content: vec![ToolContent::Text { text: s.into() }],
        }
    }

    #[must_use]
    pub fn json(val: &Json) -> Self {
        Self::text(serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string()))
    }

    #[must_use]
    pub fn error(msg: impl Into<String>) -> Self {
        Self::Error {
            message: msg.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolContent {
    Text { text: String },
    ImagePng { base64: String },
}

/// Source provenance of an entity, terrain chunk, or prop (`WORLD-5`, `DIR-4`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum LineageInfo {
    Dynamic,
    Prefab {
        file: String,
        prefab_slug: String,
        key_path: Vec<String>,
    },
    RegionStamp {
        file: String,
        region_slug: String,
        stamp_key: String,
        target: String,
    },
    ProcGen {
        stage_slug: String,
        chunk: ChunkCoord,
        rule_tag: String,
        instance_seed: u64,
    },
}

/// 3D spatial pin (`@1`, `@tower_door`) placed in Director Mode (`DIR-4`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpatialPin {
    /// Project-relative mesh key, stable across entity allocation changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_path: Option<String>,
    pub name: String,
    pub chunk: ChunkCoord,
    pub local_pos: Vec3,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pos: Option<[f64; 3]>,
    pub normal: Vec3,
    pub material: String,
    pub entity: Option<u64>,
    pub lineage: LineageInfo,
    pub walkable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav_island: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub world_aabb: Option<([f32; 3], [f32; 3])>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Json>,
    pub thumbnail_path: Option<String>,
}

/// 3D painted volume (`@zone_1`) placed in Director Mode (`DIR-4`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpatialZone {
    pub name: String,
    pub center_chunk: ChunkCoord,
    pub center_local: Vec3,
    pub half_extents: Vec3,
    pub cylinder: bool,
}

/// Bookmarked rewind interval (`@clip_1`) selected on the 60s timeline (`DIR-5`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindClipBookmark {
    pub name: String,
    pub start_tick: u64,
    pub end_tick: u64,
}

/// Ephemeral `#[tune]` value modified in Director Mode and awaiting commit (`DIR-6`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DirtyTunerValue {
    pub target: String,
    pub field: String,
    pub value: Json,
}

/// Live human spatial & temporal context exposed via `get_director_focus` (`DIR-2`..`DIR-6`, `AGT-3`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectorFocusState {
    #[serde(default)]
    pub annotations: Vec<DirectorAnnotation>,
    pub director_active: bool,
    pub paused: bool,
    pub tick: u64,
    pub camera_chunk: ChunkCoord,
    pub camera_local: Vec3,
    pub camera_forward: Vec3,
    pub fov_y_degrees: f32,
    pub pins: Vec<SpatialPin>,
    pub zones: Vec<SpatialZone>,
    pub clips: Vec<RewindClipBookmark>,
    pub dirty_tuners: Vec<DirtyTunerValue>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationKind {
    #[default]
    Note,
    Rule,
    Instruction,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationStatus {
    #[default]
    Saved,
    Queued,
    Working,
    NeedsInput,
    Ready,
    Resolved,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DirectorAnnotation {
    pub kind: AnnotationKind,
    pub text: String,
    pub author: String,
    pub id: String,
    pub revision: u64,
    pub status: AnnotationStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<AnnotationReply>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<SpatialPin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<SpatialZone>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<RewindClipBookmark>,
    #[serde(skip_serializing_if = "default_value")]
    pub tick: u64,
    #[serde(skip_serializing_if = "default_value")]
    pub camera_chunk: ChunkCoord,
    #[serde(skip_serializing_if = "default_value")]
    pub camera_local: Vec3,
    #[serde(skip_serializing_if = "default_value")]
    pub camera_forward: Vec3,
    #[serde(skip_serializing_if = "default_value")]
    pub fov_y_degrees: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tape_path: Option<String>,
}

fn default_value<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnotationReply {
    pub author: String,
    pub text: String,
}

/// The browser never receives a filesystem or native agent delivery credential.
/// The dev host applies edits against the revision the user saw.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserAnnotationRequest {
    Refresh,
    Retry {
        id: String,
        revision: u64,
    },
    Create {
        note: Box<DirectorAnnotation>,
    },
    Update {
        id: String,
        revision: u64,
        kind: AnnotationKind,
        text: String,
    },
    Reply {
        id: String,
        revision: u64,
        text: String,
    },
    Resolve {
        id: String,
        revision: u64,
    },
    Delete {
        id: String,
        revision: u64,
    },
    Undo,
}

/// Launch-specific socket proof. Never include its value in diagnostics.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BrowserProof(pub String);

impl std::fmt::Debug for BrowserProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}
