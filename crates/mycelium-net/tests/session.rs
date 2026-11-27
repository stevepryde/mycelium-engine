//! A server session and client sessions over in-memory transports, with
//! the arena fixture game (NET-4, NET-5, NET-8, NET-10, NET-11; D-38 to
//! D-40).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use mycelium_core::wire::{ActionInput, ClientMessage, PROTOCOL_VERSION, ServerMessage};
use mycelium_core::{
    ContentSource, DiskSource, EntityId, MemorySource, PlayerId, Role, Value, World, content_hash,
};
use mycelium_net::{
    ClientSession, ClientStatus, Connection, RELIABLE, ServerSession, SessionEvent,
};
use sgl_net::{
    ClientEvent, ClientIo, ConnectionId, Delivery, Lane, MemoryClientIo, MemoryServerIo,
    ReliableCapacity, ReliableConfig, SendError, ServerEvent, ServerIo, ServerIoMux,
    memory_duplex_with,
};

/// Milliseconds between two turns: a 60 Hz loop.
const TURN_MS: u64 = 16;
const AVATAR: &str = "avatar/avatar.component.ron";

/// The arena fixture, in memory so a test can edit it.
fn arena() -> MemorySource {
    let root = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../mycelium-core/tests/fixtures/arena"
    );
    let disk = DiskSource::new(root);
    let mut source = MemorySource::new();
    for path in disk.list().unwrap() {
        source = source.with(&path, disk.read(&path).unwrap());
    }
    source
}

/// The arena with `avatar` given one field more: a change to the shape of
/// replicated state.
fn reshaped(content: &MemorySource) -> MemorySource {
    content.clone().with(
        AVATAR,
        r#"(replicated: true, fields: (player: (type: Int), shots: (type: Int), colour: (type: Str, default: "red")))"#,
    )
}

fn world(role: Role, content: &MemorySource) -> World {
    let mut world = World::with_role(7, role);
    world.load_project(content);
    assert_eq!(world.drain_diagnostics(), [], "the content should load");
    world
}

fn hash(content: &MemorySource) -> [u8; 32] {
    content_hash(content).unwrap()
}

/// What a world holds of replicated state: the tick, root and scene, and
/// every entity with its parent, children, behaviours and replicated
/// component values, written out so that floats are compared to the bit.
type Replicated = (u64, EntityId, Option<EntityId>, Option<String>, Vec<String>);

fn replicated(world: &World) -> Replicated {
    let defs = world.definitions();
    let entities = world.entities().map(|id| {
        let mut info = world.entity_info(id).unwrap();
        info.prefab = None;
        info.components
            .retain(|name, _| defs.components[name].replicated);
        format!("{info:?}")
    });
    (
        world.tick(),
        world.root(),
        world.scene(),
        world.scene_name().map(str::to_string),
        entities.collect(),
    )
}

fn avatar_x(world: &World, player: PlayerId) -> f32 {
    let avatar = world
        .entities_with(&["avatar"])
        .find(|id| world.field(*id, "avatar", "player") == Some(&Value::Int(player.0.into())))
        .unwrap_or_else(|| panic!("player {player} has no avatar"));
    world.transform(avatar).unwrap().position.x
}

/// The server ends of the duplexes clients opened, not yet polled.
type Arriving = Rc<RefCell<Vec<MemoryServerIo>>>;

/// A server's end of every memory duplex its clients opened, as one
/// `ServerIo`.
struct Hub {
    mux: ServerIoMux,
    arriving: Arriving,
}

impl ServerIo for Hub {
    fn poll(&mut self, now_ms: u64) -> Vec<ServerEvent> {
        for io in self.arriving.borrow_mut().drain(..) {
            self.mux.push(io);
        }
        self.mux.poll(now_ms)
    }

    fn send(
        &mut self,
        conn: ConnectionId,
        delivery: Delivery,
        payload: &[u8],
    ) -> Result<(), SendError> {
        self.mux.send(conn, delivery, payload)
    }

    fn capacity(&self, conn: ConnectionId, lane: Lane) -> ReliableCapacity {
        self.mux.capacity(conn, lane)
    }

    fn flush(&mut self, now_ms: u64) {
        self.mux.flush(now_ms);
    }

    fn disconnect(&mut self, conn: ConnectionId, now_ms: u64) {
        self.mux.disconnect(conn, now_ms);
    }

