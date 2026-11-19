# Browser tests

The example games, exported for the web and played in a real browser.

```sh
rustup target add wasm32-unknown-unknown   # once
cd browser
bun install                                # once
bunx playwright install chromium           # once: the pinned browser
bun test                                   # everything
bun test ./games.test.ts                   # one file
```

They need a GPU: the tests launch Playwright's `chromium` channel, the full
browser in its new headless mode, which exposes the machine's WebGPU
adapter. The first run builds the engine for the browser and takes a few
minutes; later runs take about a minute.

## What runs

Each test file exports what it loads with
`mycelium_dev::web_export::export_web`, serves the exported directory with a
static file server (`harness.ts`: a path maps to a file, nothing else) and
opens it in the browser.

- `games.test.ts`: `examples/pong` and `examples/breakout`. Each draws:
  pixels of a screenshot are compared with where the game's prefabs put its
  paddles, walls, centre line and bricks, in their colours. Held keys move
  the paddles to the walls. Pong also loads letterboxed in a viewport of
  another shape and from under a sub-path, and shows a message on the page
  without WebGPU or without its bundle.
- `client.test.ts`: `probe/`, a page on `mycelium-client` alone, for what
  the games do not use: the mouse and controller bindings (a controller is
  stood in for at the Gamepad API), and `capture_async`, whose PNG is
  checked against the squares the probe draws.

The screenshots each check passed or failed on are left in `shots/`.

## How a game is exported here

`exportWeb` in `harness.ts` builds `mycelium-dev`'s `export_web` example
inside the game's own workspace and runs it on that game. The exporter is
built there, not in the engine's workspace, because `export_web` generates
the JS glue with the `wasm-bindgen-cli-support` its own build resolved,
which must be the version of the `wasm-bindgen` the game links: one
`Cargo.lock` holds both, as it does for a game's dev shell and client shell.
All builds share `target/browser`.
