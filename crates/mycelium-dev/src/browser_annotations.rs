//! Development browser tabs share the project's annotation file. Only the
//! supervised browser socket can issue these edits. Explicit sends also require
//! the first-party launch proof checked at connection time.

use mycelium_protocol::wire::BrowserProof;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use mycelium_protocol::{
    AnnotationKind, AnnotationReply, AnnotationStatus, DirectorAnnotation, HostMessage,
    annotations::{insert, load, remove, replace},
    wire::BrowserAnnotationRequest as Request,
};

use crate::host::DevHost;

/// One tab receives a fresh proof in its launch document. Hard reloads
/// reuse the tab's session storage. Native delivery credentials never leave the host.
pub(crate) struct BrowserLaunch {
    issued: AtomicBool,
    proof: BrowserProof,
}

impl BrowserLaunch {
    pub(crate) fn new() -> Result<Self, String> {
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| format!("Cannot authorize browser launch: {e}"))?;
        Ok(Self {
            proof: BrowserProof(format!("{:032x}", u128::from_le_bytes(nonce))),
            issued: AtomicBool::new(false),
        })
    }

    pub(crate) fn issued(&self) -> bool {
        self.issued.load(Ordering::Acquire)
    }

    pub(crate) fn issue(&self) -> Option<&str> {
        (!self.issued.swap(true, Ordering::AcqRel)).then_some(&self.proof.0)
    }

    pub(crate) fn accepts(&self, proof: Option<&BrowserProof>) -> bool {
        self.issued.load(Ordering::Acquire) && proof == Some(&self.proof)
    }
}

#[derive(Default)]
pub(crate) struct BrowserAnnotations {
    undo: Option<Undo>,
    last_seen: Option<Vec<DirectorAnnotation>>,
}

enum Undo {
    Remove(DirectorAnnotation),
    Restore(DirectorAnnotation),
    Revert(Box<(DirectorAnnotation, DirectorAnnotation)>),
}

impl BrowserAnnotations {
    pub(crate) async fn handle(
        &mut self,
        host: &DevHost,
        id: &str,
        connection: u64,
        browser_origin: bool,
        request: Request,
    ) -> Option<HostMessage> {
        let submitted = !matches!(request, Request::Refresh);
        let allowed = browser_origin
            && host
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(id)
                .is_some_and(|proc| {
                    proc.browser
                        && proc.running
                        && proc.link.as_ref().is_some_and(|l| l.conn_id == connection)
                });
        let result = if allowed {
            let root = host.project_root().to_owned();
            let mut undo = self.undo.take();
            match tokio::task::spawn_blocking(move || {
                let result =
                    change(&root, request, &mut undo).and_then(|send| Ok((send, load(&root)?)));
                (undo, result)
            })
            .await
            {
                Ok((undo, result)) => {
                    self.undo = undo;
                    result.map(|(send, records)| {
                        if let Some((annotation, revision)) = send {
                            host.deliver_browser_instruction(id, connection, annotation, revision);
                        }
                        records
                    })
                }
                Err(err) => Err(err.to_string()),
            }
        } else {
            Err("Annotations require a supervised project browser".into())
        };
        if let Ok(notes) = &result {
            if !submitted && self.last_seen.as_ref() == Some(notes) {
                return None;
            }
            self.last_seen = Some(notes.clone());
        }
        Some(HostMessage::BrowserAnnotations { submitted, result })
    }
}

