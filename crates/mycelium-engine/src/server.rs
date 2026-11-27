//! The server: the authoritative world stepped with no window and no GPU,
//! and the session that carries it to its clients.

use std::time::Instant;

use mycelium_core::Role;
use mycelium_net::{Listener, ServerSession, SessionEvent};
use mycelium_server::{Host, Stepping};

use crate::process::{Process, Source, content, content_label, seed};

/// Run the game as a headless server until the process is killed.
///
/// The game is read as `run` reads it: `game.bundle` beside the executable
/// (or in `Contents/Resources/game.bundle` inside a macOS `.app` bundle)
/// when there is one and the build has no `editor` feature, otherwise
/// `content_dir`, relative to the working directory. The server listens for
/// UDP and WebSocket clients on the port `--port <n>` names (7777 without
/// it; 0 for any free port).
pub fn serve(content_dir: &str) -> Result<(), crate::Error> {
    let port = port(std::env::args().skip(1)).map_err(crate::Error::Arguments)?;
    let label = content_label(content_dir);
    let source = content(content_dir).map_err(crate::Error::Content)?;
    let listener =
        mycelium_net::listen(port).map_err(|error| crate::Error::Listen(error.to_string()))?;
    let port = listener.port();
    let mut server = Server::new(source, label, seed(), listener);
    #[cfg(feature = "editor")]
    server.process.connect();
    server.process.flush();
    let tick_rate = server.process.world.definitions().settings.tick_rate;
    println!(
        "{}: server listening on port {port} (UDP and WebSocket), {tick_rate} ticks per second",
        server.process.title()
    );
    mycelium_server::run(tick_rate as f32, &mut server);
    Ok(())
}

/// The port the arguments ask for: `--port <n>`, or the default.
pub(crate) fn port(mut args: impl Iterator<Item = String>) -> Result<u16, String> {
    let mut port = mycelium_net::DEFAULT_PORT;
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

/// The engine's [`Host`]: the process's world, stepped at its tick rate,
/// and its session with the clients.
///
/// Input arrives before a step and every step is followed by a send, so a
/// client gets one delta for each step. Nothing else may call
/// `World::replicate`: the session's send does.
pub(crate) struct Server {
    pub(crate) process: Process,
    session: ServerSession,
    /// The session's clock counts from here.
    started: Instant,
    /// The length of a step in milliseconds, at least 1.
    tick_ms: u64,
    /// When the session last sent.
    sent_ms: u64,
}

impl Server {
    /// Load the content into a new server world that `listener`'s clients
    /// join.
    pub(crate) fn new(source: Source, label: String, seed: u64, listener: Listener) -> Self {
        let mut process = Process::new(source, label, seed, Role::Server);
        let session = ServerSession::with_content(Box::new(listener), process.content_hash());
        let tick_rate = u64::from(process.world.definitions().settings.tick_rate);
        Self {
            process,
            session,
            started: Instant::now(),
            tick_ms: (1000 / tick_rate.max(1)).max(1),
            sent_ms: 0,
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Replicate the world to the clients and flush the transport.
    fn send(&mut self) {
        let now_ms = self.now_ms();
        let events = self.session.send(&mut self.process.world, now_ms);
        self.sent_ms = now_ms;
        log(events);
    }
}

/// One line for each thing the session did, on stdout, which a dev host
/// captures.
fn log(events: Vec<SessionEvent>) {
    for event in events {
        println!("{event}");
    }
}

impl Host for Server {
    fn wake(&mut self) -> Option<Stepping> {
        let now_ms = self.now_ms();
        #[cfg(feature = "editor")]
        self.session
            .set_accept_input(self.process.tools.playing.is_none());
        log(self.session.receive(&mut self.process.world, now_ms));
        #[cfg(feature = "editor")]
        let stepping = {
            let Some(stepping) = self.editor_wake() else {
                self.process.flush();
                return None;
            };
            self.session
                .set_accept_input(self.process.tools.playing.is_none());
            stepping
        };
        #[cfg(not(feature = "editor"))]
        let stepping = Stepping::Run;
        // No step follows a paused wake, and only a send welcomes a client,
        // carries what a tool changed and lets acknowledgements and
        // keepalives out: while paused, one goes at the tick rate.
        if stepping == Stepping::Pause && now_ms.saturating_sub(self.sent_ms) >= self.tick_ms {
            self.send();
        }
        self.process.flush();
        Some(stepping)
    }

    fn step(&mut self) {
        self.process.step();
        self.send();
    }
}

#[cfg(feature = "editor")]
impl Server {
    /// Per wake, stepping or not: answer the dev host, apply file changes
    /// and decide whether the simulation runs. Returns `None` on graceful
    /// shutdown.
    fn editor_wake(&mut self) -> Option<Stepping> {
        use crate::tools::Pace;
        use mycelium_editor::{Event, ToolOutcome};

        self.process.begin_tools();
        while let Some(event) = self.process.next_event() {
            match event {
                Event::FilesChanged(paths) => {
                    if let Some(reload) = self.process.reload(&paths) {
                        // Hellos are compared with what is loaded now.
                        let content = self.process.content_hash();
                        self.session.set_content_result(content);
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
                Event::Shutdown => return None,
            }
        }
        if self.process.tools.playing.is_some() {
            let session = &mut self.session;
            let started = self.started;
            let sent_ms = &mut self.sent_ms;
            self.process.run_play_batch(
                mycelium_server::WAKE,
                |_| {},
                |world| {
                    let now_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    log(session.send(world, now_ms));
                    *sent_ms = now_ms;
                },
            );
            return Some(Stepping::Steps(0));
        }
        Some(match self.process.pace() {
            Pace::Steps(left) => Stepping::Steps(u32::try_from(left).unwrap_or(u32::MAX)),
            Pace::Pause => Stepping::Pause,
            Pace::Run => Stepping::Run,
        })
    }
}
