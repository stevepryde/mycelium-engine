# mycelium-editor

The in-process half of the control channel, linked into a game only in editor builds. The game
connects out to the dev host; it never listens.

```rust
use mycelium_editor::{Content, EditorLink, Event, ToolOutcome};

// None when not started by a dev host (MYCELIUM_CONTROL_URL unset): run without it.
let link = EditorLink::connect("standalone", "My Game");

loop {
    if let Some(link) = &link {
        for event in link.poll() {          // never blocks
            match event {
                Event::Request(request) => match request.tool.as_str() {
                    "describe_game" => request.respond(ToolOutcome::Ok {
                        content: vec![Content::Text { text: "...".into() }],
                    }),
                    _ => {} // dropping a request answers "not implemented"
                },
                Event::FilesChanged(paths) => { /* reload, e.g. "game/ball/ball.ron" */ }
            }
        }
    }
    // tick
}
```

Call `poll` at a tick boundary: socket I/O runs on a background thread, but requests and
`files_changed` notices reach game state only through `poll`. `link.log(..)` and
`link.diagnostic(..)` send log lines and errors with file and line to the dev host's
`read_logs`. If the dev host refuses the connection or goes away, the game keeps running and
`is_connected()` turns false.

`examples/fake_game.rs` is a complete loop used by the dev host's tests.
