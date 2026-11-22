//! Where content comes from.
//!
//! Core reads a game through [`ContentSource`] only, so the same loader
//! serves a directory on disk, a packed bundle and a browser build.

use std::collections::BTreeMap;

/// A game's content directory.
pub trait ContentSource {
    /// Every file, as a path relative to the content root with `/`
    /// separators.
    fn list(&self) -> Result<Vec<String>, String>;

    /// The bytes of one file named by [`Self::list`].
    fn read(&self, path: &str) -> Result<Vec<u8>, String>;
}

/// Content held in memory: for tests, tools and small worlds built in code.
#[derive(Clone, Debug, Default)]
pub struct MemorySource {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemorySource {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace one file.
    pub fn with(mut self, path: &str, content: impl Into<Vec<u8>>) -> Self {
        self.insert(path, content);
        self
    }

    /// Add or replace one file in place.
    pub fn insert(&mut self, path: &str, content: impl Into<Vec<u8>>) {
        self.files.insert(path.to_string(), content.into());
    }

    /// Drop one file, if it is there.
    pub fn remove(&mut self, path: &str) {
        self.files.remove(path);
    }
}

impl ContentSource for MemorySource {
    fn list(&self) -> Result<Vec<String>, String> {
        Ok(self.files.keys().cloned().collect())
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("no such file: {path}"))
    }
}

/// A content directory on disk.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct DiskSource {
    root: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl DiskSource {
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn walk(
        &self,
        dir: &std::path::Path,
        prefix: &str,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        let entries =
            std::fs::read_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("{}: {error}", dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = format!("{prefix}{name}");
            let kind = entry
                .file_type()
                .map_err(|error| format!("{path}: {error}"))?;
            if kind.is_dir() {
                self.walk(&entry.path(), &format!("{path}/"), out)?;
            } else {
                out.push(path);
            }
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ContentSource for DiskSource {
    fn list(&self) -> Result<Vec<String>, String> {
        let mut files = Vec::new();
        self.walk(&self.root, "", &mut files)?;
        Ok(files)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.root.join(path)).map_err(|error| format!("{path}: {error}"))
    }
}