    fn stop_admission(&mut self) {
        self.mux.stop_admission();
    }
}

/// Where clients connect: the server that is up, if one is.
#[derive(Clone)]
struct Net {
    up: Rc<RefCell<Option<Arriving>>>,
    lanes: ReliableConfig,
}

impl Net {
    fn new(lanes: ReliableConfig) -> Self {
        Self {
            up: Rc::default(),
            lanes,
        }
    }

    fn start(&self) -> Hub {
        let arriving = Rc::default();
        *self.up.borrow_mut() = Some(Rc::clone(&arriving));
        Hub {
            mux: ServerIoMux::new(),
            arriving,
        }
    }

    fn stop(&self) {
        *self.up.borrow_mut() = None;
    }

    fn open(&self) -> Result<MemoryClientIo, String> {
        let up = self.up.borrow().clone().ok_or("no server is up")?;
        let (client, server) = memory_duplex_with(&self.lanes).unwrap();
        up.borrow_mut().push(server);
        Ok(client)
    }

    fn connector(&self) -> impl FnMut(u64) -> Result<Connection, String> + 'static {
        let net = self.clone();
        move |_| net.open().map(|io| Box::new(io) as Connection)
    }
}

struct Client {
    world: World,
    session: ClientSession,
    /// The input actions held, as the engine would read them.
    held: BTreeMap<&'static str, bool>,
    /// A client that is not polled falls behind.
    paused: bool,
}

impl Client {
    fn player(&self) -> Option<PlayerId> {
        match self.session.status() {
            ClientStatus::Joined { player } => Some(*player),
            _ => None,
        }
    }
}

/// A server world with its session, its clients with theirs, and a clock.
struct Game {
    net: Net,
    content: MemorySource,
    server: World,
    session: ServerSession,
    clients: Vec<Client>,
    events: Vec<SessionEvent>,
    now_ms: u64,
}

impl Game {
    fn new(lanes: ReliableConfig) -> Self {
        let content = arena();
        let net = Net::new(lanes);
        let session = ServerSession::new(Box::new(net.start()), hash(&content));
        Self {
            net,
            server: world(Role::Server, &content),
            content,
            session,
            clients: Vec::new(),
            events: Vec::new(),
            now_ms: 0,
        }
    }

    fn connect(&mut self, content: &MemorySource) -> usize {
        self.clients.push(Client {
            world: world(Role::Client, content),
            session: ClientSession::with_connector(self.net.connector(), hash(content)),
            held: ["left", "right", "fire", "next"]
                .into_iter()
                .map(|action| (action, false))
                .collect(),
            paused: false,
        });
        self.clients.len() - 1
    }

    /// One loop iteration of the server and then of every client.
    fn turn(&mut self) {
        self.now_ms += TURN_MS;
        let now_ms = self.now_ms;
        let events = self.session.receive(&mut self.server, now_ms);
        self.events.extend(events);
        self.server.step();
        let events = self.session.send(&mut self.server, now_ms);
        self.events.extend(events);
        for client in self.clients.iter_mut().filter(|client| !client.paused) {
            client.session.receive(&mut client.world, now_ms);
            let actions = client
                .held
                .iter()
                .map(|(action, held)| (*action, *held, f64::from(u8::from(*held))));
            client.session.input(actions, now_ms);
            client.world.step();
        }
    }

    fn turns(&mut self, count: usize) {
        for _ in 0..count {
            self.turn();
        }
    }

    /// Turns until `done`, failing after `most`.
    fn until(&mut self, most: usize, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..most {
            if done(self) {
                return;
            }
            self.turn();
        }
        assert!(done(self), "{what} within {most} turns");
    }

    fn converged(&self, client: usize) -> bool {
        replicated(&self.clients[client].world) == replicated(&self.server)
    }

    fn joins(&self) -> usize {
        let joins = self.events.iter();
        joins
            .filter(|event| matches!(event, SessionEvent::Joined { .. }))
            .count()
    }
}

