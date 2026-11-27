//! Control channel listener: game processes connect here over WebSocket.
//!
//! Any page a browser has open may open a WebSocket to loopback, and says where it came from
//! in `Origin`. So a connection with an `Origin` is accepted only from the dev host's own
//! pages; a native process sends none.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{GameMessage, HostMessage, LogLevel, RELOAD_LOG};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::{StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::host::{Host, Link};

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn serve(listener: TcpListener, host: Arc<Host>) {
    let next_conn = Arc::new(AtomicU64::new(1));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let conn = next_conn.fetch_add(1, Ordering::Relaxed);
        let host = host.clone();
        tokio::spawn(async move {
            let check = OriginCheck(host.web_origin.clone());
            if let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, check).await {
                connection(ws, host, conn).await;
            }
        });
    }
}

/// Accepts a handshake that carries no `Origin`, or this one; refuses any other.
struct OriginCheck(String);

impl Callback for OriginCheck {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        match request.headers().get(header::ORIGIN) {
            Some(sent) if sent.as_bytes() != self.0.as_bytes() => {
                let mut refused = ErrorResponse::new(Some(
                    "only the dev host's own pages may open the control channel".into(),
                ));
                *refused.status_mut() = StatusCode::FORBIDDEN;
                Err(refused)
            }
            _ => Ok(response),
        }
    }
}

async fn send(ws: &mut WebSocketStream<TcpStream>, message: &HostMessage) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = ws.send(Message::text(text)).await;
    }
}

async fn next_message<S>(ws: &mut S) -> Option<Result<GameMessage, String>>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match ws.next().await? {
            Ok(Message::Text(text)) => {
                return Some(serde_json::from_str(&text).map_err(|e| e.to_string()));
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

async fn connection(mut ws: WebSocketStream<TcpStream>, host: Arc<Host>, conn: u64) {
    let hello = match tokio::time::timeout(HELLO_TIMEOUT, next_message(&mut ws)).await {
        Ok(Some(Ok(GameMessage::Hello(hello)))) => hello,
        _ => {
            let reason = "the first message must be a hello".to_string();
            send(&mut ws, &HostMessage::Refused { reason }).await;
            return;
        }
    };
    if let Some(reason) = hello.incompatibility() {
        send(&mut ws, &HostMessage::Refused { reason }).await;
        let _ = ws.close(None).await;
        return;
    }
    let Some(id) = hello.process_id.clone() else {
        let reason =
            "hello has no process id; only processes started by this dev host may connect".into();
        send(&mut ws, &HostMessage::Refused { reason }).await;
        return;
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let link = Link {
        conn,
        name: hello.name.clone(),
        tx,
        pending: HashMap::new(),
    };
    // Queues the welcome, and a page's files, ahead of anything else.
    if let Err(reason) = host.attach(&id, &hello.role, hello.pid, link) {
        send(&mut ws, &HostMessage::Refused { reason }).await;
        return;
    }

    let (mut sink, mut stream) = ws.split();
    // Why the host closes the channel, when it is the one closing it.
    let why = loop {
        tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(message) => {
                    let Ok(text) = serde_json::to_string(&message) else { continue };
                    if sink.send(Message::text(text)).await.is_err() {
                        break None;
                    }
                }
                // The host dropped the link: a stopped or replaced page says which.
                None => break host.closed_why(&id, conn),
            },
            incoming = next_message(&mut stream) => match incoming {
                Some(Ok(GameMessage::Response { id: request, outcome })) => {
                    host.complete(&id, conn, request, outcome);
                }
                Some(Ok(GameMessage::Log { level, message })) => {
                    let level_name = match level {
                        LogLevel::Error => "error",
                        LogLevel::Warn => "warn",
                        LogLevel::Info => "info",
                        LogLevel::Debug => "debug",
                    };
                    let keep = level == LogLevel::Error || message.starts_with(RELOAD_LOG);
                    host.push_log(&id, keep, format!("[{level_name}] {message}"));
                }
                Some(Ok(GameMessage::Diagnostic(diagnostic))) => {
                    host.push_log(&id, true, diagnostic.to_string());
                }
                Some(Ok(GameMessage::Hello(_))) => {}
                Some(Err(e)) => host.push_log(&id, true, format!("[host] bad control message: {e}")),
                None => break None,
            },
        }
    };
    host.detach(&id, conn);
    // Says goodbye properly, with the reason a page shows when there is one.
    if let Some(reason) = why {
        let frame = CloseFrame {
            code: CloseCode::Normal,
            reason: reason.into(),
        };
        let _ = sink.send(Message::Close(Some(frame))).await;
    }
    let _ = sink.close().await;
}
