//! Control channel listener: game processes connect here over WebSocket.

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
            if let Ok(ws) = tokio_tungstenite::accept_async(stream).await {
                connection(ws, host, conn).await;
            }
        });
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
    if let Err(reason) = host.attach(&id, hello.pid, link) {
        send(&mut ws, &HostMessage::Refused { reason }).await;
        return;
    }
    send(&mut ws, &HostMessage::Welcome).await;

    let (mut sink, mut stream) = ws.split();
    loop {
        tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(message) => {
                    let Ok(text) = serde_json::to_string(&message) else { continue };
                    if sink.send(Message::text(text)).await.is_err() {
                        break;
                    }
                }
                None => break,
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
                None => break,
            },
        }
    }
    host.detach(&id, conn);
}
