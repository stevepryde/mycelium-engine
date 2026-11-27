//! Replication: a server's replicated state, and the client that holds a
//! copy of it (NET-4, NET-5, NET-11; D-37, D-39).

mod common;

use common::{fixture, int, only, replicated, source, world_in};
use mycelium_core::{
    DiagnosticKind, EntityId, MAX_SOUND_CUES, MemorySource, PlayerId, Role, SoundCue, Target,
    Update, Value, World,
};

/// A server and its clients, with this test standing in for the session:
/// it carries input one way and replicated state the other.
struct Game {
    server: World,
    clients: Vec<(PlayerId, World)>,
}

impl Game {
    fn new(content: &MemorySource) -> Self {
        Self {
            server: world_in(Role::Server, content),
            clients: Vec::new(),
        }
    }

    /// Connect a client: it is given its player and a snapshot.
    fn join(&mut self, content: &MemorySource) -> usize {
        let player = self.server.join_player().unwrap();
        let mut client = world_in(Role::Client, content);
        client.begin_session(player).unwrap();
        client
            .apply_snapshot(&self.server.replication_snapshot())
            .unwrap();
        self.clients.push((player, client));
        self.clients.len() - 1
    }

    /// A client's player sets an action: locally, and on the server.
    fn input(&mut self, client: usize, action: &str, held: bool) {
        let value = f64::from(u8::from(held));
        let (player, world) = &mut self.clients[client];
        world.set_action(action, held, value);
        self.server
            .set_player_action(*player, action, held, value)
            .unwrap();
    }

    /// One step of the server, sent to every client, and one step of each
    /// client. Every client must then hold the server's replicated state.
    fn step(&mut self) {
        self.server.step();
        let update = self.server.replicate();
        for (_, client) in &mut self.clients {
            match &update {
                Update::Delta(bytes) => client.apply_delta(bytes).unwrap(),
                Update::Snapshot(bytes) => client.apply_snapshot(bytes).unwrap(),
            }
            client.step();
        }
        self.check();
    }

    fn check(&self) {
        let server = replicated(&self.server);
        for (player, client) in &self.clients {
            assert_eq!(
                replicated(client),
                server,
                "player {player}'s client at tick {}",
                self.server.tick()
            );
        }
    }
}

fn avatar_of(world: &World, player: PlayerId) -> EntityId {
    world
        .entities_with(&["avatar"])
        .find(|id| int(world, *id, "avatar", "player") == i64::from(player.0))
        .unwrap_or_else(|| panic!("player {player} has no avatar"))
}

/// D-39, NET-5: a client that applies a snapshot and then every delta in
/// order holds exactly the server's replicated state after each step,
/// through joins, input, spawns, removals, a scene change and a player
/// leaving. A client that joins late is brought in by a snapshot.
#[test]
fn a_client_holds_the_servers_replicated_state_step_after_step() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let first = game.join(&content);
    let mut second = None;
    let (mut most_shots, mut most_avatars) = (0, 0);
    for step in 0..300 {
        match step {
            10 => game.input(first, "right", true),
            45 => game.input(first, "right", false),
            20 | 26 | 150 | 215 => game.input(first, "fire", true),
            21 | 27 | 151 | 216 => game.input(first, "fire", false),
            60 => second = Some(game.join(&content)),
            80 => game.input(second.unwrap(), "left", true),
            // A tap: pressed and released before the server steps.
            90 => {
                game.input(second.unwrap(), "fire", true);
                game.input(second.unwrap(), "fire", false);
            }
            120 => game.input(first, "next", true),
            121 => game.input(first, "next", false),
            200 => {
                // The second player's connection closes.
                let (player, _) = game.clients.remove(second.unwrap());
                assert!(game.server.leave_player(player));
            }
            230 => game.input(first, "right", true),
            250 => game.input(first, "right", false),
            _ => {}
        }
        game.step();
        most_shots = most_shots.max(game.server.entities_with(&["shot"]).count());
        most_avatars = most_avatars.max(game.server.entities_with(&["avatar"]).count());
    }

    // The run did what it was written to do: nothing above held trivially.
    let (player, client) = &mut game.clients[first];
    assert_eq!(most_shots, 2, "two shots were in flight at once");
    assert_eq!(most_avatars, 2);
    assert_eq!(game.server.entities_with(&["shot"]).count(), 0);
    assert_eq!(game.server.entities_with(&["avatar"]).count(), 1);
    assert_eq!(game.server.scene_name(), Some("yard"));
    assert_eq!(game.server.tick(), 300);
    // The avatar the first player has had since the scene changed: it has
    // fired twice, and was steered right for 20 steps at 120 units a
    // second from where it was put, at x 100.
    let avatar = avatar_of(client, *player);
    assert_eq!(int(client, avatar, "avatar", "shots"), 2);
    let x = client.transform(avatar).unwrap().position.x;
    assert!((x - 140.0).abs() < 1e-3, "{x}");

    // What ran on the client is the client's own: the presentation of the
    // avatar it now holds, which appeared once and has been shown every
    // step since the scene changed; and the root's `any` behaviour, which
    // heard both scenes load.
    assert_eq!(int(client, avatar, "flash", "appeared"), 1);
    assert_eq!(int(client, avatar, "flash", "fired"), 2);
    assert_eq!(int(client, avatar, "flash", "frames"), 300 - 121);
    let root = client.root();
    assert_eq!(int(client, root, "hud", "scenes"), 2);
    assert_eq!(
        client.field(root, "hud", "last"),
        Some(&Value::Str("yard".to_string()))
    );
    // It saw three avatars go: both players' with the first scene, and the
    // second player's when that player left.
    assert_eq!(int(client, root, "hud", "farewells"), 3);
    // The server ran the same `any` behaviour and no presentation.
    assert_eq!(int(&game.server, root, "hud", "scenes"), 2);
    assert_eq!(int(&game.server, root, "hud", "farewells"), 0);
    let served = avatar_of(&game.server, *player);
    assert_eq!(int(&game.server, served, "flash", "frames"), 0);
    // What only the authority needs is not on the client at all.
    assert!(game.server.component(served, "drive").is_some());
    assert!(client.component(avatar, "drive").is_none());
    assert!(client.component(avatar, "motion").is_none());

    assert_eq!(client.drain_diagnostics(), []);
    assert_eq!(game.server.drain_diagnostics(), []);
}

