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
adapter. The first run builds `myce`, each game's dev shell and the engine
for the browser, a few minutes; later runs take under a minute.

## What runs

Each test file exports what it loads as a person would, with
`myce export web` in that game repository (writing its `export/web/`),
serves the exported directory with a static file server (`harness.ts`: a
path maps to a file, nothing else) and opens it in the browser. All builds
share `target/browser`, so the engine is built for the browser once.

- `games.test.ts`: `examples/pong` and `examples/breakout`. Each draws:
  pixels of a screenshot are compared with where the game's prefabs put its
  paddles, walls, centre line and bricks, in their colours. Held keys move
  the paddles to the walls. Each plays: Pong serves after its timer and,
  with the paddles held away, scores a point (a score's digit changes);
  Breakout launches on Space and the ball breaks a brick. Pong also loads
  letterboxed in a viewport of another shape and from under a sub-path, and
  shows a message on the page without WebGPU or without its bundle.
- `client.test.ts`: `probe/`, a page on `mycelium-client` alone (laid out
  as a game repository so that it exports the same way), for what
  the games do not use: the mouse and controller bindings (a controller is
  stood in for at the Gamepad API), and `capture_async`, whose PNG is
  checked against the squares the probe draws.

The screenshots each check passed or failed on are left in `shots/`.
