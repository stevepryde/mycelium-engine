//! The native link: a background thread does the socket I/O, so the game thread never
//! blocks on the network.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::Duration;

use mycelium_protocol::{
    Diagnostic, ENGINE_VERSION, ENV_CONTROL_URL, ENV_PROCESS_ID, GameMessage, Hello, HostMessage,
    LogLevel, PROTOCOL_VERSION,
};
use tungstenite::{Message, WebSocket};

use crate::{Event, Reply, Request};

/// How long the I/O thread blocks on a read before sending queued messages.
const READ_TIMEOUT: Duration = Duration::from_millis(10);
/// Initial delay before trying to reconnect to the dev host.
const INITIAL_BACKOFF: Duration = Duration::from_millis(150);
/// Maximum delay between reconnect attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(1);

/// The game's connection to the dev host.
pub struct EditorLink {
    outgoing: Sender<GameMessage>,
    incoming: Receiver<Event>,
    connected: Arc<AtomicBool>,
    /// Dropped when `EditorLink` is dropped, waking the I/O thread out of any
    /// reconnect backoff or graceful-shutdown wait so it exits promptly.
    _stop: Sender<()>,
}

impl EditorLink {
    /// Connect to the dev host if this process was started by one. Returns `None` when
    /// [`ENV_CONTROL_URL`] is not set. Never blocks on the network: connecting happens on
    /// the background thread.
    pub fn connect(role: &str, name: &str) -> Option<EditorLink> {
        let url = std::env::var(ENV_CONTROL_URL).ok()?;
        let process_id = std::env::var(ENV_PROCESS_ID).ok();
        Self::connect_with(url, process_id, role, name)
    }

