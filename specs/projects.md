# Game projects

How a game relates to the engine, from an empty repository to a shipped
build.

One repository holds one game. It links the engine as a pinned Cargo
dependency through thin shell binaries, and everything that makes it that
game lives in one content directory ([D-1](decisions.md)).

```text
my-game/
  Cargo.toml        workspace; Cargo.lock pins the engine revision
  shells/
    client/         native and browser binary: client or standalone
    server/         headless server binary
    dev/            runs the pinned dev host
  game/             the game; everything here hot reloads
    game.ron        settings: title, start scene, tick rate, input actions
    paddle/         one folder per feature: its behaviour, components,
    ball/             events, asks, prefab, assets and tests
    shared/         modules used by several features
  AGENTS.md         how an agent works on this game
```

The [world model](world.md) defines what goes in `game/`. Names inside it are
provisional.

## Requirements

- **PROJ-1** One repository holds one game. An engine process never manages
  more than one project.
- **PROJ-2** A game depends on the engine as a Cargo dependency pinned by its
  `Cargo.lock`: a Git revision by default, or a path to a sibling checkout
  while the engine changes alongside the game. The engine is not copied in.
- **PROJ-3** A shell names the content directory and starts the engine in a
  role. It holds no game logic.
- **PROJ-4** Everything under `game/` must hot reload
  ([AUTH-6](authoring.md)). Anything that needs a Rust rebuild lives outside
  it.
- **PROJ-5** A game may register its own Rust host functions as an escape
  hatch, for work Nybl is too slow for or cannot reach. They need a rebuild
  and restart, which the dev host performs. The template has none
  ([D-7](decisions.md)).
- **PROJ-6** Shells forward an `editor` feature to the engine. The dev host
  builds with it; export builds without it ([ARCH-8](architecture.md)). Each
  shell names its role's engine feature, `client` or `server`
  ([D-42](decisions.md)).
- **PROJ-7** An editor build reads `game/` from disk, or in a browser from
  the dev host ([D-43](decisions.md)). A release build reads a
  packed bundle and must run with no project directory, Rust toolchain or dev
  host present. A build without `editor` reads `game.bundle` beside its
  executable when there is one, and the content directory otherwise.
- **PROJ-8** Export produces, for the selected target only: a native client
  executable, a statically hostable browser build, or a headless server
  executable, each with the game bundle beside it. One bundle format serves
  every target ([D-16](decisions.md)).
- **PROJ-9** Export is a dev host operation, so the agent can drive it, and
  must also run as a plain command without an agent: `myce export <target>`.
  It writes `export/<target>/` in the game repository and builds nothing but
  the selected target.
- **PROJ-10** The command is `myce`. `myce new` creates a game repository
  from a template kept in the engine repository; the result builds and runs
  an empty game with no further edits. Inside a game repository, `myce` runs
  that repository's dev shell, so the dev host always matches the pinned
  engine ([AUTH-5](authoring.md)).
- **PROJ-11** The engine carries agent-oriented guides for its own revision.
  The template's `AGENTS.md` points at them. Each engine release that requires
  game changes carries migration notes an agent can follow; there is no
  stability promise ([D-10](decisions.md)).

## Acceptance

- A new repository from `myce new` shows a window under the dev host.
- The exported build runs on a machine with no Rust toolchain and no project
  directory.
- The exported executable opens no control channel.

## Open questions

- Cross-compiling native targets from one machine.