/// NET-11: the tick of a client is the server's, however often the client
/// steps, and a client's own step moves nothing.
#[test]
fn a_client_follows_the_servers_tick() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.input(me, "right", true);
    for _ in 0..5 {
        game.step();
    }
    let before = replicated(&game.clients[me].1);
    assert_eq!(before.0, 5);
    for _ in 0..7 {
        game.clients[me].1.step();
    }
    assert_eq!(replicated(&game.clients[me].1), before);
    assert_eq!(game.clients[me].1.eval("tick()").unwrap().value, 5);
}

/// D-40: a client that is welcomed again begins another session. Nothing
/// it held of the one before is carried over, though the new server's
/// entities have the same ids, and its player has the number it is now
/// given.
#[test]
fn a_new_session_starts_from_nothing() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    for _ in 0..10 {
        game.step();
    }
    let (_, mut client) = game.clients.remove(me);
    let old_avatar = only(&client, "avatar");
    assert_eq!(int(&client, old_avatar, "flash", "frames"), 10);

    // Another server process: the same game from its start.
    let mut server = world_in(Role::Server, &content);
    server.join_player().unwrap();
    let player = server.join_player().unwrap();
    server.step();
    server.replicate();

    client.begin_session(player).unwrap();
    assert_eq!(client.local_player(), Some(player));
    assert_eq!(client.entities().count(), 0);
    assert!(client.awaiting_snapshot().is_some());
    client.step();
    client
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();
    client.set_action("fire", true, 1.0);
    client.step();
    assert_eq!(replicated(&client), replicated(&server));
    // Its own avatar is another entity now, newly appeared, and its input
    // is the input of the player it has become.
    let avatar = avatar_of(&client, player);
    assert_eq!(int(&client, avatar, "flash", "appeared"), 1);
    assert_eq!(int(&client, avatar, "flash", "frames"), 1);
    assert_eq!(int(&client, avatar, "flash", "fired"), 1);
    let root = client.root();
    assert_eq!(int(&client, root, "hud", "scenes"), 1);
    assert_eq!(client.drain_diagnostics(), []);
}

const AVATAR: &str = "avatar/avatar.component.ron";

/// `avatar` with one field more: a change to the shape of replicated state.
fn reshaped(content: &MemorySource) -> MemorySource {
    content.clone().with(
        AVATAR,
        r#"(replicated: true, fields: (player: (type: Int), shots: (type: Int), colour: (type: Str, default: "red")))"#,
    )
}

/// One step of the server of a game whose client may be out of step with
/// it: the update is offered, and what the client made of it returned.
fn offer(game: &mut Game) -> (Update, Result<(), String>) {
    game.server.step();
    let update = game.server.replicate();
    let client = &mut game.clients[0].1;
    let taken = match &update {
        Update::Delta(bytes) => client.apply_delta(bytes),
        Update::Snapshot(bytes) => client.apply_snapshot(bytes),
    };
    (update, taken)
}

/// D-39, NET-9: when the server reloads a change to the shape of
/// replicated state before the client does, the server says every client
/// needs a snapshot, the client refuses the one that does not fit what it
/// has loaded and is left as it was, and a snapshot after its own reload
/// brings it back.
#[test]
fn the_server_reloads_a_replicated_component_before_the_client() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.input(me, "fire", true);
    for _ in 0..4 {
        game.step();
    }

    let edited = reshaped(&content);
    game.server.reload(&edited, &[AVATAR.to_string()]);
    let held = game.clients[me].1.snapshot();
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Snapshot(_)), "{update:?}");
    let why = taken.unwrap_err();
    assert!(why.contains("avatar") && why.contains("colour"), "{why}");
    let client = &mut game.clients[me].1;
    assert_eq!(
        client.snapshot(),
        held,
        "a refused snapshot changes nothing"
    );
    assert_eq!(client.awaiting_snapshot(), Some(why.as_str()));
    // It goes on showing what it holds.
    client.step();
    assert_eq!(client.drain_diagnostics(), []);

    // The deltas that follow lead on from a state the client does not hold.
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Delta(_)), "{update:?}");
    assert!(taken.is_err());

    // The client reloads. It still waits: what it holds is the old state.
    let client = &mut game.clients[me].1;
    client.reload(&edited, &[AVATAR.to_string()]);
    assert!(client.awaiting_snapshot().is_some());
    client
        .apply_snapshot(&game.server.replication_snapshot())
        .unwrap();
    assert_eq!(client.awaiting_snapshot(), None);
    game.check();
    for _ in 0..20 {
        game.step();
    }
    let avatar = only(&game.clients[me].1, "avatar");
    assert_eq!(
        game.clients[me].1.field(avatar, "avatar", "colour"),
        Some(&Value::Str("red".to_string()))
    );
}