/// NET-5, NET-10, D-39: two clients join one server; one client's input
/// moves its avatar on the server, and both clients hold the server's
/// replicated state after every turn.
#[test]
fn two_clients_follow_one_server_and_one_steers() {
    let mut game = Game::new(RELIABLE);
    let content = game.content.clone();
    let (a, b) = (game.connect(&content), game.connect(&content));
    game.until(10, "both clients to join", |game| {
        game.clients.iter().all(|client| client.player().is_some())
    });
    let (first, second) = (
        game.clients[a].player().unwrap(),
        game.clients[b].player().unwrap(),
    );
    assert_eq!((first.0.min(second.0), first.0.max(second.0)), (1, 2));
    assert_eq!(game.session.players(), 2);
    assert_eq!(game.server.players().count(), 2);

    let start = (
        avatar_x(&game.server, first),
        avatar_x(&game.server, second),
    );
    for turn in 0..120 {
        game.clients[a]
            .held
            .insert("right", (10..40).contains(&turn));
        game.turn();
        assert!(game.converged(a), "client a at turn {turn}");
        assert!(game.converged(b), "client b at turn {turn}");
    }
    // Held for 30 server steps at 120 units a second.
    let moved = avatar_x(&game.server, first) - start.0;
    assert!((moved - 60.0).abs() < 1e-3, "{moved}");
    assert_eq!(avatar_x(&game.server, second), start.1);
    assert_eq!(game.joins(), 2, "{:?}", game.events);
}

/// NET-8, D-40: a client of other content is refused with the server's
/// reason in its status, joins nothing, and tries again.
#[test]
fn a_client_of_other_content_is_refused_with_the_reason_and_tries_again() {
    let mut game = Game::new(RELIABLE);
    let other = reshaped(&game.content);
    let client = game.connect(&other);
    game.turns(5);
    let ClientStatus::NotConnected { reason } = game.clients[client].session.status() else {
        panic!("{:?}", game.clients[client].session.status());
    };
    assert!(reason.contains("files differ"), "{reason}");
    assert_eq!(game.server.players().count(), 0);
    assert_eq!(game.session.players(), 0);

    // About 2 s later it asks again, and is refused again.
    game.turns(140);
    let refused = game.events.iter();
    let refused = refused.filter(|event| matches!(event, SessionEvent::Refused { .. }));
    assert_eq!(refused.count(), 2, "{:?}", game.events);
    assert_eq!(game.server.players().count(), 0);
}

/// Drive a raw client's transport for a turn of the server: what it was
/// sent, and whether it was disconnected.
fn raw_turn(
    game: &mut Game,
    io: &mut MemoryClientIo,
    send: Option<Vec<u8>>,
) -> (Vec<ServerMessage>, bool) {
    if let Some(bytes) = send {
        io.send(Delivery::RELIABLE_ORDERED, &bytes).unwrap();
    }
    io.flush(game.now_ms);
    game.turn();
    let mut messages = Vec::new();
    let mut ended = false;
    for event in io.poll(game.now_ms) {
        match event {
            ClientEvent::Message { payload, .. } => {
                messages.push(ServerMessage::decode(&payload).unwrap());
            }
            ClientEvent::Disconnected { .. } => ended = true,
            _ => {}
        }
    }
    (messages, ended)
}

/// NET-8, D-40: a hello of another protocol version is answered with a
/// reason that says so, and closed; no player joins.
#[test]
fn a_client_of_another_protocol_is_refused_with_the_reason() {
    let mut game = Game::new(RELIABLE);
    let mut io = game.net.open().unwrap();
    let hello = ClientMessage::Hello {
        protocol: PROTOCOL_VERSION + 1,
        content: hash(&game.content),
    };
    let (messages, ended) = raw_turn(&mut game, &mut io, Some(hello.encode()));
    let [ServerMessage::Refused { reason }] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    assert!(reason.contains("engine"), "{reason}");
    assert!(ended);
    assert_eq!(game.server.players().count(), 0);
}