    fn connect_with(
        url: String,
        process_id: Option<String>,
        role: &str,
        name: &str,
    ) -> Option<EditorLink> {
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id,
            role: role.to_string(),
            pid: Some(std::process::id()),
            name: name.to_string(),
        };
        let (out_tx, out_rx) = mpsc::channel();
        let (in_tx, in_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let connected = Arc::new(AtomicBool::new(false));
        let thread_connected = connected.clone();
        std::thread::Builder::new()
            .name("mycelium-editor-link".into())
            .spawn(move || {
                run_loop(&url, &hello, &out_rx, &in_tx, &stop_rx, &thread_connected);
                thread_connected.store(false, Ordering::Relaxed);
            })
            .ok()?;
        Some(EditorLink {
            outgoing: out_tx,
            incoming: in_rx,
            connected,
            _stop: stop_tx,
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

enum AttemptOutcome {
    /// Stop trying (EditorLink dropped or host requested Shutdown).
    Stop,
    /// Permanent refusal (version/policy mismatch or invalid control URL).
    Refused(String),
    /// Transient disconnect or connection failure; retry after backoff.
    Retry { err: String, welcomed: bool },
}

fn run_loop(
    url: &str,
    hello: &Hello,
    out_rx: &Receiver<GameMessage>,
    in_tx: &Sender<Event>,
    stop_rx: &Receiver<()>,
    connected: &AtomicBool,
) {
    let mut backoff = INITIAL_BACKOFF;
    let mut logged_disconnected = false;
    loop {
        if matches!(stop_rx.try_recv(), Err(TryRecvError::Disconnected)) {
            return;
        }
        connected.store(false, Ordering::Relaxed);
        match run_once(url, hello, out_rx, in_tx, stop_rx, connected) {
            AttemptOutcome::Stop => return,
            AttemptOutcome::Refused(reason) => {
                eprintln!("mycelium-editor: control channel closed: {reason}");
                return;
            }
            AttemptOutcome::Retry { err, welcomed } => {
                connected.store(false, Ordering::Relaxed);
                if welcomed {
                    backoff = INITIAL_BACKOFF;
                    logged_disconnected = false;
                }
                if !logged_disconnected {
                    eprintln!("mycelium-editor: control channel closed: {err}; reconnecting");
                    logged_disconnected = true;
                }
                match stop_rx.recv_timeout(backoff) {
                    Err(RecvTimeoutError::Timeout) => {
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                    }
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }
}

fn run_once(
    url: &str,
    hello: &Hello,
    out_rx: &Receiver<GameMessage>,
    in_tx: &Sender<Event>,
    stop_rx: &Receiver<()>,
    connected: &AtomicBool,
) -> AttemptOutcome {
    let Some(authority) = url
        .strip_prefix("ws://")
        .and_then(|rest| rest.split('/').next())
    else {
        return AttemptOutcome::Refused(format!("unsupported control URL {url}"));
    };
    let stream = match TcpStream::connect(authority) {
        Ok(stream) => stream,
        Err(e) => {
            return AttemptOutcome::Retry {
                err: e.to_string(),
                welcomed: false,
            };
        }
    };
    let (mut socket, _) = match tungstenite::client(url, stream) {
        Ok(pair) => pair,
        Err(e) => {
            return AttemptOutcome::Retry {
                err: e.to_string(),
                welcomed: false,
            };
        }
    };
    if let Err(e) = socket.get_ref().set_read_timeout(Some(READ_TIMEOUT)) {
        return AttemptOutcome::Retry {
            err: e.to_string(),
            welcomed: false,
        };
    }
    if let Err(err) = send(&mut socket, &GameMessage::Hello(hello.clone())) {
        return AttemptOutcome::Retry {
            err,
            welcomed: false,
        };
    }

    // Fresh per-connection channel for Request replies so slow in-flight tools
    // finishing after a dev host restart can never send a stale Response onto
    // the new host's connection.
    let (resp_tx, resp_rx) = mpsc::channel::<GameMessage>();
    let mut welcomed = false;
    loop {
        if matches!(stop_rx.try_recv(), Err(TryRecvError::Disconnected)) {
            return AttemptOutcome::Stop;
        }
        loop {
            match out_rx.try_recv() {
                Ok(message) => {
                    if let Err(err) = send(&mut socket, &message) {
                        return AttemptOutcome::Retry { err, welcomed };
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return AttemptOutcome::Stop,
            }
        }
        while let Ok(response) = resp_rx.try_recv() {
            if let Err(err) = send(&mut socket, &response) {
                return AttemptOutcome::Retry { err, welcomed };
            }
        }
        let text = match socket.read() {
            Ok(Message::Text(text)) => text,
            Ok(Message::Close(_)) => {
                return AttemptOutcome::Retry {
                    err: "dev host closed the connection".into(),
                    welcomed,
                };
            }
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(e) => {
                return AttemptOutcome::Retry {
                    err: e.to_string(),
                    welcomed,
                };
            }
        };
        let message: HostMessage = match serde_json::from_str(&text) {
            Ok(message) => message,
            Err(e) => {
                return AttemptOutcome::Retry {
                    err: e.to_string(),
                    welcomed,
                };
            }
        };
        let event = match message {
            HostMessage::Welcome => {
                welcomed = true;
                connected.store(true, Ordering::Relaxed);
                continue;
            }
            HostMessage::Refused { reason } => {
                return AttemptOutcome::Refused(format!("refused: {reason}"));
            }
            HostMessage::Shutdown => {
                if in_tx.send(Event::Shutdown).is_ok() {
                    // Keep the WebSocket open until the game actually drops EditorLink
                    // on exit, without reading more messages or reconnecting.
                    loop {
                        while let Ok(message) = out_rx.try_recv() {
                            if send(&mut socket, &message).is_err() {
                                return AttemptOutcome::Stop;
                            }
                        }
                        match stop_rx.recv_timeout(READ_TIMEOUT) {
                            Err(RecvTimeoutError::Timeout) => {}
                            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                                while let Ok(message) = out_rx.try_recv() {
                                    let _ = send(&mut socket, &message);
                                }
                                break;
                            }
                        }
                    }
                }
                let _ = socket.close(None);
                return AttemptOutcome::Stop;
            }
            HostMessage::Request { id, tool, args } => Event::Request(Request {
                tool,
                args,
                id,
                reply: Some(Reply::Channel(resp_tx.clone())),
            }),
            HostMessage::FilesChanged { paths } => Event::FilesChanged(paths),
            // For a browser page only.
            HostMessage::Content { .. } | HostMessage::Restart => continue,
        };
        if in_tx.send(event).is_err() {
            return AttemptOutcome::Stop;
        }
    }
}

fn send(socket: &mut WebSocket<TcpStream>, message: &GameMessage) -> Result<(), String> {
    let text = serde_json::to_string(message).map_err(|e| e.to_string())?;
    socket.send(Message::text(text)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use mycelium_protocol::{Content, ToolOutcome};
    use serde_json::json;

    use super::*;

    fn accept_one(listener: &TcpListener) -> WebSocket<TcpStream> {
        let (stream, _) = listener.accept().unwrap();
        tungstenite::accept(stream).unwrap()
    }

    fn read_hello(ws: &mut WebSocket<TcpStream>) -> Hello {
        let Message::Text(text) = ws.read().unwrap() else {
            panic!("expected hello text frame");
        };
        match serde_json::from_str(&text).unwrap() {
            GameMessage::Hello(hello) => hello,
            other => panic!("expected hello, got {other:?}"),
        }
    }

    fn send_host(ws: &mut WebSocket<TcpStream>, msg: &HostMessage) {
        let text = serde_json::to_string(msg).unwrap();
        ws.send(Message::text(text)).unwrap();
    }

    #[test]
    fn reconnects_after_control_listener_restarts_and_drops_stale_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("ws://{addr}");

        let link = EditorLink::connect_with(url, Some("game-1".into()), "standalone", "Pong")
            .expect("spawned link");

        // First connection succeeds and receives Welcome + an in-flight Request (id=1).
        let mut ws1 = accept_one(&listener);
        let h1 = read_hello(&mut ws1);
        assert_eq!(h1.process_id.as_deref(), Some("game-1"));
        send_host(&mut ws1, &HostMessage::Welcome);
        send_host(
            &mut ws1,
            &HostMessage::Request {
                id: 1,
                tool: "run_tests".into(),
                args: json!({}),
            },
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        let stale_request = loop {
            assert!(Instant::now() < deadline, "did not receive first request");
            if let Some(Event::Request(req)) = link.poll().next() {
                break req;
            }
            std::thread::sleep(Duration::from_millis(10));
        };

        // Drop both the connection and the listener to simulate a dev host restart.
        let _ = ws1.close(None);
        drop(ws1);
        drop(listener);

        let deadline = Instant::now() + Duration::from_secs(5);
        while link.is_connected() {
            assert!(Instant::now() < deadline, "did not notice disconnect");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Rebind the same address and expect the game to reconnect and re-send Hello.
        let listener2 = TcpListener::bind(addr).unwrap();
        let mut ws2 = accept_one(&listener2);
        let h2 = read_hello(&mut ws2);
        assert_eq!(h2.process_id.as_deref(), Some("game-1"));
        assert_eq!(h2.pid, h1.pid);
        send_host(&mut ws2, &HostMessage::Welcome);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !link.is_connected() {
            assert!(Instant::now() < deadline, "did not reconnect");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Answering the stale request from ws1 must NOT be forwarded onto ws2!
        stale_request.respond(ToolOutcome::Ok {
            content: vec![Content::Text {
                text: "stale result".into(),
            }],
        });
        // Send a fresh request on ws2 with the SAME id=1 and verify ws2 only sees the fresh reply.
        send_host(
            &mut ws2,
            &HostMessage::Request {
                id: 1,
                tool: "describe_game".into(),
                args: json!({}),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let fresh_request = loop {
            assert!(Instant::now() < deadline, "did not receive fresh request");
            if let Some(Event::Request(req)) = link.poll().next() {
                break req;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        fresh_request.respond(ToolOutcome::Ok {
            content: vec![Content::Text {
                text: "fresh result".into(),
            }],
        });

        let Message::Text(reply_text) = ws2.read().unwrap() else {
            panic!("expected response text frame");
        };
        let reply: GameMessage = serde_json::from_str(&reply_text).unwrap();
        assert_eq!(
            reply,
            GameMessage::Response {
                id: 1,
                outcome: ToolOutcome::Ok {
                    content: vec![Content::Text {
                        text: "fresh result".into(),
                    }],
                },
            }
        );

        // Shutdown arrives as Event::Shutdown and keeps ws2 open until EditorLink is dropped.
        send_host(&mut ws2, &HostMessage::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_shutdown = false;
        while !got_shutdown {
            assert!(Instant::now() < deadline, "did not receive Event::Shutdown");
            if link.poll().any(|e| matches!(e, Event::Shutdown)) {
                got_shutdown = true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // ws2 is still open while EditorLink is alive (non-blocking peek returns WouldBlock).
        ws2.get_ref()
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        assert!(matches!(
            ws2.read(),
            Err(tungstenite::Error::Io(ref e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
        ));

        // Dropping EditorLink closes ws2 cleanly.
        drop(link);
        ws2.get_ref()
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(matches!(
            ws2.read(),
            Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed)
        ));
    }

    #[test]
    fn refused_hello_does_not_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("ws://{addr}");
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();

        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(600);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let mut ws = tungstenite::accept(stream).unwrap();
                        let _ = read_hello(&mut ws);
                        count.fetch_add(1, Ordering::SeqCst);
                        send_host(
                            &mut ws,
                            &HostMessage::Refused {
                                reason: "version mismatch".into(),
                            },
                        );
                        let _ = ws.close(None);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });

        let link = EditorLink::connect_with(url, Some("game-1".into()), "standalone", "Pong")
            .expect("spawned link");
        server.join().unwrap();
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        assert!(!link.is_connected());
    }
}
