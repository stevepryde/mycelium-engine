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
    /// runs with. Content that cannot be read is reported and returned as
    /// `Err` rather than falling back to a sentinel hash.
    pub(crate) fn content_hash(&mut self) -> Result<[u8; 32], String> {
        mycelium_core::content_hash(self.source.as_ref()).map_err(|problem| {
            self.reports.push(Diagnostic {
                kind: mycelium_core::DiagnosticKind::Content,
                file: String::new(),
                line: None,
                message: format!("the content cannot be compared with the other end's: {problem}"),
            });
            problem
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
/// one, or from `Contents/Resources/game.bundle` inside a macOS `.app`
/// bundle.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn content(content_dir: &str) -> Result<Source, String> {
    if cfg!(feature = "editor") {
        Ok(Arc::new(mycelium_core::DiskSource::new(content_dir)))
    } else {
        release_content(content_dir)
    }
}

/// The game of a build without `editor`: the bundle beside the executable,
/// then on macOS `Contents/Resources/game.bundle` when running from an
/// `.app` bundle, else the content directory.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn release_content(content_dir: &str) -> Result<Source, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot locate the executable: {error}"))?;
    release_content_for(&exe, content_dir, cfg!(target_os = "macos"))
}

/// Resolve release content for `exe`: check `game.bundle` beside `exe` first,
/// then `Contents/Resources/game.bundle` when `check_macos_bundle` is enabled
/// and `exe` sits in `.../Contents/MacOS/<binary>`, else `content_dir`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn release_content_for(
    exe: &std::path::Path,
    content_dir: &str,
    check_macos_bundle: bool,
) -> Result<Source, String> {
    let beside = exe.parent().unwrap_or(std::path::Path::new("."));
    if let Some(bundle) = bundle_in(beside)? {
        return Ok(Arc::new(bundle));
    }
    let resources = check_macos_bundle
        .then(|| macos_resources_dir(exe))
        .flatten();
    if let Some(resources) = &resources
        && let Some(bundle) = bundle_in(resources)?
    {
        return Ok(Arc::new(bundle));
    }
    if !std::path::Path::new(content_dir).is_dir() {
        let bundle = mycelium_core::BUNDLE_FILE;
        return match resources {
            Some(resources) => Err(format!(
                "no {bundle} beside {} or at {} and no content directory `{content_dir}`",
                exe.display(),
                resources.join(bundle).display()
            )),
            None => Err(format!(
                "no {bundle} beside {} and no content directory `{content_dir}`",
                exe.display()
            )),
        };
    }
    Ok(Arc::new(mycelium_core::DiskSource::new(content_dir)))
}

/// If `exe` sits at `.../Contents/MacOS/<binary>` inside a macOS application
/// bundle, return the sibling `.../Contents/Resources` directory.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn macos_resources_dir(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name() != Some(std::ffi::OsStr::new("MacOS")) {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name() != Some(std::ffi::OsStr::new("Contents")) {
        return None;
    }
    Some(contents.join("Resources"))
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use mycelium_core::{BUNDLE_FILE, MemorySource, pack_bundle};

    use super::{macos_resources_dir, release_content_for};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mycelium-process-test-{}-{n}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn packed(title: &str) -> Vec<u8> {
        let source = MemorySource::new().with("game.ron", format!("(title: \"{title}\")"));
        pack_bundle(&source).unwrap()
    }

    #[test]
    fn macos_resources_dir_detects_app_bundle_layout() {
        assert_eq!(
            macos_resources_dir(Path::new("/Applications/MyGame.app/Contents/MacOS/my-game")),
            Some(PathBuf::from("/Applications/MyGame.app/Contents/Resources"))
        );
        assert_eq!(
            macos_resources_dir(Path::new("MyGame.app/Contents/MacOS/my-game")),
            Some(PathBuf::from("MyGame.app/Contents/Resources"))
        );
        assert_eq!(
            macos_resources_dir(Path::new("/tmp/export/native/my-game")),
            None
        );
        assert_eq!(macos_resources_dir(Path::new("/tmp/MacOS/my-game")), None);
        assert_eq!(
            macos_resources_dir(Path::new("/tmp/Contents/Other/my-game")),
            None
        );
    }

    #[test]
    fn release_content_loads_from_macos_resources_without_source_dir() {
        let scratch = Scratch::new("resources");
        let app = scratch.0.join("Lantern Post.app");
        let macos = app.join("Contents/MacOS");
        let resources = app.join("Contents/Resources");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&resources).unwrap();
        let exe = macos.join("lantern-post");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(resources.join(BUNDLE_FILE), packed("From Resources")).unwrap();

        let missing_dir = scratch.0.join("no-such-game-dir");
        let source = release_content_for(&exe, missing_dir.to_str().unwrap(), true).unwrap();
        let game_ron = String::from_utf8(source.read("game.ron").unwrap()).unwrap();
        assert!(game_ron.contains("From Resources"), "{game_ron}");
    }

    #[test]
    fn release_content_prefers_bundle_beside_executable_over_resources() {
        let scratch = Scratch::new("precedence");
        let app = scratch.0.join("Lantern Post.app");
        let macos = app.join("Contents/MacOS");
        let resources = app.join("Contents/Resources");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&resources).unwrap();
        let exe = macos.join("lantern-post");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(macos.join(BUNDLE_FILE), packed("Beside Exe")).unwrap();
        std::fs::write(resources.join(BUNDLE_FILE), packed("From Resources")).unwrap();

        let missing_dir = scratch.0.join("no-such-game-dir");
        let source = release_content_for(&exe, missing_dir.to_str().unwrap(), true).unwrap();
        let game_ron = String::from_utf8(source.read("game.ron").unwrap()).unwrap();
        assert!(game_ron.contains("Beside Exe"), "{game_ron}");
    }

    #[test]
    fn release_content_error_names_resources_bundle_in_app_bundle() {
        let scratch = Scratch::new("missing");
        let app = scratch.0.join("Lantern Post.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        let exe = macos.join("lantern-post");
        std::fs::write(&exe, b"").unwrap();

        let missing_dir = scratch.0.join("no-such-game-dir");
        let Err(problem) = release_content_for(&exe, missing_dir.to_str().unwrap(), true) else {
            panic!("expected a content error");
        };
        assert!(
            problem.contains("Contents/Resources/game.bundle"),
            "{problem}"
        );
        assert!(problem.contains("no-such-game-dir"), "{problem}");
    }

    #[test]
    fn release_content_ignores_resources_when_macos_lookup_disabled() {
        let scratch = Scratch::new("non-macos");
        let app = scratch.0.join("Lantern Post.app");
        let macos = app.join("Contents/MacOS");
        let resources = app.join("Contents/Resources");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&resources).unwrap();
        let exe = macos.join("lantern-post");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(resources.join(BUNDLE_FILE), packed("From Resources")).unwrap();

        let missing_dir = scratch.0.join("no-such-game-dir");
        let Err(problem) = release_content_for(&exe, missing_dir.to_str().unwrap(), false) else {
            panic!("expected a content error");
        };
        assert!(!problem.contains("Contents/Resources"), "{problem}");
    }
}
