//! Control channel messages and MCP tool definitions shared by the dev host and game processes.
//!
//! The control channel is a WebSocket carrying one JSON message per text frame. A game
//! process connects out to the dev host (AUTH-4), sends [`GameMessage::Hello`] first, and
//! gets [`HostMessage::Welcome`] or [`HostMessage::Refused`] back.
//!
//! A game process is a native process the dev host spawned, or a browser page it serves. A
//! page cannot read the project's files, so the host sends it their bytes on this channel
//! ([`HostMessage::Content`]), and cannot be killed and started again, so the host asks it to
//! load itself again ([`HostMessage::Restart`]).

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod tools;

pub use tools::{ToolDef, game_tools};

/// Version of the control channel wire format. Bump on any incompatible change.
pub const PROTOCOL_VERSION: u32 = 2;

/// Engine version compiled into this build. The dev host refuses a game built from a
/// different engine version (AUTH-5).
pub const ENGINE_VERSION: &str = env!("MYCELIUM_ENGINE_VERSION");

/// Set by the dev host on every process it spawns: the `ws://` URL of its control channel.
pub const ENV_CONTROL_URL: &str = "MYCELIUM_CONTROL_URL";
/// Set by the dev host on every process it spawns: the id the host addresses it by.
pub const ENV_PROCESS_ID: &str = "MYCELIUM_PROCESS_ID";
/// Set by the dev host on every native process it spawns: a durable per-process directory
/// for development save data that survives restarts of that process.
pub const ENV_DATA_DIR: &str = "MYCELIUM_DATA_DIR";

/// In the address of a page the dev host serves, what [`ENV_CONTROL_URL`] is to a native
/// process: `?control=ws://127.0.0.1:<port>`.
pub const QUERY_CONTROL_URL: &str = "control";
/// In the address of a page the dev host serves, what [`ENV_PROCESS_ID`] is to a native
/// process: `?process=<id>`.
pub const QUERY_PROCESS_ID: &str = "process";

/// How a game's log line about a hot reload begins. The dev host keeps these
/// lines among errors, so that a reload that fixed an error follows it.
pub const RELOAD_LOG: &str = "reload ";

/// Message from a game process to the dev host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GameMessage {
    /// Must be the first message on a connection.
    Hello(Hello),
    /// Answer to [`HostMessage::Request`] with the same `id`.
    Response { id: u64, outcome: ToolOutcome },
    /// A log line from the game.
    Log { level: LogLevel, message: String },
    /// An error or warning tied to a source location (reload or script errors).
    Diagnostic(Diagnostic),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub engine_version: String,
    /// The id from [`ENV_PROCESS_ID`], if the process was spawned by a dev host.
    pub process_id: Option<String>,
    /// `client`, `server` or `standalone`.
    pub role: String,
    /// The operating system's id of a native process; `None` from a browser page.
    pub pid: Option<u32>,
    /// Human-readable name, e.g. the game title.
    pub name: String,
}

impl Hello {
    /// Why the host must refuse this hello, or `None` if it is compatible with this build.
    pub fn incompatibility(&self) -> Option<String> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Some(format!(
                "control protocol version {} does not match the dev host's {}",
                self.protocol_version, PROTOCOL_VERSION
            ));
        }
        if self.engine_version != ENGINE_VERSION {
            return Some(format!(
                "engine version {} does not match the dev host's {}; rebuild both from the same engine revision",
                self.engine_version, ENGINE_VERSION
            ));
        }
        None
    }
}

/// Message from the dev host to a game process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    /// The hello was accepted.
    Welcome,
    /// The hello was refused; the host closes the connection after this.
    Refused { reason: String },
    /// Run a game-side tool. Answer with [`GameMessage::Response`] carrying the same `id`.
    Request { id: u64, tool: String, args: Value },
    /// Files under the project changed. Paths are relative to the project root, with `/`
    /// separators, e.g. `game/ball/ball.ron`.
    FilesChanged { paths: Vec<String> },
    /// Sent to a browser page only, which holds the project's files in memory. Once after
    /// [`HostMessage::Welcome`], with every file under `game/`; then before each
    /// [`HostMessage::FilesChanged`], with the files that notice names, less any the host
    /// could not read: the page keeps its version of those. Never sent to a native process,
    /// which reads the files itself.
    Content { files: Vec<ContentFile> },
    /// Sent to a browser page only: its shell was rebuilt, so it loads itself again. The
    /// host kills a native process and starts it again instead.
    Restart,
    /// Ask the process to exit cleanly (disconnecting network sessions first). The dev
    /// host waits briefly before force-killing a native process.
    Shutdown,
}

/// One project file as [`HostMessage::Content`] carries it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentFile {
    /// Path relative to the project root, with `/` separators, e.g. `game/ball/ball.ron`.
    pub path: String,
    /// The file's bytes in base64 (standard alphabet, padded), or `None` when the file is
    /// gone.
    pub data: Option<String>,
}

/// Result of a game-side tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ToolOutcome {
    Ok {
        content: Vec<Content>,
    },
    Error {
        message: String,
    },
    /// The process does not handle this tool (yet).
    NotImplemented,
}

/// One piece of a tool result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Content {
    Text {
        text: String,
    },
    /// Base64-encoded image, e.g. a PNG screenshot.
    Image {
        data: String,
        mime_type: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: String,
    /// Path relative to the project root, e.g. `game/ball/ball.nyb`.
    pub file: Option<String>,
    /// 1-based.
    pub line: Option<u32>,
    /// 1-based.
    pub column: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{severity}")?;
        if let Some(file) = &self.file {
            write!(f, " {file}")?;
            if let Some(line) = self.line {
                write!(f, ":{line}")?;
                if let Some(column) = self.column {
                    write!(f, ":{column}")?;
                }
            }
        }
        write!(f, ": {}", self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_version_includes_git_revision_and_refuses_different_revision() {
        let pkg = env!("CARGO_PKG_VERSION");
        let in_git_repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.git")
            .exists();
        let other_version = if in_git_repo {
            let rev = ENGINE_VERSION
                .strip_prefix(&format!("{pkg}+"))
                .unwrap_or_else(|| panic!("expected `{pkg}+<rev>`, got `{ENGINE_VERSION}`"));
            assert_eq!(rev.len(), 12, "expected 12-char short git hash: `{rev}`");
            assert!(
                rev.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected hex git hash: `{rev}`"
            );
            let other_rev = if rev == "000000000000" {
                "111111111111"
            } else {
                "000000000000"
            };
            format!("{pkg}+{other_rev}")
        } else {
            assert_eq!(ENGINE_VERSION, pkg);
            format!("{pkg}+000000000000")
        };

        let matching = Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id: Some("game-1".into()),
            role: "standalone".into(),
            pid: Some(1),
            name: "test".into(),
        };
        assert_eq!(matching.incompatibility(), None);

        let mismatched = Hello {
            engine_version: other_version,
            ..matching
        };
        let reason = mismatched
            .incompatibility()
            .expect("different revision must be refused");
        assert!(reason.contains("engine version"), "{reason}");
    }
}
