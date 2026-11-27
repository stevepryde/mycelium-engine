//! What a process holds in every role: the world, the content it was
//! loaded from, and where its reports go.

use std::sync::Arc;

use mycelium_core::{ContentSource, Diagnostic, Role, World};

/// Content as the engine holds it: shared with the thread that runs game
/// tests in native editor builds.
pub(crate) type Source = Arc<dyn ContentSource + Send + Sync>;

/// The world of this process and what every role does with it. The client
/// wraps it in a `Game`, the server in a `Server`.
pub(crate) struct Process {
    pub(crate) world: World,
    pub(crate) source: Source,
    /// Prefix that turns a content path into a project path: `game/`.
    pub(crate) label: String,
    /// Reports made by the engine itself, waiting for [`Process::flush`].
    pub(crate) reports: Vec<Diagnostic>,
    /// When set (by tests), reports are collected here instead of printed.
    pub(crate) collected: Option<Vec<Diagnostic>>,
    /// The control channel and the state of the tools the world answers.
    #[cfg(feature = "editor")]
    pub(crate) tools: crate::tools::Tools,
}

impl Process {
    /// Load the content into a new world that runs in `role`.
    pub(crate) fn new(source: Source, label: String, seed: u64, role: Role) -> Self {
        let mut world = World::with_role(seed, role);
        world.load_project(source.as_ref());
        // Editor builds keep the trace for `read_trace`.
        #[cfg(feature = "editor")]
        world.set_tracing(true);
        #[allow(unused_mut)]
        let mut process = Self {
            world,
            source,
            label,
            reports: Vec::new(),
            collected: None,
            #[cfg(feature = "editor")]
            tools: crate::tools::Tools::default(),
        };
        #[cfg(feature = "editor")]
        process
            .tools
            .started(&mut process.world, process.source.as_ref());
        process
    }

    /// The window title, and the name the dev host shows for this process.
    pub(crate) fn title(&self) -> &str {
        let title = &self.world.definitions().settings.title;
        if title.is_empty() { "Mycelium" } else { title }
    }

    /// The hash a session tells the other end which content this process
    /// runs with. Content that cannot be read is reported, and hashes like
    /// no other.
    pub(crate) fn content_hash(&mut self) -> [u8; 32] {
        mycelium_core::content_hash(self.source.as_ref()).unwrap_or_else(|problem| {
            self.reports.push(Diagnostic {
                kind: mycelium_core::DiagnosticKind::Content,
                file: String::new(),
                line: None,
                message: format!("the content cannot be compared with the other end's: {problem}"),
            });
            [0; 32]
        })
    }

    /// One fixed step of the world.
    pub(crate) fn step(&mut self) {
        #[cfg(feature = "editor")]
        let started = web_time::Instant::now();
        self.world.step();
        #[cfg(feature = "editor")]
        self.tools.stepped(started.elapsed());
        self.flush();
        #[cfg(feature = "editor")]
        self.recheck_pending_deletions();
    }

    /// Print every report made since the last flush to stderr and, in
    /// editor builds, send it to the dev host.
    pub(crate) fn flush(&mut self) {
        let mut reports = std::mem::take(&mut self.reports);
        reports.extend(self.world.drain_diagnostics());
        for report in reports {
            if let Some(collected) = &mut self.collected {
                #[cfg(feature = "editor")]
                self.tools.remember(self.world.tick(), &report);
                collected.push(report);
                continue;
            }
            let file = if report.file.is_empty() {
                String::new()
            } else {
                let line = report.line.map(|l| format!(":{l}")).unwrap_or_default();
                format!(" {}{}{line}", self.label, report.file)
            };
            // A dev host captures a native process's stderr too, so a
            // report it is sent directly would appear twice in its logs. A
            // page's console reaches no dev host: it gets every report.
            #[cfg(all(feature = "editor", not(target_arch = "wasm32")))]
            let direct = self.tools.link.is_some();
            #[cfg(any(not(feature = "editor"), target_arch = "wasm32"))]
            let direct = false;
            if !direct {
                let line = format!("{:?}{file}: {}", report.kind, report.message);
                #[cfg(not(target_arch = "wasm32"))]
                eprintln!("{line}");
                #[cfg(target_arch = "wasm32")]
                crate::web::report(report.kind, &line);
            }
            #[cfg(feature = "editor")]
            self.tools
                .send_report(&self.label, self.world.tick(), report);
        }
    }
}

/// Where a native process reads the game from: `content_dir`, relative to
/// the working directory, in an editor build, so that edits reload. A build
/// without `editor` reads `game.bundle` beside the executable when there is
/// one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn content(content_dir: &str) -> Result<Source, String> {
    if cfg!(feature = "editor") {
        Ok(Arc::new(mycelium_core::DiskSource::new(content_dir)))
    } else {
        release_content(content_dir)
    }
}

/// The game of a build without `editor`: the bundle beside the executable,
/// else the content directory.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn release_content(content_dir: &str) -> Result<Source, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot locate the executable: {error}"))?;
    let beside = exe.parent().unwrap_or(std::path::Path::new("."));
    if let Some(bundle) = bundle_in(beside)? {
        return Ok(Arc::new(bundle));
    }
    if !std::path::Path::new(content_dir).is_dir() {
        return Err(format!(
            "no {} beside {} and no content directory `{content_dir}`",
            mycelium_core::BUNDLE_FILE,
            exe.display()
        ));
    }
    Ok(Arc::new(mycelium_core::DiskSource::new(content_dir)))
}

/// The game bundle in `dir`, if there is one.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bundle_in(
    dir: &std::path::Path,
) -> Result<Option<mycelium_core::MemorySource>, String> {
    let path = dir.join(mycelium_core::BUNDLE_FILE);
    match std::fs::read(&path) {
        Ok(bytes) => mycelium_core::unpack_bundle(&bytes)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// The content directory as the dev host names files under it: `game/`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn content_label(content_dir: &str) -> String {
    let dir = content_dir.replace('\\', "/");
    let dir = dir.trim_start_matches("./").trim_end_matches('/');
    format!("{dir}/")
}

/// A fresh random stream each run.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}