/// NET-4: a client that sends anything but a hello and then its input is
/// disconnected, and the world is as it would be had it never connected,
/// or, if it had joined, had it simply left.
#[test]
fn a_hostile_client_is_disconnected_with_the_world_unchanged() {
    let snapshot = || {
        let game = Game::new(RELIABLE);
        ServerMessage::Snapshot(world(Role::Server, &game.content).replication_snapshot()).encode()
    };
    let input = ClientMessage::Input(vec![ActionInput {
        action: "right".to_string(),
        held: true,
        value: 1.0,
    }]);
    let cases: [(&str, Option<Vec<u8>>); 5] = [
        ("no hello", None),
        ("input before hello", Some(input.encode())),
        (
            "a server's message",
            Some(
                ServerMessage::Welcome {
                    player: PlayerId(1),
                }
                .encode(),
            ),
        ),
        ("a server's snapshot", Some(snapshot())),
        ("garbage", Some(vec![0xff, 0, 1, 2, 3])),
    ];
    for (case, bytes) in cases {
        let mut game = Game::new(RELIABLE);
        game.turn();
        let before = game.server.snapshot();
        let mut io = game.net.open().unwrap();
        let (_, mut ended) = raw_turn(&mut game, &mut io, bytes);
        // A connection that says nothing has a few seconds.
        for _ in 0..400 {
            if ended {
                break;
            }
            ended = raw_turn(&mut game, &mut io, None).1;
        }
        assert!(ended, "{case}: still connected");
        assert!(
            matches!(
                game.events.as_slice(),
                [SessionEvent::Violation { player: None, .. }]
            ),
            "{case}: {:?}",
            game.events
        );
        // The server stepped meanwhile; a twin that stepped as often with
        // no one connecting is what the world must be.
        let mut twin = world(Role::Server, &game.content);
        twin.restore(&before).unwrap();
        while twin.tick() < game.server.tick() {
            twin.step();
        }
        assert_eq!(game.server.snapshot(), twin.snapshot(), "{case}");
    }

    // A second hello from a joined client: it leaves, holding nothing.
    let mut game = Game::new(RELIABLE);
    let mut io = game.net.open().unwrap();
    let hello = ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        content: hash(&game.content),
    };
    let (messages, _) = raw_turn(&mut game, &mut io, Some(hello.encode()));
    let Some(ServerMessage::Welcome { player }) = messages.first().cloned() else {
        panic!("{messages:?}");
    };
    raw_turn(&mut game, &mut io, Some(input.encode()));
    let before = game.server.snapshot();
    let (_, ended) = raw_turn(&mut game, &mut io, Some(hello.encode()));
    assert!(ended);
    // A server's players are its connections: the twin has the one too.
    let mut twin = world(Role::Server, &game.content);
    assert_eq!(twin.join_player(), Ok(player));
    twin.restore(&before).unwrap();
    assert!(twin.leave_player(player));
    twin.step();
    assert_eq!(game.server.snapshot(), twin.snapshot());
    assert_eq!(game.server.players().count(), 0);
}

fn anyone_holds(world: &mut World, action: &str) -> bool {
    let held = world.eval(&format!("action_held(\"{action}\")")).unwrap();
    held.value.as_bool().unwrap()
}

/// NET-10, D-38: a client that goes takes its player with it: what it held
/// is released, and the next client to join takes its number.
#[test]
fn a_leaving_client_releases_what_it_held_and_frees_its_number() {
    let mut game = Game::new(RELIABLE);
    let content = game.content.clone();
    let a = game.connect(&content);
    game.connect(&content);
    game.until(10, "both clients to join", |game| {
        game.clients.iter().all(|client| client.player().is_some())
    });
    let gone = game.clients[a].player().unwrap();
    game.clients[a].held.insert("fire", true);
    game.turns(3);
    assert!(anyone_holds(&mut game.server, "fire"));

    drop(game.clients.remove(a));
    game.turns(2);
    assert!(!anyone_holds(&mut game.server, "fire"));
    assert!(!game.server.players().any(|player| player == gone));
    assert!(
        game.events
            .iter()
            .any(|event| matches!(event, SessionEvent::Left { player, .. } if *player == gone)),
        "{:?}",
        game.events
    );

    let c = game.connect(&content);
    game.until(10, "the third client to join", |game| {
        game.clients[c].player().is_some()
    });
    assert_eq!(game.clients[c].player(), Some(gone));
}

/// D-39: lanes that hold little: 256 bytes, less than a snapshot.
fn narrow() -> ReliableConfig {
    let mut lanes = RELIABLE;
    lanes.lanes[0].outbound_bytes = 256;
    lanes.lanes[0].outbound_messages = 8;
    lanes
}

