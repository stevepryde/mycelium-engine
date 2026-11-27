//! A page against a real dev host, with raw WebSocket and HTTP clients in the browser tab's
//! place: the host's side of a page needs no browser build to prove.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::prelude::{BASE64_STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use mycelium_protocol::{
    Content, ENGINE_VERSION, GameMessage, Hello, HostMessage, PROTOCOL_VERSION, ToolOutcome,
};
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::DevHost;
use crate::host::Host;

type Tab = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A project with one browser role, `web`, which joins a server.
async fn project() -> (tempfile::TempDir, DevHost, Arc<Host>) {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "myce.ron",
        r#"(mcp_port: 0, roles: {
            "web": (package: "client", browser: true, args: ["--connect", "127.0.0.1:7813"]),
        })"#,
    );
    write("game/game.ron", "(title: \"Pong\")");
    write("game/ball/ball.behaviour.nybl", "on tick { }");
    write("game/ball.test.nybl", "test \"ball\" { }");
    write("game/gone.ron", "()");
    write("game/.notes", "not content");
    let (dev, host) = crate::serve(dir.path()).await.unwrap();
    (dir, dev, host)
}

/// The query pairs of a page address, decoded as a page reads them.
fn query(url: &str) -> Vec<(String, String)> {
    let decode = |text: &str| percent_decode_str(text).decode_utf8().unwrap().into_owned();
    let (_, query) = url.split_once('?').unwrap();
    query
        .split('&')
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap();
            (decode(name), decode(value))
        })
        .collect()
}

/// Open the control channel as the page at `url` does: to the address in its query, from its
/// origin, with the process id in its query and no pid.
async fn open_tab(url: &str) -> Tab {
    let params = query(url);
    let param = |name: &str| params.iter().find(|(n, _)| n == name).unwrap().1.clone();
    let origin = url.split('/').take(3).collect::<Vec<_>>().join("/");
    let mut request = param("control").into_client_request().unwrap();
    let origin = HeaderValue::from_str(&origin).unwrap();
    request.headers_mut().insert("origin", origin);
    let (mut tab, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let hello = GameMessage::Hello(Hello {
        protocol_version: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.into(),
        process_id: Some(param("process")),
        role: "client".into(),
        pid: None,
        name: "Pong".into(),
    });
    let text = serde_json::to_string(&hello).unwrap();
    tab.send(Message::text(text)).await.unwrap();
    tab
}

/// The next message to the tab, or `None` once its channel has closed.
async fn next(tab: &mut Tab) -> Option<HostMessage> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), tab.next())
            .await
            .expect("a message or the channel closing within 10 s");
        match message {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
            Some(Ok(_)) => {}
        }
    }
}

