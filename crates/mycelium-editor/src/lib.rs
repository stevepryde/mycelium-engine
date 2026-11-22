//! In-process half of the control channel. Linked only by editor builds.
//!
//! [`EditorLink::connect`] connects out to the dev host named by
//! [`ENV_CONTROL_URL`](mycelium_protocol::ENV_CONTROL_URL). A background thread does the
//! socket I/O; the game thread calls [`EditorLink::poll`] at a tick boundary and answers each
//! [`Request`]. If there is no dev host, or it goes away, the game keeps running.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

pub use mycelium_protocol::{
    Content, Diagnostic, GameMessage, LogLevel, RELOAD_LOG, Severity, ToolOutcome,
};
use mycelium_protocol::{
    ENGINE_VERSION, ENV_CONTROL_URL, ENV_PROCESS_ID, Hello, HostMessage, PROTOCOL_VERSION,
};
use serde_json::Value;
use tungstenite::{Message, WebSocket};

/// How long the I/O thread blocks on a read before sending queued messages.
const READ_TIMEOUT: Duration = Duration::from_millis(10);

/// Something from the dev host for the game thread to act on.
#[derive(Debug)]
pub enum Event {
    /// Run a tool and answer with [`Request::respond`].
    Request(Request),
    /// Files changed; paths are relative to the project root, e.g. `game/ball/ball.ron`.
    FilesChanged(Vec<String>),
}

/// A tool call from the dev host. Dropping it unanswered answers
/// [`ToolOutcome::NotImplemented`].
#[derive(Debug)]
pub struct Request {
    pub tool: String,
    pub args: Value,
    id: u64,
    reply: Option<Sender<GameMessage>>,
}

impl Request {
    /// A request made in the game process itself rather than by the dev
    /// host. Its answer arrives on the returned channel.
    pub fn local(tool: impl Into<String>, args: Value) -> (Request, Receiver<GameMessage>) {
        let (reply, answers) = mpsc::channel();
        let request = Request {
            tool: tool.into(),
            args,
            id: 0,
            reply: Some(reply),
        };
        (request, answers)
    }

    pub fn respond(mut self, outcome: ToolOutcome) {
        self.send(outcome);
    }

    fn send(&mut self, outcome: ToolOutcome) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(GameMessage::Response {
                id: self.id,
                outcome,
            });
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.send(ToolOutcome::NotImplemented);
    }
}

/// The game's connection to the dev host.
pub struct EditorLink {
    outgoing: Sender<GameMessage>,
    incoming: Receiver<Event>,
    connected: Arc<AtomicBool>,
}

impl EditorLink {
    /// Connect to the dev host if this process was started by one. Returns `None` when
    /// [`ENV_CONTROL_URL`] is not set. Never blocks on the network: connecting happens on
    /// the background thread.
    pub fn connect(role: &str, name: &str) -> Option<EditorLink> {
        let url = std::env::var(ENV_CONTROL_URL).ok()?;
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id: std::env::var(ENV_PROCESS_ID).ok(),
            role: role.to_string(),
            pid: Some(std::process::id()),
            name: name.to_string(),
        };
        let (out_tx, out_rx) = mpsc::channel();
        let (in_tx, in_rx) = mpsc::channel();
        let connected = Arc::new(AtomicBool::new(false));
        let thread_connected = connected.clone();
        let reply = out_tx.clone();
        std::thread::Builder::new()
            .name("mycelium-editor-link".into())
            .spawn(move || {
                if let Err(err) = run(&url, hello, &out_rx, &in_tx, reply, &thread_connected) {
                    eprintln!("mycelium-editor: control channel closed: {err}");
                }
                thread_connected.store(false, Ordering::Relaxed);
            })
            .ok()?;
        Some(EditorLink {
            outgoing: out_tx,
            incoming: in_rx,
            connected,
        })
    }

    /// Take everything the dev host sent since the last call. Never blocks.
    pub fn poll(&self) -> impl Iterator<Item = Event> + '_ {
        self.incoming.try_iter()
    }

    /// Whether the dev host accepted this process and the connection is still open.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn log(&self, level: LogLevel, message: impl Into<String>) {
        let _ = self.outgoing.send(GameMessage::Log {
            level,
            message: message.into(),
        });
    }

    pub fn diagnostic(&self, diagnostic: Diagnostic) {
        let _ = self.outgoing.send(GameMessage::Diagnostic(diagnostic));
    }
}

fn run(
    url: &str,
    hello: Hello,
    out_rx: &Receiver<GameMessage>,
    in_tx: &Sender<Event>,
    reply: Sender<GameMessage>,
    connected: &AtomicBool,
) -> Result<(), String> {
    let authority = url
        .strip_prefix("ws://")
        .ok_or_else(|| format!("unsupported control URL {url}"))?
        .split('/')
        .next()
        .unwrap_or_default();
    let stream = TcpStream::connect(authority).map_err(|e| e.to_string())?;
    let (mut socket, _) = tungstenite::client(url, stream).map_err(|e| e.to_string())?;
    socket
        .get_ref()
        .set_read_timeout(Some(READ_TIMEOUT))
        .map_err(|e| e.to_string())?;
    send(&mut socket, &GameMessage::Hello(hello))?;

    loop {
        loop {
            match out_rx.try_recv() {
                Ok(message) => send(&mut socket, &message)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        let text = match socket.read() {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(_)) => return Err("dev host closed the connection".into()),
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        let message: HostMessage = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let event = match message {
            HostMessage::Welcome => {
                connected.store(true, Ordering::Relaxed);
                continue;
            }
            HostMessage::Refused { reason } => return Err(format!("refused: {reason}")),
            HostMessage::Request { id, tool, args } => Event::Request(Request {
                tool,
                args,
                id,
                reply: Some(reply.clone()),
            }),
            HostMessage::FilesChanged { paths } => Event::FilesChanged(paths),
            // For a browser page only.
            HostMessage::Content { .. } | HostMessage::Restart => continue,
        };
        if in_tx.send(event).is_err() {
            return Ok(());
        }
    }
}

fn send(socket: &mut WebSocket<TcpStream>, message: &GameMessage) -> Result<(), String> {
    let text = serde_json::to_string(message).map_err(|e| e.to_string())?;
    socket.send(Message::text(text)).map_err(|e| e.to_string())
}
