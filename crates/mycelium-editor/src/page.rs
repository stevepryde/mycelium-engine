//! The page link: the browser's WebSocket. Its callbacks run on the page's one thread
//! between frames, and queue what the host sent for the game to take at a tick boundary.
//!
//! A page has no disk: the dev host sends the game's files on the channel once it has
//! welcomed the page, and again as they change. A page cannot be killed and started again:
//! the host's [`HostMessage::Restart`] loads it again.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::task::{Poll, Waker};

use mycelium_protocol::{
    ContentFile, Diagnostic, ENGINE_VERSION, GameMessage, Hello, HostMessage, LogLevel,
    PROTOCOL_VERSION, QUERY_CONTROL_URL, QUERY_PROCESS_ID,
};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{CloseEvent, MessageEvent, WebSocket};

use crate::{Event, Reply, Request};

thread_local! {
    /// The channel from the dev host's welcome until it closes: what [`fail`] closes.
    static OPEN: RefCell<Option<WebSocket>> = const { RefCell::new(None) };
}

/// The page's connection to the dev host, once the host has welcomed it and sent the game.
pub struct EditorLink {
    state: Rc<RefCell<State>>,
    handlers: Handlers,
}

/// What the socket's callbacks have learned, for the game to take.
#[derive(Default)]
struct State {
    stage: Stage,
    /// Why the host refused the hello.
    refused: Option<String>,
    /// The game's files, or why there are none: what the future [`EditorLink::connect`]
    /// returned resolves to.
    started: Option<Result<Vec<ContentFile>, String>>,
    waker: Option<Waker>,
    inbox: VecDeque<Event>,
    /// Why the channel closed after the game started.
    closed: Option<String>,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Stage {
    /// The hello is sent or about to be; no answer yet.
    #[default]
    Hello,
    /// Welcomed; the game's files have not arrived.
    Welcomed,
    /// The game has its files.
    Running,
}

impl EditorLink {
    /// Connect to the dev host if it serves this page: its address names the process
    /// (`?process=<id>`) and the control channel (`&control=<ws url>`). Returns `None`
    /// without both. The future resolves once the host has welcomed the page and sent every
    /// file under `game/` (paths relative to the project root, data in base64), or to the
    /// reason it did not, as one sentence for the page to show: the host's refusal, or that
    /// it cannot be reached.
    pub fn connect(
        role: &str,
        name: &str,
    ) -> Option<impl Future<Output = Result<(EditorLink, Vec<ContentFile>), String>> + use<>> {
        let query = web_sys::window()?.location().search().ok()?;
        let params = web_sys::UrlSearchParams::new_with_str(&query).ok()?;
        let url = params.get(QUERY_CONTROL_URL)?;
        let process_id = params.get(QUERY_PROCESS_ID)?;
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            engine_version: ENGINE_VERSION.to_string(),
            process_id: Some(process_id),
            role: role.to_string(),
            pid: None,
            name: name.to_string(),
        };
        Some(open(url, hello))
    }

    /// Take everything the dev host sent since the last call. Never blocks.
    pub fn poll(&self) -> impl Iterator<Item = Event> + '_ {
        std::mem::take(&mut self.state.borrow_mut().inbox).into_iter()
    }

    /// Whether the connection is still open.
    pub fn is_connected(&self) -> bool {
        self.state.borrow().closed.is_none()
    }

    /// Why the channel closed, once it has: the dev host's reason, or that it closed.
    pub fn closed(&self) -> Option<String> {
        self.state.borrow().closed.clone()
    }

    pub fn log(&self, level: LogLevel, message: impl Into<String>) {
        let message = GameMessage::Log {
            level,
            message: message.into(),
        };
        send(&self.handlers.socket, &message);
    }

    pub fn diagnostic(&self, diagnostic: Diagnostic) {
        send(&self.handlers.socket, &GameMessage::Diagnostic(diagnostic));
    }
}

/// The page cannot go on: tell the dev host why, as an error log line, and close the
/// channel, so that the host knows this process has stopped. Does nothing when the channel
/// is not open. For a panic, or a game that cannot start, where the link is not at hand.
pub fn fail(message: &str) {
    let open = OPEN.with(|open| open.try_borrow_mut().ok().and_then(|mut open| open.take()));
    if let Some(socket) = open {
        let message = GameMessage::Log {
            level: LogLevel::Error,
            message: message.to_string(),
        };
        send(&socket, &message);
        // The log line goes out before the close.
        let _ = socket.close();
    }
}

