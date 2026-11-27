//! The wire messages and the content hash (NET-4, NET-8; D-40).

mod common;

use common::fixture;
use mycelium_core::wire::{ActionInput, ClientMessage, MAX_INPUT_ACTIONS, ServerMessage};
use mycelium_core::{
    ContentSource, DiskSource, MemorySource, PlayerId, content_hash, pack_bundle, unpack_bundle,
};

fn client_messages() -> Vec<ClientMessage> {
    let input = |action: &str, held, value| ActionInput {
        action: action.to_string(),
        held,
        value,
    };
    let mut content = [0u8; 32];
    for (index, byte) in content.iter_mut().enumerate() {
        *byte = index as u8 * 7;
    }
    vec![
        ClientMessage::Hello {
            protocol: 0x0102_0304,
            content,
        },
        ClientMessage::Input(Vec::new()),
        ClientMessage::Input(vec![
            input("jump", true, 1.0),
            input("steer", false, -0.375),
            input("", false, 0.0),
            input("läuft", true, f64::MAX),
        ]),
        ClientMessage::RequestSnapshot,
    ]
}

fn server_messages() -> Vec<ServerMessage> {
    vec![
        ServerMessage::Welcome {
            player: PlayerId(1),
        },
        ServerMessage::Welcome {
            player: PlayerId(u32::MAX),
        },
        ServerMessage::Refused {
            reason: "this server runs another version of the game".to_string(),
        },
        ServerMessage::Refused {
            reason: String::new(),
        },
        ServerMessage::Snapshot(vec![0, 255, 1, 2, 3]),
        ServerMessage::Snapshot(Vec::new()),
        ServerMessage::Delta(vec![9; 300]),
    ]
}

/// What one end encodes, the other reads as the same message.
#[test]
fn a_message_is_read_as_it_was_written() {
    for message in client_messages() {
        assert_eq!(ClientMessage::decode(&message.encode()), Ok(message));
    }
    for message in server_messages() {
        assert_eq!(ServerMessage::decode(&message.encode()), Ok(message));
    }
}

/// D-40: a server must be able to read the hello of a client of any
/// protocol version, to tell it why it is refused. Its bytes are fixed: a
/// byte of 1, the version as four bytes, low byte first, and the 32 bytes
/// of the content hash.
#[test]
fn a_hello_of_another_version_is_still_read() {
    let mut bytes = vec![1, 0x39, 0x30, 0, 0];
    bytes.extend([0xab; 32]);
    assert_eq!(
        ClientMessage::decode(&bytes),
        Ok(ClientMessage::Hello {
            protocol: 12345,
            content: [0xab; 32],
        })
    );
}

/// NET-4: bytes from the network are not trusted. A message cut short is
/// refused, and no spoiled byte makes reading panic; whatever is read can
/// be written again.
#[test]
fn bytes_that_are_not_a_message_are_refused() {
    for message in client_messages() {
        let bytes = message.encode();
        for len in 0..bytes.len() {
            assert!(
                ClientMessage::decode(&bytes[..len]).is_err(),
                "{message:?} cut to {len}"
            );
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(ClientMessage::decode(&longer).is_err(), "{message:?}");
        for index in 0..bytes.len() {
            for change in [0x01, 0x80, 0xff] {
                let mut spoiled = bytes.clone();
                spoiled[index] ^= change;
                if let Ok(read) = ClientMessage::decode(&spoiled) {
                    read.encode();
                }
            }
        }
    }
    for message in server_messages() {
        let bytes = message.encode();
        // Replicated state is the rest of its message, whatever it is:
        // applying it is what checks it.
        let payload = matches!(
            message,
            ServerMessage::Snapshot(_) | ServerMessage::Delta(_)
        );
        for len in 0..bytes.len() {
            let read = ServerMessage::decode(&bytes[..len]);
            assert!(
                read.is_err() || (payload && len > 0),
                "{message:?} cut to {len}"
            );
        }
        for index in 0..bytes.len() {
            for change in [0x01, 0x80, 0xff] {
                let mut spoiled = bytes.clone();
                spoiled[index] ^= change;
                if let Ok(read) = ServerMessage::decode(&spoiled) {
                    read.encode();
                }
            }
        }
    }
    // A kind that does not exist, a player number of 0 or past 32 bits,
    // and a count far larger than the message.
    assert!(ClientMessage::decode(&[9]).is_err());
    assert!(ServerMessage::decode(&[9]).is_err());
    assert!(ServerMessage::decode(&[1, 0]).is_err());
    assert!(ServerMessage::decode(&[1, 0xff, 0xff, 0xff, 0xff, 0x1f]).is_err());
    assert!(ClientMessage::decode(&[2, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]).is_err());
    assert!(ServerMessage::decode(&[2, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]).is_err());
}

#[test]
fn input_messages_exceeding_max_actions_are_rejected() {
    let make = |n: usize| {
        ClientMessage::Input(
            (0..n)
                .map(|i| ActionInput {
                    action: format!("a{i}"),
                    held: true,
                    value: 1.0,
                })
                .collect(),
        )
    };

    let at_limit = make(MAX_INPUT_ACTIONS);
    assert_eq!(ClientMessage::decode(&at_limit.encode()), Ok(at_limit));

    let over_limit = make(MAX_INPUT_ACTIONS + 1);
    let err = ClientMessage::decode(&over_limit.encode()).expect_err("oversized input refused");
    assert!(
        err.contains(&MAX_INPUT_ACTIONS.to_string()),
        "expected bound in error: {err}"
    );
}

/// D-40: the content hash is of what a bundle ships. A content directory,
/// the bundle packed from it and that bundle with the game's tests left
/// out, as an export leaves them, all hash the same.
#[test]
fn a_directory_and_its_bundle_hash_the_same() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/arena");
    let disk = DiskSource::new(root);
    let on_disk = content_hash(&disk).unwrap();
    let bundle = unpack_bundle(&pack_bundle(&disk).unwrap()).unwrap();
    assert_eq!(content_hash(&bundle).unwrap(), on_disk);

    let with_tests = fixture("arena")
        .with("avatar/avatar.test.nybl", "pub fn test_nothing() {\n}\n")
        .with("rules.test.nybl", "");
    assert_eq!(content_hash(&with_tests).unwrap(), on_disk);
    let packed = unpack_bundle(&pack_bundle(&with_tests).unwrap()).unwrap();
    assert_eq!(content_hash(&packed).unwrap(), on_disk);
    assert!(packed.list().unwrap().len() > bundle.list().unwrap().len());
}

/// D-40: content that differs in any file a bundle ships hashes
/// differently: its bytes, its path, or where one ends and the other
/// begins. An asset counts like any other file.
#[test]
fn different_content_hashes_differently() {
    let files = |files: &[(&str, &str)]| {
        let mut source = MemorySource::new();
        for (path, content) in files {
            source = source.with(path, *content);
        }
        content_hash(&source).unwrap()
    };
    let game = files(&[("game.ron", "()"), ("ball.png", "pixels")]);
    let mut seen = vec![game];
    for other in [
        files(&[("game.ron", "( )"), ("ball.png", "pixels")]),
        files(&[("game.ron", "()"), ("ball.png", "pixelz")]),
        files(&[("game.ron", "()"), ("art/ball.png", "pixels")]),
        files(&[("game.ron", "()")]),
        files(&[("game.ron", "()"), ("ball.pn", "gpixels")]),
        files(&[("game.ron", "()ball.png"), ("p", "ixels")]),
        files(&[]),
    ] {
        assert!(!seen.contains(&other));
        seen.push(other);
    }
}
