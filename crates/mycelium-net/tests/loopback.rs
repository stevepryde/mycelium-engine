//! A UDP client and a WebSocket client on one listener, over real loopback
//! sockets.

use std::collections::{BTreeMap, VecDeque};
use std::thread;
use std::time::{Duration, Instant};

use mycelium_net::{Connection, Listener, MAX_MESSAGE_BYTES, connect, listen};
use sgl_net::{ClientEvent, ConnectionId, Delivery, SendError, ServerEvent, ServerIo};

/// Above `sgl-net`'s default 64 KiB cap, up to the session's own.
const LARGE: usize = MAX_MESSAGE_BYTES;

fn large(seed: u8) -> Vec<u8> {
    (0..LARGE).map(|index| (index % 251) as u8 ^ seed).collect()
}

struct Peer {
    name: &'static str,
    io: Connection,
    connected: bool,
    received: Vec<Vec<u8>>,
    /// Messages to send in order, kept while the lane is full.
    outbox: VecDeque<Vec<u8>>,
}

struct Session {
    start: Instant,
    server: Listener,
    clients: [Peer; 2],
    /// Server connection id by the name its client sent first.
    conns: BTreeMap<&'static str, ConnectionId>,
    connected: Vec<ConnectionId>,
    received: BTreeMap<ConnectionId, Vec<Vec<u8>>>,
    outbox: BTreeMap<ConnectionId, VecDeque<Vec<u8>>>,
}

/// Sends `outbox` in order until the lane refuses one for now.
fn send_queued(
    outbox: &mut VecDeque<Vec<u8>>,
    mut send: impl FnMut(&[u8]) -> Result<(), SendError>,
) {
    while let Some(message) = outbox.front() {
        match send(message) {
            Ok(()) => drop(outbox.pop_front()),
            Err(SendError::WouldBlock) => break,
            Err(error) => panic!("send failed: {error}"),
        }
    }
}

impl Session {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).expect("test time fits")
    }

    /// One loop iteration on every end: poll, then flush.
    fn turn(&mut self) {
        let now_ms = self.now_ms();
        for event in self.server.poll(now_ms) {
            match event {
                ServerEvent::Connected { conn } => self.connected.push(conn),
                ServerEvent::Message { conn, payload, .. } => {
                    self.received.entry(conn).or_default().push(payload);
                }
                ServerEvent::Disconnected { conn, reason } => {
                    panic!("server lost {conn:?}: {reason:?}")
                }
            }
        }
        for (&conn, outbox) in &mut self.outbox {
            send_queued(outbox, |message| {
                self.server.send(conn, Delivery::RELIABLE_ORDERED, message)
            });
        }
        for client in &mut self.clients {
            send_queued(&mut client.outbox, |message| {
                client.io.send(Delivery::RELIABLE_ORDERED, message)
            });
            for event in client.io.poll(now_ms) {
                match event {
                    ClientEvent::Connected => client.connected = true,
                    ClientEvent::Message { payload, .. } => client.received.push(payload),
                    other => panic!("{} client: {other:?}", client.name),
                }
            }
            client.io.flush(now_ms);
        }
        self.server.flush(now_ms);
        thread::sleep(Duration::from_millis(1));
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.turn();
        }
    }
}