/// Files a `content` message carries, decoded: path and bytes, or `None` for a gone file.
fn decoded(message: Option<HostMessage>) -> Vec<(String, Option<String>)> {
    let Some(HostMessage::Content { files }) = message else {
        panic!("expected content, got {message:?}");
    };
    files
        .into_iter()
        .map(|file| {
            let data = file
                .data
                .map(|data| String::from_utf8(BASE64_STANDARD.decode(data).unwrap()).unwrap());
            (file.path, data)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_gets_every_file_then_each_change_before_its_notice() {
    let (dir, _dev, host) = project().await;
    let url = host.serve_page("web-1", "web").unwrap();
    // The role's `--connect` argument in myce.ron, as a query pair. That the address names
    // this host's listeners and this process is shown by the tab connecting with it below.
    let connect = ("connect".to_string(), "127.0.0.1:7813".to_string());
    assert!(query(&url).contains(&connect), "{url}");
    let status = &host.list()["processes"][0];
    assert_eq!(status["state"], "running", "{status}");
    assert_eq!(status["pid"], Value::Null, "{status}");
    assert_eq!(status["connected"], false, "{status}");
    assert_eq!(status["url"], url.as_str(), "{status}");
    assert!(
        status.get("data_dir").is_none(),
        "a browser page has no local data_dir: {status}"
    );

    let unopened = host.forward("web-1", "describe_game", json!({})).await;
    let unopened = unopened.unwrap_err();
    assert!(
        unopened.contains("no page open") && unopened.contains(&url),
        "{unopened}"
    );

    let mut tab = open_tab(&url).await;
    assert_eq!(next(&mut tab).await, Some(HostMessage::Welcome));
    let mut files = decoded(next(&mut tab).await);
    files.sort();
    let file = |path: &str| {
        let text = std::fs::read_to_string(dir.path().join(path)).unwrap();
        (path.to_string(), Some(text))
    };
    assert_eq!(
        files,
        [
            file("game/ball.test.nybl"),
            file("game/ball/ball.behaviour.nybl"),
            file("game/game.ron"),
            file("game/gone.ron"),
        ]
    );
    assert_eq!(host.list()["processes"][0]["connected"], true);

    // A tool reaches the tab and its answer comes back.
    let call = tokio::spawn({
        let host = host.clone();
        async move { host.forward("web-1", "describe_game", json!({})).await }
    });
    let Some(HostMessage::Request { id, tool, .. }) = next(&mut tab).await else {
        panic!("expected a request");
    };
    assert_eq!(tool, "describe_game");
    let content = vec![Content::Text {
        text: "pong".into(),
    }];
    let response = GameMessage::Response {
        id,
        outcome: ToolOutcome::Ok {
            content: content.clone(),
        },
    };
    let text = serde_json::to_string(&response).unwrap();
    tab.send(Message::text(text)).await.unwrap();
    assert_eq!(call.await.unwrap(), Ok(ToolOutcome::Ok { content }));

    // Every notice, whether the watcher or this sync sends it, follows the files it names.
    std::fs::write(dir.path().join("game/game.ron"), "(title: \"Pong 2\")").unwrap();
    std::fs::remove_file(dir.path().join("game/gone.ron")).unwrap();
    host.sync_files();
    let mut noticed = Vec::new();
    while noticed.len() < 2 {
        let content = decoded(next(&mut tab).await);
        let Some(HostMessage::FilesChanged { paths }) = next(&mut tab).await else {
            panic!("expected files_changed after {content:?}");
        };
        let named: Vec<&String> = content.iter().map(|(path, _)| path).collect();
        assert_eq!(named, paths.iter().collect::<Vec<_>>());
        noticed.extend(content);
    }
    noticed.sort();
    assert_eq!(
        noticed,
        [
            (
                "game/game.ron".to_string(),
                Some("(title: \"Pong 2\")".into())
            ),
            ("game/gone.ron".to_string(), None),
        ]
    );
}

/// A native process that cannot read a changed file keeps the version it has. A page must
/// too, so the file is not sent to it as gone.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_host_cannot_read_is_not_sent_as_gone() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, _dev, host) = project().await;
    let url = host.serve_page("web-1", "web").unwrap();
    let mut tab = open_tab(&url).await;
    assert_eq!(next(&mut tab).await, Some(HostMessage::Welcome));
    decoded(next(&mut tab).await);

    let path = dir.path().join("game/game.ron");
    std::fs::write(&path, "(title: \"Pong 2\")").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&path).is_ok() {
        // Root reads every file: there is nothing unreadable to send.
        return;
    }
    host.sync_files();
    loop {
        let content = decoded(next(&mut tab).await);
        assert_eq!(content, [], "an unreadable file is left out");
        let Some(HostMessage::FilesChanged { paths }) = next(&mut tab).await else {
            panic!("expected files_changed");
        };
        if paths.iter().any(|path| path == "game/game.ron") {
            break;
        }
    }
    let log = host.read_logs("web-1", 10, true);
    assert!(log.contains("cannot read game/game.ron"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_tab_replaces_the_old_and_stop_closes_it() {
    let (_dir, _dev, host) = project().await;
    let url = host.serve_page("web-1", "web").unwrap();

    let mut first = open_tab(&url).await;
    assert_eq!(next(&mut first).await, Some(HostMessage::Welcome));
    decoded(next(&mut first).await);
    let mut second = open_tab(&url).await;
    assert_eq!(next(&mut second).await, Some(HostMessage::Welcome));
    decoded(next(&mut second).await);
    assert_eq!(
        next(&mut first).await,
        None,
        "the replaced tab's channel closes"
    );

    // Restarting a page tells its tab to load itself again.
    assert!(host.reload_page("web-1").is_some());
    assert_eq!(next(&mut second).await, Some(HostMessage::Restart));

    let stopped = host.stop("web-1").await.unwrap();
    assert_eq!(stopped["state"], "exited", "{stopped}");
    assert_eq!(stopped["exit"], "stopped", "{stopped}");
    assert_eq!(
        next(&mut second).await,
        None,
        "the stopped tab's channel closes"
    );
    let mut late = open_tab(&url).await;
    let refused = next(&mut late).await;
    assert!(
        matches!(refused, Some(HostMessage::Refused { .. })),
        "{refused:?}"
    );
    let gone = host.forward("web-1", "describe_game", json!({})).await;
    assert!(gone.unwrap_err().contains("gone"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_control_channel_takes_pages_only_from_the_dev_host() {
    let (_dir, dev, _host) = project().await;
    let handshake = |origin: Option<String>| {
        let mut request = format!("ws://{}", dev.control_addr)
            .into_client_request()
            .unwrap();
        if let Some(origin) = origin {
            let origin = HeaderValue::from_str(&origin).unwrap();
            request.headers_mut().insert("origin", origin);
        }
        async move { tokio_tungstenite::connect_async(request).await.map(|_| ()) }
    };

    match handshake(Some("http://example.com".into())).await {
        Err(WsError::Http(response)) => assert_eq!(response.status(), 403),
        other => panic!("another site's page was not refused: {other:?}"),
    }
    let own = format!("http://{}", dev.web_addr);
    assert!(handshake(Some(own)).await.is_ok());
    assert!(
        handshake(None).await.is_ok(),
        "a native process sends no origin"
    );
}

/// `GET path` from the web listener: status, headers (lowercase) and body.
async fn get(addr: SocketAddr, path: &str) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(response[..end].to_vec()).unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.to_lowercase(), response[end + 4..].to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_web_listener_serves_a_build_and_nothing_else() {
    let (dir, dev, host) = project().await;
    let build = dir.path().join("build/web");
    for (path, text) in [
        ("index.html", "<title>Pong</title>"),
        ("game.js", "export default 1"),
        ("game_bg.wasm", "\0asm"),
        ("snippets/crate-1/inline0.js", "export const x = 1"),
        ("notes.txt", "not served"),
        ("../secret.js", "not served"),
    ] {
        let path = build.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let addr = dev.web_addr;
    assert_eq!(get(addr, "/web/").await.0, 404, "nothing before a build");
    host.set_page_dir("web", build);

    for (path, body, content_type) in [
        ("/web/", "<title>Pong</title>", "text/html"),
        ("/web/?process=web-1", "<title>Pong</title>", "text/html"),
        ("/web/game.js", "export default 1", "text/javascript"),
        ("/web/game_bg.wasm", "\0asm", "application/wasm"),
        (
            "/web/snippets/crate-1/inline0.js",
            "export const x = 1",
            "text/javascript",
        ),
    ] {
        let (status, head, served) = get(addr, path).await;
        assert_eq!(status, 200, "{path}: {head}");
        assert_eq!(served, body.as_bytes(), "{path}");
        assert!(
            head.contains(&format!("content-type: {content_type}")),
            "{path}: {head}"
        );
        assert!(head.contains("cache-control: no-store"), "{path}: {head}");
    }
    for path in [
        "/web/notes.txt",
        "/web/../secret.js",
        "/web/%2e%2e/secret.js",
        "/web/..%2fsecret.js",
        "/web/..%5csecret.js",
        "/web",
        "/other/",
        "/",
    ] {
        assert_eq!(get(addr, path).await.0, 404, "{path}");
    }
}

#[test]
fn validate_process_name_enforces_safe_identifier_rules() {
    use crate::host::validate_process_name;

    for valid in [
        "a",
        "slot-a",
        "window_1",
        "Player2-Main_Slot",
        &"x".repeat(64),
    ] {
        assert!(validate_process_name(valid).is_ok(), "{valid}");
    }
    for invalid in [
        "",
        "../escape",
        "..",
        ".hidden",
        "a/b",
        "a\\b",
        "has space",
        "slot.1",
        &"x".repeat(65),
    ] {
        assert!(validate_process_name(invalid).is_err(), "{invalid}");
    }
}
