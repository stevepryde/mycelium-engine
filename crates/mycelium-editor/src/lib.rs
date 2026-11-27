//! In-process half of the control channel. Linked only by editor builds.
//!
//! A native process connects out to the dev host named by
//! [`ENV_CONTROL_URL`](mycelium_protocol::ENV_CONTROL_URL) with [`EditorLink::connect`]: a
//! background thread does the socket I/O. If there is no dev host, or it goes away, the game
//! keeps running.
//!
//! A browser page connects to the dev host its address names
//! (`?process=<id>&control=<ws url>`) with the browser's WebSocket, and waits for the
//! game's files, which the host sends on the channel: [`EditorLink::connect`] there returns
//! a future. A page that loses its dev host stops (`EditorLink::closed`).
//!
//! Either way the game thread calls [`EditorLink::poll`] at a tick boundary and answers each
//! [`Request`].

use std::sync::mpsc::{self, Receiver, Sender};

pub use mycelium_protocol::{
    Content, ContentFile, Diagnostic, ENV_DATA_DIR, GameMessage, LogLevel, RELOAD_LOG, Severity,
    ToolOutcome,
};
use serde_json::Value;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod page;

#[cfg(not(target_arch = "wasm32"))]
pub use native::EditorLink;
#[cfg(target_arch = "wasm32")]
pub use page::{EditorLink, fail};

/// Something from the dev host for the game thread to act on.
#[derive(Debug)]
pub enum Event {
    /// Run a tool and answer with [`Request::respond`].
    Request(Request),
    /// Files changed; paths are relative to the project root, e.g. `game/ball/ball.ron`.
    FilesChanged(Vec<String>),
    /// The dev host asked this process to shut down cleanly.
    Shutdown,
    /// A page only: the new bytes of these files (`None` for a file that is gone), which the
    /// page holds in place of a disk. The [`Event::FilesChanged`] naming them follows.
    #[cfg(target_arch = "wasm32")]
    Content(Vec<ContentFile>),
}

/// A tool call from the dev host. Dropping it unanswered answers
/// [`ToolOutcome::NotImplemented`].
#[derive(Debug)]
pub struct Request {
    pub tool: String,
    pub args: Value,
    id: u64,
    reply: Option<Reply>,
}

/// Where a [`Request`]'s answer goes.
#[derive(Debug)]
enum Reply {
    /// To the native link's I/O thread, or to the caller of [`Request::local`].
    Channel(Sender<GameMessage>),
    /// Straight onto a page's control channel: a page has no thread to hand it to, and a
    /// screenshot is answered from outside the frame loop.
    #[cfg(target_arch = "wasm32")]
    Socket(web_sys::WebSocket),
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
            reply: Some(Reply::Channel(reply)),
        };
        (request, answers)
    }

    pub fn respond(mut self, outcome: ToolOutcome) {
        self.send(outcome);
    }

    fn send(&mut self, outcome: ToolOutcome) {
        let message = GameMessage::Response {
            id: self.id,
            outcome,
        };
        match self.reply.take() {
            Some(Reply::Channel(reply)) => {
                let _ = reply.send(message);
            }
            #[cfg(target_arch = "wasm32")]
            Some(Reply::Socket(socket)) => page::send(&socket, &message),
            None => {}
        }
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.send(ToolOutcome::NotImplemented);
    }
}