/// D-39, NET-9: when the client reloads such a change first, it reports
/// that what it holds no longer fits, keeps running, takes no delta, and
/// is brought back by the snapshot the server sends once it has reloaded.
#[test]
fn the_client_reloads_a_replicated_component_before_the_server() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    for _ in 0..4 {
        game.step();
    }

    let edited = reshaped(&content);
    let client = &mut game.clients[me].1;
    let report = client.reload(&edited, &[AVATAR.to_string()]);
    assert_eq!(report.failed, []);
    let reports = client.drain_diagnostics();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].message.contains("avatar"), "{reports:?}");
    assert!(client.awaiting_snapshot().is_some());
    // It goes on showing what it has, under the definitions it now has.
    let avatar = only(client, "avatar");
    assert_eq!(
        client.field(avatar, "avatar", "colour"),
        Some(&Value::Str("red".to_string()))
    );

    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Delta(_)), "{update:?}");
    assert!(taken.is_err());
    game.clients[me].1.step();

    game.server.reload(&edited, &[AVATAR.to_string()]);
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Snapshot(_)), "{update:?}");
    assert_eq!(taken, Ok(()));
    game.check();
    for _ in 0..20 {
        game.step();
    }
    assert_eq!(game.clients[me].1.drain_diagnostics(), []);
}

/// D-37, D-39: marking a component replicated changes the layout, so every
/// client is sent a snapshot; a reload that leaves the layout alone does
/// not interrupt the deltas, on either side.
#[test]
fn only_a_reload_that_changes_the_layout_needs_a_snapshot() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();

    // A script edit on both sides, the server first.
    let script = "shot/shot.behaviour.nybl";
    let edited = content.clone().with(
        script,
        "components(\"shot\")\n\npub fn on_timer(me, event) {\n    remove(me.id)\n    return me\n}\n// edited\n",
    );
    let report = game.server.reload(&edited, &[script.to_string()]);
    assert_eq!(report.reloaded.len(), 1);
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Delta(_)), "{update:?}");
    assert_eq!(taken, Ok(()));
    game.clients[me].1.reload(&edited, &[script.to_string()]);
    assert_eq!(game.clients[me].1.awaiting_snapshot(), None);
    game.step();

    // `drive` becomes replicated on both sides, the client first: what the
    // client holds still fits, and the server's snapshot now carries it.
    let drive = "avatar/drive.component.ron";
    let marked = edited.with(
        drive,
        "(replicated: true, fields: (speed: (type: Float, default: 120.0)))",
    );
    game.clients[me].1.reload(&marked, &[drive.to_string()]);
    assert_eq!(game.clients[me].1.awaiting_snapshot(), None);
    game.step();
    let avatar = only(&game.clients[me].1, "avatar");
    assert!(game.clients[me].1.component(avatar, "drive").is_none());
    game.server.reload(&marked, &[drive.to_string()]);
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Snapshot(_)), "{update:?}");
    assert_eq!(taken, Ok(()));
    game.check();
    assert_eq!(
        game.clients[me].1.field(avatar, "drive", "speed"),
        Some(&Value::Float(120.0))
    );
}

/// D-29 through D-39: a prefab edited on the server changes its entities
/// there, and the change reaches the client as a delta: a component the
/// prefab lost, a child it gained and its new list of behaviours. What the
/// client kept for a behaviour the entity no longer has goes with it.
#[test]
fn a_prefab_edit_on_the_server_reaches_the_client() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let avatar = only(&game.server, "avatar");
    let client = &game.clients[me].1;
    assert!(client.component(avatar, "rect").is_some());
    assert!(client.component(avatar, "flash").is_some());
    assert_eq!(client.children(avatar).len(), 1);

    let prefab = "avatar/avatar.prefab.ron";
    let edited = content.with(
        prefab,
        r#"(
    components: (transform: (), motion: (), avatar: (), drive: ()),
    behaviours: ["avatar"],
    children: [
        (components: (transform: (position: (0.0, -16.0)), circle: (radius: 4.0))),
        (components: (transform: (), text: (text: "P"))),
    ],
)"#,
    );
    let report = game.server.reload(&edited, &[prefab.to_string()]);
    assert_eq!((report.reloaded.len(), report.failed.len()), (1, 0));
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Delta(_)), "{update:?}");
    assert_eq!(taken, Ok(()));
    game.check();
    let client = &game.clients[me].1;
    assert!(client.component(avatar, "rect").is_none());
    assert!(client.component(avatar, "flash").is_none());
    assert_eq!(client.behaviours(avatar), ["avatar"]);
    assert_eq!(client.children(avatar).len(), 2);
    for _ in 0..3 {
        game.step();
    }
}

