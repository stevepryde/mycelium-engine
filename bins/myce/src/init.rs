//! Shared, non-destructive setup for new and existing Mycelium projects.
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde_json::{Value, json};

const START: &str = "<!-- myce:begin -->";
const END: &str = "<!-- myce:end -->";
const GUIDE: &str = include_str!("agent-guide.md");

struct Edit {
    name: &'static str,
    before: Option<String>,
    after: String,
}

/// Plan the whole update before writing so a collision or malformed config
/// late in a starter project doesn't leave a half-created game.
pub struct ProjectFiles<'a> {
    root: &'a Path,
    edits: Vec<Edit>,
}

impl<'a> ProjectFiles<'a> {
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            edits: Vec::new(),
        }
    }

    pub fn create(&mut self, name: &'static str, contents: &str) -> Result<(), String> {
        let path = self.root.join(name);
        for dir in Path::new(name)
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            let parent = self.root.join(dir);
            if metadata(&parent)?.is_some_and(|m| !m.is_dir()) {
                return Err(format!(
                    "Expected a directory at {}. Choose a separate game folder.",
                    parent.display()
                ));
            }
        }
        if metadata(&path)?.is_some() {
            return Err(format!(
                "{} already exists. Choose a separate game folder.",
                path.display()
            ));
        }
        self.edits.push(Edit {
            name,
            before: None,
            after: contents.to_owned(),
        });
        Ok(())
    }

    fn update(
        &mut self,
        name: &'static str,
        change: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<(), String> {
        let path = self.root.join(name);
        let before = match metadata(&path)? {
            None => None,
            Some(m) if m.is_file() => {
                Some(fs::read_to_string(&path).map_err(|e| format!("Reading {name}: {e}"))?)
            }
            _ => return Err(format!("Cannot update {name}. Expected a regular file.")),
        };
        let after = change(before.as_deref().unwrap_or_default())?;
        if before.as_ref() != Some(&after) {
            self.edits.push(Edit {
                name,
                before,
                after,
            });
        }
        Ok(())
    }

    pub fn integration(&mut self, port: u16) -> Result<(), String> {
        self.update("AGENTS.md", guide)?;
        let claude = self.root.join("CLAUDE.md");
        let agents = self.root.join("AGENTS.md");
        let linked = claude.is_symlink()
            && (fs::read_link(&claude).is_ok_and(|p| p == Path::new("AGENTS.md"))
                || claude
                    .canonicalize()
                    .is_ok_and(|p| agents.canonicalize().is_ok_and(|a| a == p)));
        if !linked {
            self.update("CLAUDE.md", |text| {
                let mut out = text.to_owned();
                if !text
                    .lines()
                    .any(|l| matches!(l.trim(), "@AGENTS.md" | "@./AGENTS.md"))
                {
                    append(&mut out, "@AGENTS.md");
                }
                Ok(out)
            })?;
        }
        self.update(".mcp.json", |text| mcp(text, port))?;
        self.update(".gitignore", |text| {
            let mut out = text.to_owned();
            for entry in ["/target", "/.mycelium", "/export", "*.DS_Store"] {
                if !text.lines().any(|l| {
                    l.trim_end_matches('/') == entry
                        || l.trim_end_matches('/') == entry.trim_start_matches('/')
                }) {
                    append(&mut out, entry);
                }
            }
            Ok(out)
        })?;
        if metadata(&self.root.join("world.annotations.json"))?.is_none() {
            self.create("world.annotations.json", "[]\n")?;
        }
        Ok(())
    }

    pub fn apply(self) -> Result<usize, String> {
        for edit in &self.edits {
            let path = self.root.join(edit.name);
            edit.save(&path)
                .map_err(|e| format!("Writing {}: {e}", path.display()))?;
        }
        Ok(self.edits.len())
    }
}

impl Edit {
    fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().unwrap();
        fs::create_dir_all(parent)?;
        if let Some(original) = &self.before {
            let mut file = tempfile::NamedTempFile::new_in(parent)?;
            file.write_all(self.after.as_bytes())?;
            file.as_file()
                .set_permissions(fs::metadata(path)?.permissions())?;
            if fs::read_to_string(path)? != *original {
                return Err(io::Error::other(
                    "File changed during setup. Rerun myce init.",
                ));
            }
            file.persist(path)?;
        } else {
            fs::File::create_new(path)?.write_all(self.after.as_bytes())?;
        }
        Ok(())
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Reading {}: {e}", path.display())),
    }
}

fn append(out: &mut String, line: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
    out.push('\n');
}

fn guide(text: &str) -> Result<String, String> {
    let block = format!("{START}\n{GUIDE}{END}");
    match (text.split_once(START), text.split_once(END)) {
        (None, None) => {
            let mut out = text.to_owned();
            if !out.is_empty() && !out.ends_with("\n\n") {
                append(&mut out, "");
            }
            append(&mut out, &block);
            Ok(out)
        }
        (Some((prefix, rest)), Some((_, suffix)))
            if !prefix.contains(END) && !rest.contains(START) && !suffix.contains(END) =>
        {
            Ok(format!("{prefix}{block}{suffix}"))
        }
        _ => Err(format!(
            "Ambiguous Mycelium section in AGENTS.md. Keep one pair of {START} and {END} markers."
        )),
    }
}

fn mcp(text: &str, port: u16) -> Result<String, String> {
    let mut config: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(text).map_err(|e| format!("Invalid .mcp.json: {e}"))?
    };
    let servers = config
        .as_object_mut()
        .ok_or("Expected an object in .mcp.json")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Expected an object at .mcp.json mcpServers")?;
    let server = servers
        .entry("mycelium")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Expected an object at .mcp.json mcpServers.mycelium")?;
    let url = format!("http://127.0.0.1:{port}/mcp");
    if server.get("type").and_then(Value::as_str) == Some("http")
        && server.get("url").and_then(Value::as_str) == Some(&url)
    {
        return Ok(text.to_owned());
    }
    if server.contains_key("command")
        || server.get("url").is_some_and(|u| {
            u.as_str()
                .and_then(|s| {
                    s.strip_prefix("http://127.0.0.1:")
                        .or_else(|| s.strip_prefix("http://localhost:"))
                })
                .and_then(|s| s.strip_suffix("/mcp"))
                .and_then(|s| s.parse::<u16>().ok())
                .is_none()
        })
    {
        return Err("The mycelium entry in .mcp.json already points to a different service. Preserve it under a different name before setup.".into());
    }
    server.insert("type".into(), json!("http"));
    server.insert("url".into(), json!(url));
    serde_json::to_string_pretty(&config)
        .map(|s| s + "\n")
        .map_err(|e| e.to_string())
}
