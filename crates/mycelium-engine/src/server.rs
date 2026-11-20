//! The server: the authoritative world stepped with no window and no GPU.

use mycelium_core::Role;
use mycelium_server::{Host, Stepping};

use crate::process::{Process, Source, content, content_label, seed};

/// The port a server uses when not given one.
const DEFAULT_PORT: u16 = 7777;

/// Run the game as a headless server until the process is killed.
///
/// The game is read as `run` reads it: `game.bundle` beside
/// the executable when there is one and the build has no `editor` feature,
/// otherwise `content_dir`, relative to the working directory. The process
/// takes `--port <n>` (7777 without it).
pub fn serve(content_dir: &str) -> Result<(), crate::Error> {
    let port = port(std::env::args().skip(1)).map_err(crate::Error::Arguments)?;
    let label = content_label(content_dir);
    let source = content(content_dir).map_err(crate::Error::Content)?;
    let mut server = Server::new(source, label, seed());
    #[cfg(feature = "editor")]
    server.process.connect();
    server.process.flush();
    let tick_rate = server.process.world.definitions().settings.tick_rate;
    println!(
        "{}: server running at {tick_rate} ticks per second; port {port} is not open yet",
        server.process.title()
    );
    mycelium_server::run(tick_rate as f32, &mut server);
    Ok(())
}

/// The port the arguments ask for: `--port <n>`, or [`DEFAULT_PORT`].
pub(crate) fn port(mut args: impl Iterator<Item = String>) -> Result<u16, String> {
    let mut port = DEFAULT_PORT;
    while let Some(arg) = args.next() {
        if arg != "--port" {
            return Err(format!(
                "unknown argument `{arg}`: a server takes `--port <n>`"
            ));
        }
        let value = args.next().ok_or("`--port` needs a port number after it")?;
        port = value
            .parse()
            .map_err(|_| format!("`--port` takes a number from 0 to 65535, not `{value}`"))?;
    }
    Ok(port)
}

/// The engine's [`Host`]: the process's world, stepped at its tick rate.
pub(crate) struct Server {
    pub(crate) process: Process,
}

impl Server {
    /// Load the content into a new server world.
    pub(crate) fn new(source: Source, label: String, seed: u64) -> Self {
        Self {
            process: Process::new(source, label, seed, Role::Server),
        }
    }
}

impl Host for Server {
    fn wake(&mut self) -> Option<Stepping> {
        #[cfg(feature = "editor")]
        let stepping = self.editor_wake();
        #[cfg(not(feature = "editor"))]
        let stepping = Stepping::Run;
        self.process.flush();
        Some(stepping)
    }

    fn step(&mut self) {
        self.process.step();
    }
}

#[cfg(feature = "editor")]
impl Server {
    /// Per wake, stepping or not: answer the dev host, apply file changes
    /// and decide whether the simulation runs.
    fn editor_wake(&mut self) -> Stepping {
        use crate::tools::Pace;
        use mycelium_editor::{Event, ToolOutcome};

        self.process.begin_tools();
        while let Some(event) = self.process.next_event() {
            match event {
                Event::FilesChanged(paths) => {
                    if let Some(reload) = self.process.reload(&paths) {
                        self.process.reloaded(reload, Vec::new());
                    }
                }
                Event::Request(request) => match request.tool.as_str() {
                    tool @ ("screenshot" | "inject_input" | "block_real_input") => {
                        let message = format!(
                            "`{tool}` needs a window or input devices, and a server has none: call it on a client"
                        );
                        request.respond(ToolOutcome::Error { message });
                    }
                    _ => self.process.answer(request),
                },
            }
        }
        match self.process.pace() {
            Pace::Steps(left) => Stepping::Steps(u32::try_from(left).unwrap_or(u32::MAX)),
            Pace::Pause => Stepping::Pause,
            Pace::Run => Stepping::Run,
        }
    }
}
