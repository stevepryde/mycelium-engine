//! The project file, `myce.ron` at the project root.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

pub const PROJECT_FILE: &str = "myce.ron";

#[derive(Debug, Clone, Deserialize)]
pub struct ProjectConfig {
    /// Loopback port of the MCP endpoint. Fixed per project so agent configuration can name it.
    pub mcp_port: u16,
    /// Processes the dev host can start, by role name (e.g. `standalone`, `client`, `server`).
    pub roles: BTreeMap<String, RoleConfig>,
}

/// How to build and run one role.
#[derive(Debug, Clone, Deserialize)]
pub struct RoleConfig {
    /// Cargo package of the shell. Built with `cargo build -p <package> --features editor`.
    pub package: String,
    /// Binary target, when the package has more than one.
    #[serde(default)]
    pub bin: Option<String>,
    /// Arguments passed to the executable.
    #[serde(default)]
    pub args: Vec<String>,
}

impl ProjectConfig {
    pub fn load(root: &Path) -> std::io::Result<ProjectConfig> {
        let path = root.join(PROJECT_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        ron::from_str(&text).map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))
    }
}