/// D-39: a snapshot whose layout does not fit what the client has loaded
/// is refused with the reason, and a delta that does not lead on from the
/// state held is refused. Each leaves the client exactly as it was.
#[test]
fn state_that_does_not_fit_is_refused_and_changes_nothing() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.input(me, "fire", true);
    for _ in 0..3 {
        game.step();
    }
    let held = game.clients[me].1.snapshot();
    let state = replicated(&game.clients[me].1);
    let mut refused = |client: &mut World, taken: Result<(), String>, word: &str| {
        let why = taken.unwrap_err();
        assert!(why.contains(word), "{why}");
        assert_eq!(client.snapshot(), held, "{why}");
        assert!(client.awaiting_snapshot().is_some());
        // A snapshot that fits brings it back, to the state it held.
        client
            .apply_snapshot(&game.server.replication_snapshot())
            .unwrap();
        assert_eq!(client.snapshot(), held);
    };

    // A server whose content replicates a component this client lacks.
    let aura = content.clone().with(
        "aura.component.ron",
        "(replicated: true, fields: (glow: (type: Float)))",
    );
    let mut other = world_in(Role::Server, &aura);
    let taken = game.clients[me]
        .1
        .apply_snapshot(&other.replication_snapshot());
    refused(&mut game.clients[me].1, taken, "aura");

    // A server whose `avatar` has a field of another type.
    let retyped = content.clone().with(
        AVATAR,
        "(replicated: true, fields: (player: (type: Int), shots: (type: Float)))",
    );
    let mut other = world_in(Role::Server, &retyped);
    let taken = game.clients[me]
        .1
        .apply_snapshot(&other.replication_snapshot());
    refused(&mut game.clients[me].1, taken, "shots: Float");

    // A server whose `shot` has a field more.
    let unmarked = content.clone().with(
        "shot/shot.component.ron",
        "(replicated: true, fields: (owner: (type: Int), power: (type: Int)))",
    );
    let mut other = world_in(Role::Server, &unmarked);
    let taken = game.clients[me]
        .1
        .apply_snapshot(&other.replication_snapshot());
    refused(&mut game.clients[me].1, taken, "power");

    // The delta after the next one: one was lost.
    let mut ahead = Game::new(&content);
    ahead.join(&content);
    for _ in 0..3 {
        ahead.step();
    }
    ahead.server.step();
    let Update::Delta(skipped) = ahead.server.replicate() else {
        panic!("a delta");
    };
    ahead.server.step();
    let Update::Delta(late) = ahead.server.replicate() else {
        panic!("a delta");
    };
    let client = &mut ahead.clients[0].1;
    let before = client.snapshot();
    let why = client.apply_delta(&late).unwrap_err();
    assert!(why.contains("sequence"), "{why}");
    assert_eq!(client.snapshot(), before);
    // The one that was lost no longer helps: the client waits for a
    // snapshot, and takes up the deltas after it.
    assert!(client.apply_delta(&skipped).is_err());
    assert_eq!(client.snapshot(), before);
    client
        .apply_snapshot(&ahead.server.replication_snapshot())
        .unwrap();
    ahead.step();

    // A delta taken under another layout than the snapshot held.
    let mut moved = Game::new(&content);
    moved.join(&content);
    moved.step();
    moved
        .server
        .reload(&reshaped(&content), &[AVATAR.to_string()]);
    moved.server.step();
    assert!(matches!(moved.server.replicate(), Update::Snapshot(_)));
    moved.server.step();
    let Update::Delta(delta) = moved.server.replicate() else {
        panic!("a delta");
    };
    let client = &mut moved.clients[0].1;
    let before = client.snapshot();
    let why = client.apply_delta(&delta).unwrap_err();
    assert!(why.contains("layout"), "{why}");
    assert_eq!(client.snapshot(), before);

    // Only a client takes state from a server.
    let bytes = game.server.replication_snapshot();
    assert!(game.server.apply_snapshot(&bytes).is_err());
    assert_eq!(replicated(&game.clients[me].1), state);
}

/// Every way of cutting a message short, and of spoiling one byte of it.
fn spoiled(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut all: Vec<Vec<u8>> = (0..bytes.len()).map(|len| bytes[..len].to_vec()).collect();
    for index in 0..bytes.len() {
        for change in [0x01, 0x80, 0xff] {
            let mut copy = bytes.to_vec();
            copy[index] ^= change;
            all.push(copy);
        }
    }
    let mut longer = bytes.to_vec();
    longer.push(0);
    all.push(longer);
    all
}

/// D-39, NET-4: bytes from the network are not trusted. A snapshot or a
/// delta that is cut short or spoiled anywhere is either refused, leaving
/// the client exactly as it was, or is still a state that holds together;
/// it never panics.
#[test]
fn spoiled_bytes_are_refused_or_applied_whole() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.input(me, "fire", true);
    for _ in 0..3 {
        game.step();
    }
    let snapshot = game.server.replication_snapshot();
    // Two steps in which another shot is fired and the scene changes, so
    // that the delta removes entities, adds entities and changes values.
    game.input(me, "fire", false);
    game.input(me, "fire", true);
    game.input(me, "next", true);
    game.server.step();
    game.server.step();
    let Update::Delta(delta) = game.server.replicate() else {
        panic!("a delta");
    };
    let server = replicated(&game.server);
    let client = &mut game.clients[me].1;

    let mut applied = 0;
    for (bytes, is_delta) in spoiled(&delta)
        .into_iter()
        .map(|bytes| (bytes, true))
        .chain(spoiled(&snapshot).into_iter().map(|bytes| (bytes, false)))
    {
        // Back to the state the snapshot was taken at, with nothing
        // waiting to be delivered.
        client.apply_snapshot(&snapshot).unwrap();
        client.step();
        let before = client.snapshot();
        let taken = match is_delta {
            true => client.apply_delta(&bytes),
            false => client.apply_snapshot(&bytes),
        };
        match taken {
            Err(_) => assert_eq!(client.snapshot(), before),
            Ok(()) => {
                applied += 1;
                // Whatever it now holds is a world that can go on.
                client.step();
                let root = client.root();
                assert!(client.contains(root) && client.parent(root).is_none());
                for id in client.entities().collect::<Vec<_>>() {
                    assert!(
                        client
                            .parent(id)
                            .is_none_or(|parent| client.contains(parent))
                    );
                    client.world_transform(id);
                }
            }
        }
    }
    assert!(applied > 0, "a spoiled value is still a value");

    // The delta itself applies to the state the snapshot was taken at: the
    // cases above were spoiled copies of a good one.
    client.apply_snapshot(&snapshot).unwrap();
    client.apply_delta(&delta).unwrap();
    assert_eq!(replicated(client), server);
}

/// D-39: restoring a server's world from a JSON snapshot is not a step a
/// delta can describe, so the next update is a snapshot, and the clients
/// follow.
#[test]
fn a_restored_server_sends_a_snapshot() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let saved = game.server.snapshot();
    game.input(me, "fire", true);
    game.input(me, "next", true);
    for _ in 0..5 {
        game.step();
    }
    assert_eq!(game.server.scene_name(), Some("yard"));

    game.server.restore(&saved).unwrap();
    let (update, taken) = offer(&mut game);
    assert!(matches!(update, Update::Snapshot(_)), "{update:?}");
    assert_eq!(taken, Ok(()));
    game.check();
    assert_eq!(game.clients[me].1.scene_name(), Some("arena"));
    for _ in 0..5 {
        game.step();
    }
    // A client's state is the server's: it restores nothing itself.
    let held = game.clients[me].1.snapshot();
    assert!(game.clients[me].1.restore(&saved).is_err());
    assert_eq!(game.clients[me].1.snapshot(), held);
}