/// Dispatch only the exact human submission saved by this edit, never a
/// later revision or a restored/loaded queued instruction.
fn change(
    root: &Path,
    request: Request,
    undo: &mut Option<Undo>,
) -> Result<Option<(String, u64)>, String> {
    let previous = |id: &str, revision| {
        load(root)?
            .into_iter()
            .find(|r| r.id == id && r.revision == revision)
            .ok_or_else(|| "Annotation changed. Reopen it before editing.".to_string())
    };
    let mut update = |old: DirectorAnnotation, new, send: bool| {
        let saved = replace(root, &old, new)?;
        let delivery = send.then(|| (saved.id.clone(), saved.revision));
        *undo = Some(Undo::Revert(Box::new((saved, old))));
        Ok(delivery)
    };
    match request {
        Request::Refresh => Ok(None),
        Request::Retry { id, revision } => {
            let old = previous(&id, revision)?;
            if old.kind != AnnotationKind::Instruction || old.status != AnnotationStatus::Queued {
                return Err("Only queued instructions can be retried".into());
            }
            Ok(Some((id, revision)))
        }
        Request::Create { mut note } => {
            note.id.clear();
            note.revision = 0;
            note.author = "human".into();
            note.replies.clear();
            note.status = if note.kind == AnnotationKind::Instruction {
                AnnotationStatus::Queued
            } else {
                AnnotationStatus::Saved
            };
            // A browser has no native capture path to share with other clients.
            note.screenshot_path = None;
            note.tape_path = None;
            for pin in &mut note.pins {
                pin.thumbnail_path = None;
            }
            let saved = insert(root, *note)?;
            let delivery = (saved.kind == AnnotationKind::Instruction)
                .then(|| (saved.id.clone(), saved.revision));
            *undo = Some(Undo::Remove(saved));
            Ok(delivery)
        }
        Request::Update {
            id,
            revision,
            kind,
            text,
        } => {
            let old = previous(&id, revision)?;
            if old.kind == AnnotationKind::Instruction || kind == AnnotationKind::Instruction {
                return Err("Reply to an instruction instead of editing it".into());
            }
            let mut new = old.clone();
            new.text = text;
            new.kind = kind;
            update(old, new, false)
        }
        Request::Reply { id, revision, text } => {
            let old = previous(&id, revision)?;
            if old.kind != AnnotationKind::Instruction || text.trim().is_empty() {
                return Err("Choose an instruction and enter a reply".into());
            }
            let mut new = old.clone();
            new.replies.push(AnnotationReply {
                author: "human".into(),
                text,
            });
            new.status = AnnotationStatus::Queued;
            update(old, new, true)
        }
        Request::Resolve { id, revision } => {
            let old = previous(&id, revision)?;
            let mut new = old.clone();
            new.status = AnnotationStatus::Resolved;
            update(old, new, false)
        }
        Request::Delete { id, revision } => {
            let old = previous(&id, revision)?;
            remove(root, &old)?;
            *undo = Some(Undo::Restore(old));
            Ok(None)
        }
        Request::Undo => {
            match undo.as_ref().ok_or("Nothing to undo")? {
                Undo::Remove(note) => remove(root, note)?,
                Undo::Restore(note) => {
                    insert(root, note.clone())?;
                }
                Undo::Revert(pair) => {
                    replace(root, &pair.0, pair.1.clone())?;
                }
            }
            *undo = None;
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, time::Duration};

    use futures_util::{SinkExt, StreamExt};
    use mycelium_protocol::{ENGINE_VERSION, EngineConfig, GameMessage, Hello, PROTOCOL_VERSION};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{
        MaybeTlsStream, WebSocketStream, connect_async,
        tungstenite::{Message, client::IntoClientRequest, http::header},
    };

    use super::*;

    type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

    async fn receive(socket: &mut Socket) -> HostMessage {
        let frame = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("timed out waiting for the host")
            .unwrap()
            .unwrap();
        serde_json::from_str(frame.to_text().unwrap()).unwrap()
    }

    async fn send(socket: &mut Socket, message: &GameMessage) {
        socket
            .send(Message::text(serde_json::to_string(message).unwrap()))
            .await
            .unwrap();
    }

    async fn request(
        socket: &mut Socket,
        request: Request,
    ) -> Result<Vec<DirectorAnnotation>, String> {
        send(socket, &GameMessage::BrowserAnnotations { request }).await;
        let HostMessage::BrowserAnnotations { result, .. } = receive(socket).await else {
            panic!("expected annotation response");
        };
        result
    }

    #[tokio::test]
    async fn only_project_browser_edits_reach_disk_and_agent_updates_win_stale_writes() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let origin = "http://127.0.0.1:47121";
        let host = DevHost::new(
            dir.path().to_owned(),
            EngineConfig::default(),
            url.clone(),
            origin.into(),
        );
        host.register_external_process("web", "web", true);
        let task = tokio::spawn(crate::control::serve(listener, host));

        for browser_origin in [false, true] {
            let mut handshake = url.as_str().into_client_request().unwrap();
            if browser_origin {
                handshake
                    .headers_mut()
                    .insert(header::ORIGIN, origin.parse().unwrap());
            }
            let (mut socket, _) = connect_async(handshake).await.unwrap();
            send(
                &mut socket,
                &GameMessage::Hello(Hello {
                    protocol_version: PROTOCOL_VERSION,
                    engine_version: ENGINE_VERSION.into(),
                    process_id: Some("web".into()),
                    role: "web".into(),
                    pid: None,
                    title: "preview".into(),
                }),
            )
            .await;
            assert!(matches!(receive(&mut socket).await, HostMessage::Welcome));
            assert!(matches!(
                receive(&mut socket).await,
                HostMessage::Content { .. }
            ));
            let created = request(
                &mut socket,
                Request::Create {
                    note: Box::new(DirectorAnnotation {
                        kind: AnnotationKind::Instruction,
                        text: "Check the door".into(),
                        ..Default::default()
                    }),
                },
            )
            .await;
            if !browser_origin {
                assert!(created.is_err());
                assert!(load(dir.path()).unwrap().is_empty());
                continue;
            }
            let mut created = created.unwrap();
            let original = created.pop().unwrap();
            assert!(matches!(
                receive(&mut socket).await,
                HostMessage::DirectorDelivery { error: Some(_), .. }
            ));
            let mut latest = load(dir.path()).unwrap().pop().unwrap();
            assert_eq!(latest.status, AnnotationStatus::Queued);
            latest.status = AnnotationStatus::Ready;
            latest.replies.push(AnnotationReply {
                author: "agent".into(),
                text: "Fixed".into(),
            });
            replace(dir.path(), &original, latest).unwrap();
            assert!(request(&mut socket, Request::Undo).await.is_err());
            let updated = request(&mut socket, Request::Refresh).await.unwrap();
            assert_eq!(updated[0].replies.last().unwrap().text, "Fixed");
        }
        task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn browser_send_and_reply_require_the_launch_document() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let web = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = web.local_addr().unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let origin = format!("http://{addr}");
        let host = DevHost::new(
            dir.path().to_owned(),
            EngineConfig::default(),
            url.clone(),
            origin.clone(),
        );
        host.register_external_process("tab", "web", true);
        let page = "/web/?process=tab";
        let route = crate::delivery::tests::fixture(dir.path());
        {
            std::fs::write(dir.path().join("index.html"), "<html><head></head></html>").unwrap();
            host.inner
                .page_dirs
                .lock()
                .unwrap()
                .insert("web".into(), dir.path().into());
            let mut processes = host.inner.processes.lock().unwrap();
            let tab = processes.get_mut("tab").unwrap();
            tab.director_route = Some(route.clone());
            tab.page_url = Some(format!("{origin}{page}"));
        }
        let router = crate::pages::router(host.clone());
        let web_task = tokio::spawn(async move {
            axum::serve(web, router).await.unwrap();
        });
        let task = tokio::spawn(crate::control::serve(listener, host.clone()));
        let proof_for = |location: &'static str| async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            client.write_all(format!(
                "GET {location} HTTP/1.1\r\nHost: {addr}\r\nSec-Fetch-Dest: document\r\nSec-Fetch-Mode: navigate\r\nConnection: close\r\n\r\n"
            ).as_bytes()).await.unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).await.unwrap();
            let (_, rest) = response.split_once(r#"id="mycelium-browser-launch" content=""#)?;
            Some(BrowserProof(rest.split_once('"')?.0.into()))
        };
        assert!(proof_for("/web/?process=other").await.is_none());
        let proof = proof_for(page).await.expect("launch credential");
        assert!(proof_for(page).await.is_none());
        let public = host.list_processes().to_string();
        assert!(!public.contains(&proof.0) && !public.contains(&route.ticket));

        let open = |proof| {
            let mut handshake = url.as_str().into_client_request().unwrap();
            handshake
                .headers_mut()
                .insert(header::ORIGIN, origin.parse().unwrap());
            async move {
                let (mut socket, _) = connect_async(handshake).await.unwrap();
                send(
                    &mut socket,
                    &GameMessage::BrowserHello {
                        hello: Hello {
                            protocol_version: PROTOCOL_VERSION,
                            engine_version: ENGINE_VERSION.into(),
                            process_id: Some("tab".into()),
                            role: "web".into(),
                            pid: None,
                            title: "preview".into(),
                        },
                        proof,
                    },
                )
                .await;
                socket
            }
        };
        let wrong = BrowserLaunch::new().unwrap().proof;
        let mut rejected = open(wrong).await;
        assert!(matches!(
            receive(&mut rejected).await,
            HostMessage::Refused { .. }
        ));
        let mut socket = open(proof).await;
        assert!(matches!(receive(&mut socket).await, HostMessage::Welcome));
        assert!(matches!(
            receive(&mut socket).await,
            HostMessage::Content { .. }
        ));
        request(
            &mut socket,
            Request::Create {
                note: Box::new(DirectorAnnotation {
                    kind: AnnotationKind::Instruction,
                    text: "Repaint the door".into(),
                    ..Default::default()
                }),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            receive(&mut socket).await,
            HostMessage::DirectorDelivery { error: None, .. }
        ));
        let note = load(dir.path()).unwrap().pop().unwrap();
        assert_eq!(note.status, AnnotationStatus::NeedsInput);
        request(
            &mut socket,
            Request::Reply {
                id: note.id,
                revision: note.revision,
                text: "Blue".into(),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            receive(&mut socket).await,
            HostMessage::DirectorDelivery { error: None, .. }
        ));
        let review = load(dir.path()).unwrap().pop().unwrap();
        assert_eq!(review.status, AnnotationStatus::Ready);
        assert_eq!(review.replies.last().unwrap().text, "Repainted the door.");
        task.abort();
        web_task.abort();
    }
}