/// D-39: over a lane narrower than a snapshot, a client joins and follows
/// the server; one that stops reading falls behind, and when it reads
/// again a snapshot brings it back, without reconnecting.
#[test]
fn a_client_that_falls_behind_is_brought_back_by_a_snapshot() {
    let mut game = Game::new(narrow());
    let content = game.content.clone();
    let (a, b) = (game.connect(&content), game.connect(&content));
    game.until(10, "both clients to join", |game| {
        game.clients.iter().all(|client| client.player().is_some())
    });
    assert!(game.server.replication_snapshot().len() > 256);
    game.turns(2);
    assert!(game.converged(a) && game.converged(b));

    // The first client stops reading for 10 s while the second steers.
    game.clients[a].paused = true;
    game.clients[b].held.insert("right", true);
    game.turns(600);
    assert!(game.converged(b));
    game.clients[a].paused = false;
    game.until(30, "the first client to catch up", |game| game.converged(a));
    for _ in 0..60 {
        game.turn();
        assert!(game.converged(a) && game.converged(b));
    }
    assert_eq!(game.joins(), 2, "{:?}", game.events);
}

/// D-39, NET-9: the server and the client reload a change to the shape of
/// replicated state, in either order, and the client holds the server's
/// state again without reconnecting.
#[test]
fn a_reload_on_both_sides_in_either_order_converges_without_reconnecting() {
    for server_first in [true, false] {
        let mut game = Game::new(RELIABLE);
        let content = game.content.clone();
        let client = game.connect(&content);
        game.until(10, "the client to join", |game| game.converged(client));
        let player = game.clients[client].player();

        let edited = reshaped(&content);
        let reload_server = |game: &mut Game| {
            game.server.reload(&edited, &[AVATAR.to_string()]);
            game.session.set_content(hash(&edited));
        };
        let reload_client = |game: &mut Game| {
            let client = &mut game.clients[client];
            client.world.reload(&edited, &[AVATAR.to_string()]);
            client.session.set_content(hash(&edited));
        };
        if server_first {
            reload_server(&mut game);
        } else {
            reload_client(&mut game);
        }
        game.turns(90);
        if server_first {
            reload_client(&mut game);
        } else {
            reload_server(&mut game);
        }
        game.until(90, "the client to converge", |game| game.converged(client));
        game.turns(5);
        assert!(game.converged(client), "server first: {server_first}");
        assert_eq!(game.clients[client].player(), player);
        assert_eq!(game.joins(), 1, "{:?}", game.events);
    }
}

/// D-40: when the server goes and another starts, the client says why it
/// is not connected, joins the new one and holds its state.
#[test]
fn a_client_rejoins_a_new_server() {
    let mut game = Game::new(RELIABLE);
    let content = game.content.clone();
    let client = game.connect(&content);
    game.until(10, "the client to join", |game| game.converged(client));

    game.net.stop();
    let session = ServerSession::new(Box::new(game.net.start()), hash(&content));
    drop(std::mem::replace(&mut game.session, session));
    let mut server = world(Role::Server, &content);
    // The new world is not the old one: it has already run a while.
    for _ in 0..30 {
        server.step();
    }
    game.server = server;
    game.turn();
    let ClientStatus::NotConnected { reason } = game.clients[client].session.status() else {
        panic!("{:?}", game.clients[client].session.status());
    };
    assert!(reason.contains("closed"), "{reason}");

    game.until(200, "the client to rejoin", |game| {
        game.clients[client].player().is_some() && game.converged(client)
    });
    assert_eq!(game.session.players(), 1);
}

/// A raw client that has said hello and been welcomed.
fn joined(game: &mut Game) -> (MemoryClientIo, PlayerId) {
    let mut io = game.net.open().unwrap();
    let hello = ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        content: hash(&game.content),
    };
    let (messages, _) = raw_turn(game, &mut io, Some(hello.encode()));
    let Some(ServerMessage::Welcome { player }) = messages.first().cloned() else {
        panic!("{messages:?}");
    };
    (io, player)
}