/// D-39: `replication_snapshot` is the state last sent, and the update
/// that follows it leads on from it, also when the world was restored in
/// between: a client that joins then, and one that was there before, both
/// hold the restored state after the next update.
#[test]
fn a_snapshot_taken_after_a_restore_is_followed_by_the_next_update() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let saved = game.server.snapshot();
    game.input(me, "next", true);
    for _ in 0..5 {
        game.step();
    }
    assert_eq!(game.server.scene_name(), Some("yard"));

    game.server.restore(&saved).unwrap();
    let late = game.join(&content);
    game.step();
    for client in [me, late] {
        assert_eq!(game.clients[client].1.scene_name(), Some("arena"));
        assert_eq!(game.clients[client].1.awaiting_snapshot(), None);
    }
    for _ in 0..5 {
        game.step();
    }
}

/// D-39: a client holds exactly the server's replicated state, to the
/// bit. A float that becomes -0.0 on the server does not stay 0.0 on the
/// client because the two compare equal.
#[test]
fn a_negative_zero_reaches_the_client() {
    let content = fixture("arena");
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let avatar = only(&game.server, "avatar");
    game.server.insert_component(avatar, "transform3d").unwrap();
    let place = |game: &mut Game, zero: f64| {
        let server = &mut game.server;
        let (rotation, scale) = (Value::Float(zero), Value::Vec2(zero, 1.0));
        server
            .set_field(avatar, "transform", "rotation", rotation)
            .unwrap();
        server
            .set_field(avatar, "transform", "scale", scale)
            .unwrap();
        server
            .set_field(
                avatar,
                "transform3d",
                "position",
                Value::Vec3(1.0, 2.0, zero),
            )
            .unwrap();
        game.step();
        let client = &game.clients[me].1;
        let (_, _, z) = client
            .field(avatar, "transform3d", "position")
            .unwrap()
            .as_vec3()
            .unwrap();
        assert_eq!(z.to_bits(), zero.to_bits());
        (
            client.field(avatar, "transform", "rotation").cloned(),
            client.field(avatar, "transform", "scale").cloned(),
        )
    };
    let (Some(Value::Float(rotation)), Some(Value::Vec2(x, _))) = place(&mut game, 0.0) else {
        panic!("a transform");
    };
    assert!(rotation.is_sign_positive() && x.is_sign_positive());
    let (Some(Value::Float(rotation)), Some(Value::Vec2(x, _))) = place(&mut game, -0.0) else {
        panic!("a transform");
    };
    assert!(rotation.is_sign_negative(), "rotation is {rotation:?}");
    assert!(x.is_sign_negative(), "scale.x is {x:?}");
}

/// NET-11: what a server sends is not trusted. A snapshot that gives a
/// component a field twice, or an entity a behaviour twice, which would
/// run its handlers twice, is refused and changes nothing.
#[test]
fn a_snapshot_that_repeats_a_field_or_a_behaviour_is_refused() {
    let quiet = "side(\"any\")\n\npub fn on_tick(me, event) {\n    return me\n}\n";
    let content = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        (
            "pair.component.ron",
            "(replicated: true, fields: (qa: (type: Int), qb: (type: Int)))",
        ),
        ("xa.behaviour.nybl", quiet),
        ("xb.behaviour.nybl", quiet),
        (
            "room.prefab.ron",
            r#"(components: (pair: ()), behaviours: ["xa", "xb"])"#,
        ),
    ]);
    let mut server = world_in(Role::Server, &content);
    let snapshot = server.replication_snapshot();
    let mut client = world_in(Role::Client, &content);
    client.apply_snapshot(&snapshot).unwrap();
    client.step();
    let held = client.snapshot();
    for (name, twin) in [(b"qb", b"qa"), (b"xb", b"xa")] {
        let found: Vec<usize> = (0..snapshot.len() - 1)
            .filter(|at| snapshot[*at..*at + 2] == name[..])
            .collect();
        let [at] = found[..] else {
            panic!("{name:?} is at {found:?}");
        };
        let mut repeated = snapshot.clone();
        repeated[at..at + 2].copy_from_slice(twin);
        let why = client.apply_snapshot(&repeated).unwrap_err();
        let twin = std::str::from_utf8(twin).unwrap();
        assert!(why.contains("twice") && why.contains(twin), "{why}");
        assert_eq!(client.snapshot(), held, "{why}");
        client.apply_snapshot(&snapshot).unwrap();
    }
}

/// NET-11: a server may number a state as it likes. After the last number
/// there is, no delta leads on: one is refused like any other that does
/// not, and changes nothing.
#[test]
fn no_delta_follows_the_last_state_number() {
    let content = fixture("arena");
    let mut server = world_in(Role::Server, &content);
    let mut client = world_in(Role::Client, &content);
    // Two snapshots of one state, which differ in their number alone.
    let first = server.replication_snapshot();
    assert!(matches!(server.replicate(), Update::Delta(_)));
    let second = server.replication_snapshot();
    assert_eq!(first.len(), second.len());
    let differ: Vec<usize> = (0..first.len())
        .filter(|at| first[*at] != second[*at])
        .collect();
    let [at] = differ[..] else {
        panic!("the snapshots differ at {differ:?}");
    };
    // The same snapshot numbered 2^64 - 1, as a varint.
    let mut last = first[..at].to_vec();
    last.extend([0xff; 9]);
    last.push(0x01);
    last.extend(&first[at + 1..]);
    client.apply_snapshot(&last).unwrap();
    client.step();

    server.step();
    let Update::Delta(delta) = server.replicate() else {
        panic!("a delta");
    };
    let held = client.snapshot();
    let why = client.apply_delta(&delta).unwrap_err();
    assert!(why.contains("sequence"), "{why}");
    assert_eq!(client.snapshot(), held);
}