#[test]
fn udp_and_websocket_clients_share_one_listener() {
    let server = listen(0).expect("listen on a free port");
    let port = server.port();
    let start = Instant::now();
    let udp = connect(&format!("127.0.0.1:{port}"), 0).expect("UDP connect");
    let websocket = connect(&format!("ws://127.0.0.1:{port}"), 0).expect("WebSocket connect");
    let peer = |name, io| Peer {
        name,
        io,
        connected: false,
        received: Vec::new(),
        outbox: VecDeque::new(),
    };
    let mut session = Session {
        start,
        server,
        clients: [peer("udp", udp), peer("ws", websocket)],
        conns: BTreeMap::new(),
        connected: Vec::new(),
        received: BTreeMap::new(),
        outbox: BTreeMap::new(),
    };

    session.until("both clients to connect", |session| {
        session.clients.iter().all(|client| client.connected) && session.connected.len() == 2
    });
    assert_ne!(session.connected[0], session.connected[1]);

    // Each client names itself, so the server learns which connection is
    // which transport.
    for client in &mut session.clients {
        client.outbox.push_back(client.name.as_bytes().to_vec());
    }
    session.until("each client's name", |session| {
        session
            .received
            .values()
            .filter(|got| !got.is_empty())
            .count()
            == 2
    });
    for (&conn, messages) in &session.received {
        let name = if messages[0] == b"udp" { "udp" } else { "ws" };
        assert_eq!(messages[0], name.as_bytes());
        session.conns.insert(name, conn);
    }
    assert_eq!(session.conns.len(), 2, "one connection per client");

    // A small message and then a large one each way on each connection.
    for (seed, client) in (0u8..).zip(&mut session.clients) {
        let reply = format!("hello {}", client.name).into_bytes();
        let conn = session.conns[client.name];
        session.outbox.insert(conn, [reply, large(seed)].into());
        client.outbox.push_back(large(seed + 100));
    }
    session.until("the large messages", |session| {
        session
            .clients
            .iter()
            .all(|client| client.received.len() == 2)
            && session.received.values().all(|got| got.len() == 2)
    });
    for (seed, client) in (0u8..).zip(&session.clients) {
        assert_eq!(
            client.received[0],
            format!("hello {}", client.name).into_bytes()
        );
        assert!(client.received[1] == large(seed), "{} client", client.name);
        let from_client = &session.received[&session.conns[client.name]][1];
        assert!(*from_client == large(seed + 100), "{} server", client.name);
    }
}

/// A browser tab in the background runs about once a second and cannot slow
/// its sender: a lane must hold what a server sends meanwhile, or the client
/// is disconnected. The native WebSocket client stops reading at the same
/// bound, so what one late poll returns is what a lane holds.
#[test]
fn a_client_polled_late_holds_two_seconds_of_deltas_at_the_highest_tick_rate() {
    // `tick_rate` goes up to 1000 steps a second, each with one delta.
    const DELTAS: usize = 2_000;
    let mut server = listen(0).expect("listen on a free port");
    let start = Instant::now();
    let now_ms = move || u64::try_from(start.elapsed().as_millis()).expect("test time fits");
    let address = format!("ws://127.0.0.1:{}", server.port());
    let mut client = connect(&address, 0).expect("WebSocket connect");

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut conn = None;
    let mut connected = false;
    while conn.is_none() || !connected {
        assert!(Instant::now() < deadline, "timed out connecting");
        for event in server.poll(now_ms()) {
            if let ServerEvent::Connected { conn: id } = event {
                conn = Some(id);
            }
        }
        connected |= client.poll(now_ms()).contains(&ClientEvent::Connected);
        client.flush(now_ms());
        server.flush(now_ms());
        thread::sleep(Duration::from_millis(1));
    }
    let conn = conn.expect("connected");

    // The server sends on; the client is not polled.
    let delta = [7u8; 64];
    let mut sent = 0;
    let mut settle = None;
    loop {
        assert!(Instant::now() < deadline, "timed out after {sent} deltas");
        while sent < DELTAS {
            match server.send(conn, Delivery::RELIABLE_ORDERED, &delta) {
                Ok(()) => sent += 1,
                Err(SendError::WouldBlock) => break,
                Err(error) => panic!("send failed: {error}"),
            }
        }
        for event in server.poll(now_ms()) {
            assert!(
                !matches!(event, ServerEvent::Disconnected { .. }),
                "{event:?}"
            );
        }
        server.flush(now_ms());
        thread::sleep(Duration::from_millis(1));
        // Once all are sent, give them half a second to arrive.
        if sent == DELTAS {
            let since = *settle.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(500) {
                break;
            }
        }
    }

    let held = client
        .poll(now_ms())
        .into_iter()
        .filter(|event| matches!(event, ClientEvent::Message { .. }))
        .count();
    assert_eq!(held, DELTAS, "one late poll returns every delta");
}