/// NET-4: input the server cannot use is skipped: an action it does not
/// declare, a value no input device gives, and bytes that are no action's
/// name at all. The world is unchanged and the connection kept. What is
/// reported of it is short, however much was sent, and is not repeated.
#[test]
fn input_the_server_cannot_use_is_skipped_and_reported_briefly() {
    let mut game = Game::new(RELIABLE);
    let (mut io, player) = joined(&mut game);
    let input = |action: &str, value: f64| ActionInput {
        action: action.to_string(),
        held: true,
        value,
    };
    let long = "a".repeat(100_000);
    let longer = "b".repeat(200_000);
    let skipped = |game: &Game| -> Vec<String> {
        let events = game.events.iter().filter_map(|event| match event {
            SessionEvent::InputSkipped { reason, .. } => Some(reason.clone()),
            _ => None,
        });
        events.collect()
    };
    let batches = [
        vec![input("fly", 1.0), input("right", 50.0), input(&long, 1.0)],
        vec![input(&longer, 1.0), input("Fire\n", 1.0), input("fly", 1.0)],
        vec![input("right", 1e300), input(&long, 1.0)],
    ];
    for batch in batches {
        let before = game.server.snapshot();
        let (_, ended) = raw_turn(
            &mut game,
            &mut io,
            Some(ClientMessage::Input(batch).encode()),
        );
        assert!(!ended, "the connection is kept");
        let mut twin = world(Role::Server, &game.content);
        assert_eq!(twin.join_player(), Ok(player));
        twin.restore(&before).unwrap();
        twin.step();
        assert_eq!(game.server.snapshot(), twin.snapshot(), "nothing was set");
    }
    // One report each for `fly`, for `right` and for what is not a name.
    let reasons = skipped(&game);
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons[0].contains("fly"), "{reasons:?}");
    assert!(
        reasons[1].contains("right") && reasons[1].contains("0 to 1"),
        "{reasons:?}"
    );
    for reason in &reasons {
        assert!(reason.len() < 500, "{} bytes of reason", reason.len());
    }
    // Input it can use still moves the player's avatar.
    let start = avatar_x(&game.server, player);
    let right = ClientMessage::Input(vec![input("right", 1.0)]).encode();
    raw_turn(&mut game, &mut io, Some(right));
    game.turns(5);
    assert!(avatar_x(&game.server, player) > start);
}

/// D-40: a client shows the server's reason for refusing it. A server may
/// send any length of one; the client keeps the start of it, which is all
/// a person reads, and tries again as ever.
#[test]
fn a_refusal_of_any_length_is_kept_short() {
    let (client_io, mut server_io) = memory_duplex_with(&RELIABLE).unwrap();
    let mut client_io = Some(client_io);
    let content = arena();
    let mut session = ClientSession::with_connector(
        move |_| {
            let io = client_io.take().ok_or("no server is up")?;
            Ok(Box::new(io) as Connection)
        },
        hash(&content),
    );
    let mut world = world(Role::Client, &content);
    let reason = "Go away. ".repeat(100_000);
    let refused = ServerMessage::Refused {
        reason: reason.clone(),
    };
    for turn in 1..=10 {
        let now_ms = turn * TURN_MS;
        session.receive(&mut world, now_ms);
        for event in server_io.poll(now_ms) {
            if let ServerEvent::Message { conn, .. } = event {
                server_io
                    .send(conn, Delivery::RELIABLE_ORDERED, &refused.encode())
                    .unwrap();
            }
        }
        server_io.flush(now_ms);
    }
    let ClientStatus::NotConnected { reason: kept } = session.status() else {
        panic!("{:?}", session.status());
    };
    assert!(kept.starts_with("Go away. Go away. "), "{kept}");
    assert!(
        kept.chars().count() < 1000,
        "{} characters",
        kept.chars().count()
    );
}

/// D-39: deltas that build up behind a snapshot the client is slow to take
/// are sent once it has taken it. They are not counted as falling behind
/// and replaced by another snapshot, which would be as slow, and so on
/// without end.
#[test]
fn what_builds_up_behind_a_slow_snapshot_is_sent_not_replaced() {
    let mut game = Game::new(narrow());
    let (mut io, _) = joined(&mut game);
    for _ in 0..5 {
        raw_turn(&mut game, &mut io, None);
    }
    // It asks for a snapshot, and then reads nothing for six seconds: the
    // snapshot sits in the lane and every delta since waits behind it.
    let request = ClientMessage::RequestSnapshot.encode();
    io.send(Delivery::RELIABLE_ORDERED, &request).unwrap();
    io.flush(game.now_ms);
    let waited = 360;
    game.turns(waited);

    let (mut snapshots, mut deltas) = (0, 0);
    for _ in 0..200 {
        let (messages, ended) = raw_turn(&mut game, &mut io, None);
        assert!(!ended);
        for message in messages {
            match message {
                ServerMessage::Snapshot(_) => snapshots += 1,
                ServerMessage::Delta(_) => deltas += 1,
                other => panic!("{other:?}"),
            }
        }
    }
    assert_eq!(snapshots, 1, "the one it asked for");
    // Every step since that snapshot, and each of the 200 since it read on.
    assert_eq!(deltas, waited - 1 + 200);
    assert_eq!(game.joins(), 1, "{:?}", game.events);
}

