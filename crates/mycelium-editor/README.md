# mycelium-editor

The in-process half of the control channel, linked into a game only in editor builds. The game
connects out to the dev host; it never listens. It builds natively and for the browser
(`wasm32-unknown-unknown`), behind one API for the game loop.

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

Call `poll` at a tick boundary: requests and `files_changed` notices reach game state only
through `poll`, in the order the host sent them. `link.log(..)` and `link.diagnostic(..)` send
log lines and errors with file and line to the dev host's `read_logs`.

## Native

`EditorLink::connect(role, name)` reads `MYCELIUM_CONTROL_URL` and `MYCELIUM_PROCESS_ID`, and
socket I/O runs on a background thread. If the dev host refuses the connection or goes away,
the game keeps running and `is_connected()` turns false.

## In a browser page

The dev host serves an editor build's page at
`/<role>/?process=<id>&control=<ws url>`. There `EditorLink::connect(role, name)` reads those
two query parameters (`None` without both: the page runs as a release build does) and returns
a future, since a page cannot wait on the network:

```rust
let connecting = EditorLink::connect("standalone", &document_title)?;
// Resolves once the host has welcomed the page and sent every file under `game/`.
let (link, files): (EditorLink, Vec<ContentFile>) = connecting.await?;
```

- The hello carries the process id, no `pid`, and the name given (the engine passes the
  page's title). The future resolves to the game's files (`game/...` paths, base64 data),
  which are the page's content: a page cannot read the project's files. On a refusal, or
  when the control URL cannot be reached, it resolves to one sentence for the page to show:
  `The dev host refused this page: <reason>`, or `Cannot reach the dev host at <url>`.
- Before each `files_changed` notice, `poll` yields `Event::Content(files)` (page only): the
  new bytes of those files, or `data: None` for one that is gone.
- A request is answered straight onto the socket, so `Request::respond` works from outside
  the frame loop too (a screenshot read back after the frame).
- `restart` from the host loads the page again, at once.
- `closed()` (page only) is the reason the channel closed after the game started: the host's
  close reason, or that it closed. A page stops then; it does not wait for a host to return.
- `fail(message)` (page only) sends an error log line and closes the channel, so the host
  knows the page has stopped; nothing when the channel is not open. For a panic, or a game
  that cannot start, where the link is not at hand: a page has no stderr for the host to
  capture.

`examples/fake_game.rs` is a complete native loop used by the dev host's tests.