/// Open the channel to `url`, say `hello`, and wait for the welcome and the game's files.
async fn open(url: String, hello: Hello) -> Result<(EditorLink, Vec<ContentFile>), String> {
    let socket = WebSocket::new(&url)
        .map_err(|_| format!("Cannot open the dev host's control channel at {url}"))?;
    let state = Rc::new(RefCell::new(State::default()));
    let handlers = Handlers::new(socket, &state, url, hello);
    let files = std::future::poll_fn(|cx| {
        let mut state = state.borrow_mut();
        match state.started.take() {
            Some(started) => Poll::Ready(started),
            None => {
                state.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    })
    .await?;
    Ok((EditorLink { state, handlers }, files))
}

/// The socket and its callbacks. Dropping it closes the channel.
struct Handlers {
    socket: WebSocket,
    _open: Closure<dyn FnMut()>,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _close: Closure<dyn FnMut(CloseEvent)>,
}

impl Handlers {
    fn new(socket: WebSocket, state: &Rc<RefCell<State>>, url: String, hello: Hello) -> Self {
        let open = Closure::<dyn FnMut()>::new({
            let socket = socket.clone();
            move || send(&socket, &GameMessage::Hello(hello.clone()))
        });
        let message = Closure::<dyn FnMut(MessageEvent)>::new({
            let socket = socket.clone();
            let state = Rc::clone(state);
            move |event: MessageEvent| {
                // The host sends text frames only.
                if let Some(text) = event.data().as_string() {
                    receive(&state, &socket, &text);
                }
            }
        });
        let close = Closure::<dyn FnMut(CloseEvent)>::new({
            let state = Rc::clone(state);
            move |event: CloseEvent| closed(&state, &url, event.reason())
        });
        socket.set_onopen(Some(open.as_ref().unchecked_ref()));
        socket.set_onmessage(Some(message.as_ref().unchecked_ref()));
        socket.set_onclose(Some(close.as_ref().unchecked_ref()));
        Self {
            socket,
            _open: open,
            _message: message,
            _close: close,
        }
    }
}

impl Drop for Handlers {
    fn drop(&mut self) {
        // A callback must not run once its closure is gone.
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        let _ = self.socket.close();
        forget_open();
    }
}

/// Act on one message from the host: what the game takes at a tick boundary is queued,
/// in the order it came.
fn receive(state: &RefCell<State>, socket: &WebSocket, text: &str) {
    let message: HostMessage = match serde_json::from_str(text) {
        Ok(message) => message,
        Err(error) => {
            let problem = format!("the dev host sent a message this page cannot read: {error}");
            web_sys::console::error_1(&problem.as_str().into());
            let problem = GameMessage::Log {
                level: LogLevel::Error,
                message: problem,
            };
            send(socket, &problem);
            return;
        }
    };
    let mut state = state.borrow_mut();
    let event = match (message, state.stage) {
        // The shell was rebuilt: whatever the game was doing, load it again.
        (HostMessage::Restart, _) => {
            if let Some(window) = web_sys::window() {
                let _ = window.location().reload();
            }
            return;
        }
        (HostMessage::Refused { reason }, _) => {
            state.refused = Some(reason);
            return;
        }
        (HostMessage::Welcome, Stage::Hello) => {
            state.stage = Stage::Welcomed;
            OPEN.with(|open| *open.borrow_mut() = Some(socket.clone()));
            return;
        }
        (HostMessage::Content { files }, Stage::Welcomed) => {
            state.stage = Stage::Running;
            state.started = Some(Ok(files));
            let waker = state.waker.take();
            drop(state);
            waker.into_iter().for_each(Waker::wake);
            return;
        }
        // Nothing else comes before the welcome, and a second one says nothing.
        (_, Stage::Hello) | (HostMessage::Welcome, _) => return,
        (HostMessage::Content { files }, _) => Event::Content(files),
        (HostMessage::FilesChanged { paths }, _) => Event::FilesChanged(paths),
        (HostMessage::Shutdown, _) => Event::Shutdown,
        (HostMessage::Request { id, tool, args }, _) => Event::Request(Request {
            tool,
            args,
            id,
            reply: Some(Reply::Socket(socket.clone())),
        }),
    };
    state.inbox.push_back(event);
}

/// The channel closed: before the game started, that is why it cannot; after, why it
/// stops.
fn closed(state: &RefCell<State>, url: &str, reason: String) {
    forget_open();
    let mut state = state.borrow_mut();
    match state.stage {
        Stage::Hello => {
            let why = match state.refused.take() {
                Some(reason) => format!("The dev host refused this page: {reason}"),
                None => format!("Cannot reach the dev host at {url}"),
            };
            state.started = Some(Err(why));
        }
        Stage::Welcomed => {
            state.started = Some(Err(
                "The dev host closed the control channel before it sent the game".to_string(),
            ));
        }
        Stage::Running => {
            let why = match reason.is_empty() {
                true => "the dev host closed the control channel".to_string(),
                false => reason,
            };
            state.closed.get_or_insert(why);
        }
    }
    let waker = state.waker.take();
    drop(state);
    waker.into_iter().for_each(Waker::wake);
}

fn forget_open() {
    OPEN.with(|open| {
        if let Ok(mut open) = open.try_borrow_mut() {
            *open = None;
        }
    });
}

pub(crate) fn send(socket: &WebSocket, message: &GameMessage) {
    if let Ok(text) = serde_json::to_string(message) {
        // Refused only while the socket is still connecting, before the hello.
        let _ = socket.send_with_str(&text);
    }
}