#[test]
fn oversized_input_message_disconnects_peer_with_violation() {
    use mycelium_core::wire::MAX_INPUT_ACTIONS;

    let mut game = Game::new(RELIABLE);
    let (mut io, player) = joined(&mut game);
    let before = game.server.snapshot();
    let actions = (0..=MAX_INPUT_ACTIONS)
        .map(|i| ActionInput {
            action: format!("a{i}"),
            held: true,
            value: 1.0,
        })
        .collect();
    let (_, ended) = raw_turn(
        &mut game,
        &mut io,
        Some(ClientMessage::Input(actions).encode()),
    );
    assert!(ended, "oversized input peer must be disconnected");
    assert_eq!(game.session.players(), 0);
    assert_eq!(game.server.players().count(), 0);
    assert!(
        game.events.iter().any(|event| matches!(
            event,
            SessionEvent::Violation {
                player: Some(p),
                reason,
                ..
            } if *p == player && reason.contains(&MAX_INPUT_ACTIONS.to_string())
        )),
        "{:?}",
        game.events
    );
    let mut twin = world(Role::Server, &game.content);
    assert_eq!(twin.join_player(), Ok(player));
    twin.restore(&before).unwrap();
    assert!(twin.leave_player(player));
    twin.step();
    assert_eq!(game.server.snapshot(), twin.snapshot());
}

#[test]
fn client_chunks_queued_input_by_max_input_actions() {
    use mycelium_core::wire::MAX_INPUT_ACTIONS;

    let (client_io, mut server_io) = memory_duplex_with(&RELIABLE).unwrap();
    let mut client_io = Some(client_io);
    let content = arena();
    let mut session = ClientSession::with_connector(
        move |_| {
            let io = client_io.take().ok_or("no server is up")?;
            Ok(Box::new(io) as Connection)
        },
        hash(&content),
    );
    let mut world = world(Role::Client, &content);
    let mut now_ms = 0u64;

    // Complete handshake so the client is joined.
    for _ in 0..10 {
        now_ms += TURN_MS;
        session.receive(&mut world, now_ms);
        for event in server_io.poll(now_ms) {
            if let ServerEvent::Message { conn, .. } = event {
                let welcome = ServerMessage::Welcome {
                    player: PlayerId(1),
                };
                server_io
                    .send(conn, Delivery::RELIABLE_ORDERED, &welcome.encode())
                    .unwrap();
            }
        }
        server_io.flush(now_ms);
        if matches!(session.status(), ClientStatus::Joined { .. }) {
            break;
        }
    }
    assert!(matches!(session.status(), ClientStatus::Joined { .. }));

    // Supply 600 distinct action changes in one input() call (> 2 * MAX_INPUT_ACTIONS).
    let names: Vec<String> = (0..600).map(|i| format!("act_{i}")).collect();
    session.input(names.iter().map(|n| (n.as_str(), true, 1.0)), now_ms);

    let mut received_chunks = Vec::new();
    for _ in 0..10 {
        now_ms += TURN_MS;
        session.receive(&mut world, now_ms);
        for event in server_io.poll(now_ms) {
            if let ServerEvent::Message { payload, .. } = event {
                let decoded = ClientMessage::decode(&payload)
                    .expect("chunked input must decode within MAX_INPUT_ACTIONS");
                let ClientMessage::Input(actions) = decoded else {
                    panic!("expected input, got {decoded:?}");
                };
                assert!(actions.len() <= MAX_INPUT_ACTIONS);
                received_chunks.push(actions.len());
            }
        }
        server_io.flush(now_ms);
    }

    assert_eq!(received_chunks, vec![MAX_INPUT_ACTIONS, MAX_INPUT_ACTIONS, 600 - 2 * MAX_INPUT_ACTIONS]);
}