/// A game in which one entity carries a replicated `mark` the server
/// counts up, a `secret` only the server's logic uses, and a presentation
/// behaviour that does whatever it is told, allowed on a client or not.
const ROOM: &[(&str, &str)] = &[
    ("game.ron", r#"(start_scene: "room")"#),
    (
        "mark.component.ron",
        "(replicated: true, fields: (n: (type: Int)))",
    ),
    ("note.component.ron", "(fields: (n: (type: Int)))"),
    ("secret.component.ron", "(fields: (n: (type: Int)))"),
    ("poke.event.ron", "(payload: (what: (type: Str)))"),
    (
        "thing.prefab.ron",
        r#"(components: (transform: (), mark: (), secret: (n: 5)), behaviours: ["logic", "show"])"#,
    ),
    ("room.prefab.ron", r#"(children: [(prefab: "thing")])"#),
    (
        "logic.behaviour.nybl",
        r#"components("mark", "secret")

pub fn on_tick(me, event) {
    me.mark.n += me.secret.n
    return me
}
"#,
    ),
    (
        "show.behaviour.nybl",
        r#"side("presentation")
components("note", "mark", "transform")

pub fn on_poke(me, event) {
    if event.what == "note" {
        me.note.n += 1
    }
    if event.what == "mark" {
        me.mark.n = 99
    }
    if event.what == "set" {
        set(me.id, "mark", "n", 99)
    }
    if event.what == "spawn" {
        spawn("thing")
    }
    if event.what == "remove" {
        remove(me.id)
    }
    if event.what == "scene" {
        load_scene("room")
    }
    if event.what == "set_note" {
        set(me.id, "note", "n", 40)
    }
    return me
}

pub fn on_nudge(me, event) {
    me.note.n += 1
    me.transform.position.x = 5.0
    return me
}
"#,
    ),
    ("nudge.event.ron", "()"),
];

/// NET-11: a client's behaviours change only what is not replicated. A
/// write to a replicated component, a spawn, a removal and a scene change
/// are refused where they are asked for and reported, and the client
/// still holds the server's state. What is the client's own stays through
/// the deltas that follow.
#[test]
fn a_client_changes_only_what_is_not_replicated() {
    let content = source(ROOM);
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let thing = only(&game.server, "mark");
    let poke = |game: &mut Game, what: &str| {
        let client = &mut game.clients[me].1;
        let sent = match what {
            "nudge" => client.send("nudge", Target::Broadcast, &[]),
            what => {
                let what = Value::Str(what.to_string());
                client.send("poke", Target::Broadcast, &[("what", what)])
            }
        };
        sent.unwrap();
        game.step();
        game.clients[me].1.drain_diagnostics()
    };

    // What is not replicated and nothing on the client declares is not
    // there; what its presentation declares is, with its defaults.
    let client = &game.clients[me].1;
    assert!(client.component(thing, "secret").is_none());
    assert_eq!(int(client, thing, "note", "n"), 0);

    assert_eq!(poke(&mut game, "note"), []);
    assert_eq!(int(&game.clients[me].1, thing, "note", "n"), 1);
    assert_eq!(poke(&mut game, "set_note"), []);
    assert_eq!(int(&game.clients[me].1, thing, "note", "n"), 40);

    // Each refusal is reported at the line that asked, or for a write
    // through `me` at the handler; `Game::step` has checked that the
    // client still holds the server's state. The handler changed nothing:
    // not its note either.
    for (what, line, word) in [
        ("mark", 4, "mark"),
        ("nudge", 29, "transform"),
        ("set", 12, "set"),
        ("spawn", 15, "spawn"),
        ("remove", 18, "remove"),
        ("scene", 21, "load_scene"),
    ] {
        let reports = poke(&mut game, what);
        assert_eq!(reports.len(), 1, "{what}: {reports:?}");
        assert_eq!(reports[0].kind, DiagnosticKind::Script, "{what}");
        assert_eq!(reports[0].file, "show.behaviour.nybl", "{what}");
        assert_eq!(reports[0].line, Some(line), "{what}");
        assert!(reports[0].message.contains(word), "{what}: {reports:?}");
        assert_eq!(int(&game.clients[me].1, thing, "note", "n"), 40, "{what}");
    }
    assert_eq!(game.server.drain_diagnostics(), []);
    // The server's count went on all the while, and reached the client.
    let steps = game.server.tick() as i64;
    assert_eq!(int(&game.clients[me].1, thing, "mark", "n"), 5 * steps);

    // The same from outside a handler: eval and the Rust API.
    let client = &mut game.clients[me].1;
    let held = client.snapshot();
    for snippet in [
        format!("set({thing}, \"mark\", \"n\", 1)"),
        "spawn(\"thing\")".to_string(),
        format!("remove({thing})"),
        "load_scene(\"room\")".to_string(),
    ] {
        assert!(client.eval(&snippet).is_err(), "{snippet}");
    }
    assert!(client.spawn("thing", None).is_err());
    assert!(client.create_entity(None).is_err());
    assert!(!client.remove(thing));
    assert!(client.load_scene("room").is_err());
    assert!(client.set_field(thing, "mark", "n", Value::Int(1)).is_err());
    assert!(client.insert_component(thing, "mark").is_err());
    assert!(client.join_player().is_err());
    assert_eq!(client.snapshot(), held);
    assert_eq!(
        client
            .eval(&format!("get({thing}, \"secret\")"))
            .unwrap()
            .value,
        serde_json::Value::Null
    );
    client
        .eval(&format!("set({thing}, \"note\", \"n\", 7)"))
        .unwrap();
    client.set_field(thing, "note", "n", Value::Int(8)).unwrap();
    game.step();
    assert_eq!(int(&game.clients[me].1, thing, "note", "n"), 8);
}

/// NET-11, AUTH-6: hot reload works on a client. A presentation script is
/// replaced and runs, what the client holds stays, and deltas go on.
#[test]
fn a_client_reloads_its_own_scripts() {
    let content = source(ROOM);
    let mut game = Game::new(&content);
    let me = game.join(&content);
    game.step();
    let thing = only(&game.server, "mark");
    let edited = content.clone().with(
        "show.behaviour.nybl",
        "side(\"presentation\")\ncomponents(\"note\")\n\npub fn on_tick(me, event) {\n    me.note.n += 10\n    return me\n}\n",
    );
    let client = &mut game.clients[me].1;
    client.set_field(thing, "note", "n", Value::Int(3)).unwrap();
    let report = client.reload(&edited, &["show.behaviour.nybl".to_string()]);
    assert_eq!((report.reloaded.len(), report.failed.len()), (1, 0));
    assert_eq!(client.awaiting_snapshot(), None);
    game.step();
    game.step();
    assert_eq!(int(&game.clients[me].1, thing, "note", "n"), 23);
    assert_eq!(game.clients[me].1.drain_diagnostics(), []);
}

/// Issue #60: one-shot `play_sound` and `play_sound_at` cues triggered on the
/// server replicate to currently-joined clients, while late-joining clients
/// receiving `replication_snapshot` get persistent audio components without
/// stale historical one-shot cues.
#[test]
fn server_sound_cues_replicate_to_joined_clients_and_skip_late_joiners() {
    let content = source(&[
        ("game.ron", r#"(start_scene: "stage")"#),
        (
            "stage.prefab.ron",
            r#"(
                children: [
                    (
                        name: "torch",
                        components: (
                            transform3d: (position: (4.0, 1.0, -2.0)),
                            audio_source3d: (clip: "audio/torch.wav", range: 12.0, volume: 0.8),
                        ),
                    ),
                    (name: "sfx", behaviours: ["sfx"]),
                ],
            )"#,
        ),
        (
            "sfx.behaviour.nybl",
            r#"
pub fn on_tick(me, event) {
    play_sound("audio/ui.wav", 0.75)
    play_sound_at("audio/boom.wav", vec3(1.5, 2.0, -3.5), 14.0, 0.9)
    return me
}
"#,
        ),
    ]);

    let expected = vec![
        SoundCue {
            clip: "audio/ui.wav".to_string(),
            position: None,
            range: 0.0,
            volume: 0.75,
        },
        SoundCue {
            clip: "audio/boom.wav".to_string(),
            position: Some((1.5, 2.0, -3.5)),
            range: 14.0,
            volume: 0.9,
        },
    ];

    let mut server = world_in(Role::Server, &content);
    let mut joined = world_in(Role::Client, &content);
    let p1 = server.join_player().unwrap();
    joined.begin_session(p1).unwrap();
    joined.apply_snapshot(&server.replication_snapshot()).unwrap();
    assert!(joined.drain_sound_cues().is_empty());

    // Step 1: server queues two cues; joined client gets them via delta.
    server.step();
    let Update::Delta(delta1) = server.replicate() else {
        panic!("expected delta after initial snapshot");
    };
    // Server drained its cues into the delta.
    assert!(server.drain_sound_cues().is_empty());

    joined.apply_delta(&delta1).unwrap();
    assert_eq!(joined.drain_sound_cues(), expected);
    assert!(joined.drain_sound_cues().is_empty());

    // Step 2: replicated cues also survive a client step() before draining.
    server.step();
    let Update::Delta(delta2) = server.replicate() else {
        panic!("expected second delta");
    };
    joined.apply_delta(&delta2).unwrap();
    joined.step();
    assert_eq!(joined.drain_sound_cues(), expected);

    // Late-joining client receives replication_snapshot: persistent audio
    // components arrive, but historical one-shot cues do NOT replay.
    let mut late = world_in(Role::Client, &content);
    let p2 = server.join_player().unwrap();
    late.begin_session(p2).unwrap();
    late.apply_snapshot(&server.replication_snapshot()).unwrap();
    assert!(
        late.drain_sound_cues().is_empty(),
        "late joiner must not receive stale one-shot cues"
    );
    let torch = late.singleton("torch").unwrap();
    assert_eq!(
        late.field(torch, "audio_source3d", "clip"),
        Some(&Value::Str("audio/torch.wav".to_string()))
    );

    // A subsequent server step reaches both the original and late-joined client.
    server.step();
    let Update::Delta(delta3) = server.replicate() else {
        panic!("expected third delta");
    };
    joined.apply_delta(&delta3).unwrap();
    late.apply_delta(&delta3).unwrap();
    assert_eq!(joined.drain_sound_cues(), expected);
    assert_eq!(late.drain_sound_cues(), expected);

    // After restore, replicate() emits Update::Snapshot and carries that step's cues,
    // while replication_snapshot() still omits one-shot cues.
    let saved = server.snapshot();
    server.restore(&saved).unwrap();
    server.step();
    let Update::Snapshot(resync) = server.replicate() else {
        panic!("expected resync snapshot after restore");
    };
    joined.apply_snapshot(&resync).unwrap();
    assert_eq!(joined.drain_sound_cues(), expected);

    let mut late2 = world_in(Role::Client, &content);
    late2
        .apply_snapshot(&server.replication_snapshot())
        .unwrap();
    assert!(late2.drain_sound_cues().is_empty());
}

/// Issue #60: malformed or oversized sound cue payloads in replication bytes
/// are refused atomically, leaving client world state and queued cues intact.
#[test]
fn malformed_or_oversized_sound_cues_are_rejected_atomically() {
    let content = source(&[
        ("game.ron", r#"(start_scene: "room")"#),
        (
            "counter.component.ron",
            "(replicated: true, fields: (n: (type: Int)))",
        ),
        (
            "room.prefab.ron",
            r#"(children: [(name: "c", components: (counter: ()), behaviours: ["tick"])])"#,
        ),
        (
            "tick.behaviour.nybl",
            "components(\"counter\")\npub fn on_tick(me, event) {\n    me.counter.n += 1\n    return me\n}\n",
        ),
    ]);

    let mut server = world_in(Role::Server, &content);
    let mut client = world_in(Role::Client, &content);
    let snapshot = server.replication_snapshot();
    client.apply_snapshot(&snapshot).unwrap();

    // Produce a valid delta that mutates counter.n from 0 to 1 and has 0 cues
    // (final byte is 0x00, the varint cue count).
    server.step();
    let Update::Delta(valid_delta) = server.replicate() else {
        panic!("expected delta");
    };
    assert_eq!(valid_delta.last(), Some(&0), "delta ends with cue count 0");
    let delta_prefix = &valid_delta[..valid_delta.len() - 1];

    fn push_varint(out: &mut Vec<u8>, mut value: u64) {
        while value >= 0x80 {
            out.push(value as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
    fn push_str(out: &mut Vec<u8>, text: &str) {
        push_varint(out, text.len() as u64);
        out.extend_from_slice(text.as_bytes());
    }
    fn push_f64(out: &mut Vec<u8>, value: f64) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    let make_delta = |tail: Vec<u8>| {
        let mut bytes = delta_prefix.to_vec();
        bytes.extend(tail);
        bytes
    };

    // 1. Oversized cue count (> MAX_SOUND_CUES) with valid minimal cues so it
    //    passes reader.count() length check and specifically hits MAX_SOUND_CUES.
    let mut oversized = Vec::new();
    push_varint(&mut oversized, (MAX_SOUND_CUES + 1) as u64);
    for _ in 0..=MAX_SOUND_CUES {
        push_str(&mut oversized, "a");
        push_f64(&mut oversized, 1.0);
        oversized.push(0);
    }

    // 2. Negative volume.
    let mut neg_volume = Vec::new();
    push_varint(&mut neg_volume, 1);
    push_str(&mut neg_volume, "a.wav");
    push_f64(&mut neg_volume, -0.1);
    neg_volume.push(0);

    // 3. NaN volume.
    let mut nan_volume = Vec::new();
    push_varint(&mut nan_volume, 1);
    push_str(&mut nan_volume, "a.wav");
    push_f64(&mut nan_volume, f64::NAN);
    nan_volume.push(0);

    // 4. Non-finite position coordinate.
    let mut inf_pos = Vec::new();
    push_varint(&mut inf_pos, 1);
    push_str(&mut inf_pos, "a.wav");
    push_f64(&mut inf_pos, 1.0);
    inf_pos.push(1);
    push_f64(&mut inf_pos, f64::INFINITY);
    push_f64(&mut inf_pos, 0.0);
    push_f64(&mut inf_pos, 0.0);
    push_f64(&mut inf_pos, 10.0);

    // 5. Non-positive range on positional cue.
    let mut zero_range = Vec::new();
    push_varint(&mut zero_range, 1);
    push_str(&mut zero_range, "a.wav");
    push_f64(&mut zero_range, 1.0);
    zero_range.push(1);
    push_f64(&mut zero_range, 1.0);
    push_f64(&mut zero_range, 2.0);
    push_f64(&mut zero_range, 3.0);
    push_f64(&mut zero_range, 0.0);

    // 6. Invalid positional flag byte (neither 0 nor 1).
    let mut bad_flag = Vec::new();
    push_varint(&mut bad_flag, 1);
    push_str(&mut bad_flag, "a.wav");
    push_f64(&mut bad_flag, 1.0);
    bad_flag.push(2);

    // 7. Valid first cue followed by a malformed second cue (must not partially apply).
    let mut second_bad = Vec::new();
    push_varint(&mut second_bad, 2);
    push_str(&mut second_bad, "good.wav");
    push_f64(&mut second_bad, 0.5);
    second_bad.push(0);
    push_str(&mut second_bad, "bad.wav");
    push_f64(&mut second_bad, f64::NEG_INFINITY);
    second_bad.push(0);

    let cases = [
        ("oversized", oversized),
        ("neg_volume", neg_volume),
        ("nan_volume", nan_volume),
        ("inf_pos", inf_pos),
        ("zero_range", zero_range),
        ("bad_flag", bad_flag),
        ("second_bad", second_bad),
    ];

    let existing_cue = SoundCue {
        clip: "audio/existing.wav".to_string(),
        position: None,
        range: 0.0,
        volume: 0.5,
    };

    for (label, tail) in cases {
        // Re-sync client to clean baseline before each bad delta.
        client.apply_snapshot(&snapshot).unwrap();
        let _ = client.drain_sound_cues();
        client.push_sound_cue(existing_cue.clone());
        let before = client.snapshot();

        let bad = make_delta(tail);
        let err = client
            .apply_delta(&bad)
            .expect_err(&format!("{label} delta should be rejected"));
        assert!(!err.is_empty(), "{label}");
        assert_eq!(
            client.snapshot(),
            before,
            "{label}: world state must be unchanged"
        );
        assert_eq!(
            client.drain_sound_cues(),
            vec![existing_cue.clone()],
            "{label}: sound cues must be unchanged on rejection"
        );
    }

    // Confirm the original valid delta still applies cleanly after re-sync.
    client.apply_snapshot(&snapshot).unwrap();
    client.apply_delta(&valid_delta).unwrap();
    let counter = client.singleton("c").unwrap();
    assert_eq!(client.field(counter, "counter", "n"), Some(&Value::Int(1)));
}
