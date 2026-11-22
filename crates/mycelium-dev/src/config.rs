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
    /// Arguments passed to the executable. For a browser role, `--name value` pairs that
    /// become query pairs in the page address.
    #[serde(default)]
    pub args: Vec<String>,
    /// Build the shell for the browser and serve it as a page instead of running it.
    #[serde(default)]
    pub browser: bool,
}

impl RoleConfig {
    /// A browser role's `args` as the page address's query pairs, `--connect 127.0.0.1:7813`
    /// as `("connect", "127.0.0.1:7813")`, or why they cannot be.
    pub fn query(&self, role: &str) -> Result<Vec<(&str, &str)>, String> {
        let rule = || {
            format!(
                "role `{role}` runs in the browser, so its args must be `--name value` pairs, \
                 which become the page address's query (`--connect 127.0.0.1:7813` gives \
                 `connect=127.0.0.1:7813`)"
            )
        };
        if !self.args.len().is_multiple_of(2) {
            return Err(rule());
        }
        self.args
            .chunks(2)
            .map(|pair| match pair[0].strip_prefix("--") {
                Some(name) if !name.is_empty() => Ok((name, pair[1].as_str())),
                _ => Err(rule()),
            })
            .collect()
    }
}

impl ProjectConfig {
    pub fn load(root: &Path) -> std::io::Result<ProjectConfig> {
        let path = root.join(PROJECT_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        ron::from_str(&text).map_err(|e| std::io::Error::other(format!("{}: {e}", path.display())))
    }
}
