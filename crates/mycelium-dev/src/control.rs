//! Loopback WebSocket control hub (`DEV-2`, `HOT-2`, `HOT-5`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{GameMessage, HostMessage, ToolOutcome};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::http::{StatusCode, header};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::host::DevHost;

const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Active WebSocket link for one connected game process.
pub struct ControlLink {
    pub conn_id: u64,
    pub tx: mpsc::UnboundedSender<HostMessage>,
    pub pending: Arc<Mutex<HashMap<u64, oneshot::Sender<ToolOutcome>>>>,
}

/// Serve inbound WebSocket connections from supervised native and browser processes.
pub async fn serve(listener: TcpListener, host: DevHost) {
    let next_conn = Arc::new(AtomicU64::new(1));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let conn_id = next_conn.fetch_add(1, Ordering::Relaxed);
        let host = host.clone();
        tokio::spawn(async move {
            let mut browser_origin = false;
            let check = OriginCheck(host.web_origin(), &mut browser_origin);
            if let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, check).await {
                handle_connection(ws, host, conn_id, browser_origin).await;
            }
        });
    }
}

/// Accepts connections without an `Origin` header (native processes) or whose `Origin`
/// exactly matches the dev host's loopback web listener; refuses all other browser origins.
struct OriginCheck<'a>(&'a str, &'a mut bool);

impl Callback for OriginCheck<'_> {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        match request.headers().get(header::ORIGIN) {
            Some(sent) if sent.as_bytes() != self.0.as_bytes() => {
                let mut refused = ErrorResponse::new(Some(
                    "only the dev host's own pages may open the control channel".into(),
                ));
                *refused.status_mut() = StatusCode::FORBIDDEN;
                Err(refused)
            }
            origin => {
                *self.1 = origin.is_some();
                Ok(response)
            }
        }
    }
}

async fn send_msg(ws: &mut WebSocketStream<TcpStream>, msg: &HostMessage) {
    if let Ok(json) = serde_json::to_string(msg) {
        let _ = ws.send(Message::text(json)).await;
    }
}

async fn next_game_message<S>(ws: &mut S) -> Option<Result<GameMessage, String>>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match ws.next().await? {
            Ok(Message::Text(text)) => {
                return Some(serde_json::from_str::<GameMessage>(&text).map_err(|e| e.to_string()));
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

async fn handle_connection(
    mut ws: WebSocketStream<TcpStream>,
    host: DevHost,
    conn_id: u64,
    browser_origin: bool,
) {
    let (hello, proof) = match tokio::time::timeout(HELLO_TIMEOUT, next_game_message(&mut ws)).await
    {
        Ok(Some(Ok(GameMessage::Hello(hello)))) => (hello, None),
        Ok(Some(Ok(GameMessage::BrowserHello { hello, proof }))) if browser_origin => {
            (hello, Some(proof))
        }
        Ok(Some(Ok(_))) | Ok(Some(Err(_))) | Ok(None) | Err(_) => {
            send_msg(
                &mut ws,
                &HostMessage::Refused {
                    reason: "the first control message must be a valid Hello".to_string(),
                },
            )
            .await;
            let _ = ws.close(None).await;
            return;
        }
    };

    if let Some(reason) = hello.incompatibility() {
        send_msg(&mut ws, &HostMessage::Refused { reason }).await;
        let _ = ws.close(None).await;
        return;
    }

    let Some(process_id) = hello.process_id.clone() else {
        send_msg(
            &mut ws,
            &HostMessage::Refused {
                reason: "Hello missing process_id; only supervised processes may connect"
                    .to_string(),
            },
        )
        .await;
        let _ = ws.close(None).await;
        return;
    };

    let (tx, mut rx) = mpsc::unbounded_channel();
    let pending = Arc::new(Mutex::new(HashMap::new()));
    let link = ControlLink {
        conn_id,
        tx,
        pending: pending.clone(),
    };

    if let Err(reason) =
        host.attach_connection(&process_id, &hello.role, hello.pid, link, proof.as_ref())
    {
        send_msg(&mut ws, &HostMessage::Refused { reason }).await;
        let _ = ws.close(None).await;
        return;
    }

    let mut annotations = crate::browser_annotations::BrowserAnnotations::default();
    let (mut sink, mut stream) = ws.split();
    let close_reason: Option<&'static str> = loop {
        tokio::select! {
            outgoing = rx.recv() => match outgoing {
                Some(msg) => {
                    let is_shutdown = matches!(msg, HostMessage::Shutdown);
                    let Ok(text) = serde_json::to_string(&msg) else {
                        continue;
                    };
                    if sink.send(Message::text(text)).await.is_err() {
                        break None;
                    }
                    if is_shutdown {
                        break Some("shutdown");
                    }
                }
                None => break Some("closed by host"),
            },
            incoming = next_game_message(&mut stream) => match incoming {
                Some(Ok(GameMessage::BrowserAnnotations { request })) => {
                    if let Some(reply) = annotations.handle(&host, &process_id, conn_id, browser_origin, request).await
                        && let Ok(text) = serde_json::to_string(&reply)
                        && sink.send(Message::text(text)).await.is_err()
                    {
                        break None;
                    }
                }
                Some(Ok(msg)) => {
                    host.handle_game_message(&process_id, conn_id, msg);
                }
                Some(Err(err)) => {
                    host.record_protocol_error(&process_id, &err);
                }
                None => break None,
            }
        }
    };

    if let Some(reason) = close_reason {
        let _ = sink
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: reason.into(),
            })))
            .await;
    }
    let _ = sink.close().await;

    host.detach_connection(&process_id, conn_id, close_reason);
}
