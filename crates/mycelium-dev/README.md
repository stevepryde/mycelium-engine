# mycelium-dev

The dev host: a game project's single MCP endpoint. It builds and supervises the game's
processes, forwards game-side tools to them over the control channel and exports releases. A
game repository's dev shell is one call:

```rust
fn main() -> std::process::ExitCode {
    // The project root, holding myce.ron, and the shell's arguments.
    mycelium_dev::main(".", std::env::args().skip(1))
}
```

With no arguments it runs the dev host until Ctrl-C and kills the processes it started on
exit. With `export <target>` it exports (see below), prints the output directory and each file
with its size, and exits; `myce export <target>` runs this. `mycelium_dev::run(root)` is the
dev host alone.

## `myce.ron`

```ron
(
    // Loopback port of the MCP endpoint, fixed per project.
    mcp_port: 7801,
    // Processes the dev host can start, by role name.
    roles: {
        "standalone": (package: "client"),
        // The server and its clients agree on the game port.
        "server": (package: "server", args: ["--port", "8801"]),
        "client": (package: "client", args: ["--connect", "127.0.0.1:8801"]),
        // The client shell in a browser page: alone, and joining the same server.
        "web": (package: "client", browser: true),
        "web-client": (package: "client", browser: true, args: ["--connect", "127.0.0.1:8801"]),
    },
)
```

Each role is built with `cargo build -p <package> --features editor` in the project root
and its executable is run from the project root with the role's `args`. A role may also give
`bin: Some("name")`, which picks the binary when a package has several. `myce new` writes the
five roles above, with the game port 1000 above the MCP port.

A role with `browser: true` (default `false`) runs in a browser page instead (see
[Pages](#pages)). Its `args` must be `--name value` pairs, which become query pairs in the page
address (`--connect 127.0.0.1:8801` gives `connect=127.0.0.1:8801`); `start_process` refuses
anything else with an error saying so.

## Connecting an agent

MCP over streamable HTTP at `http://127.0.0.1:<mcp_port>/mcp`, loopback only, no
authentication. Several sessions may be open at once and all see the same processes. Requests
carrying a browser `Origin` header are rejected.

For example, in Codex `config.toml`:

```toml
[mcp_servers.game]
url = "http://127.0.0.1:7801/mcp"
```

or `claude mcp add --transport http game http://127.0.0.1:7801/mcp`.

## Tools

Lifecycle, run by the dev host:

| Tool | Does |
| --- | --- |
| `list_processes` | Roles from `myce.ron`, and every process: id (`<role>-<n>` or custom `name`), role, running or exited, pid, connected, a native process's `data_dir`, and a page's `url` |
| `start_process` | Build a role and start a new process (`role`, optional `name`), beside any already running, or open a new page; reusing an exited process's `name` starts a fresh run with its durable `data_dir`; returns once it has connected, or after 10 s |
| `stop_process` | Kill a process, or stop a page; its logs stay readable |
| `restart_process` | Stop, rebuild and start again under the same id; a page reloads in its tab |
| `rebuild` | Build one role or all, returning compiler errors |
| `read_logs` | Captured stdout/stderr (a page has none), game logs and diagnostics (`tail`, default 200; `errors_only`): a diagnostic is one `error <file>:<line>: <message>` or `warning ...` line, a print `[info] ...` |
| `export` | Export for one `target`, `native`, `macos-app`, `web` or `server` (see below); returns the output directory and every file with its size, or the compiler's errors |
| `read_guide` | The engine's agent guides by `topic`: `overview` (default), `world`, `builtins`, `3d`, `audio`, `workflow`, `multiplayer`, embedded at build time from `docs/guide/` |

The server's MCP instructions tell an agent to read the `overview` guide first.

Game-side tools, forwarded to a process (declared in `mycelium-protocol`, listed even with no
game running): `screenshot`, `query_entities`, `inspect_entity`, `scene_info`, `performance`,
`read_trace`, `pause`, `resume`, `step`, `inject_input`, `block_real_input`, `eval`,
`load_scene`, `spawn_prefab`, `snapshot_world`, `restore_world`, `run_tests`, `describe_game`,
`reload_status`, `list_exports`, `set_export`. Their
arguments are in `mycelium-protocol`'s catalogue and the `workflow` guide.

Every tool that targets a process takes an optional `process` id; it defaults to the only
process, or the only running one, and with several running the error names them. A process
that has exited, has not connected, or does not implement the tool gives an error result
saying so. A server refuses the tools that need a window or input, a client those that change
the server's world; the engine's message comes back as the error (`mycelium-engine`'s README
lists them).

## Export

Export builds one target and nothing else: no tests or other checks. Each writes
`export/<target>/` under the project root, replacing the previous export only once it has
succeeded: a failed export returns the error (for a failed build, cargo's last 200 lines) and
leaves the previous one as it was. `export/` belongs in the game's `.gitignore`.

- `native`: `cargo build --release -p <package>` of the `standalone` role, without the
  `editor` feature and with symbols stripped. `export/native/` holds the executable, named
  after the project directory (`pong` for `examples/pong`), and `game.bundle` beside it. The
  executable reads the bundle and needs nothing else from the project.
- `macos-app` (macOS only): builds the `standalone` role as `native` does and writes
  `export/macos-app/<Title>.app/` with `Contents/Info.plist`, the executable in
  `Contents/MacOS/`, and `game.bundle` in `Contents/Resources/game.bundle` (no symlink in
  `Contents/MacOS/`, so ad-hoc or Developer ID `codesign --verify --deep --strict` succeeds).
  If `icon.icns` exists in the project root or `game/icon.icns`, it is copied to
  `Contents/Resources/icon.icns` and wired via `CFBundleIconFile`.
- `web`: the same package built for `wasm32-unknown-unknown`
  (`rustup target add wasm32-unknown-unknown` once), with LTO at `opt-level = "s"`.
  `export/web/` holds `index.html`, `game.js` (the JS glue), `game_bg.wasm` (about 1.8 MB,
  700 KB gzipped) and `game.bundle`; host it as static files, under any path. The glue is
  generated in process by `wasm-bindgen-cli-support`, which the game's `Cargo.lock` holds at
  the version of the `wasm-bindgen` the game links, so no `wasm-bindgen` command is needed.
  The first web export builds the engine for the browser, about half a minute on a
  10-core machine; later ones take seconds.
- `server`: the `server` role's package, built as `native` is (release, without `editor`,
  symbols stripped). `export/server/` holds the executable, `<project>-server`, and
  `game.bundle`. The server shell's engine feature is `server`, so the build has neither wgpu
  nor winit and runs with no GPU or window. A project with no `server` role gets an error
  saying so.

Each target's release settings come from export (cargo `--config`), not from the game's
`Cargo.toml`: cargo profiles are not per target, and stripping symbols breaks the web build.

`game.bundle` is `mycelium_core::pack_bundle` of `game/`, leaving out `*.test.nybl` files and
names starting with `.`.

## Process environment

The dev host sets `MYCELIUM_CONTROL_URL` (the `ws://127.0.0.1:<port>` control channel),
`MYCELIUM_PROCESS_ID`, and `MYCELIUM_DATA_DIR` on every native process it starts; a page gets
the control URL and process id in its address (see [Pages](#pages)) and has no local data
directory. `MYCELIUM_DATA_DIR` points to `<project_root>/.mycelium/data/<id>/`, created by the
host and kept across `restart_process` and stop/re-start under the same `name`. Shells can read
it via `mycelium_engine::dev_data_dir()`, and `.mycelium/` belongs in `.gitignore`. A process
whose protocol or engine version differs from the dev host's is refused.

## Pages

A browser role's process is a page: the dev host builds it, serves it, opens it and sends it
the game's files, but never spawns or kills it.

- **Build.** `cargo build -p <package> --features editor --target wasm32-unknown-unknown` in
  the dev profile, with the JS glue generated in process as for the web export, keeping
  function names for stack traces. `index.html` (the export's page, titled from `game.ron`),
  `game.js`, `game_bg.wasm` and any `snippets/` are written to
  `<target>/wasm32-unknown-unknown/debug/mycelium-dev/<role>/` under cargo's target directory,
  replacing the previous build. `start_process`, `restart_process` and `rebuild` all build it.
- **Web listener.** A loopback HTTP listener on a port of its own (`DevHost::web_addr`),
  apart from the MCP endpoint and the control channel, serves each built browser role under
  `/<role>/`: only `.html`, `.js` and `.wasm` files of that build, with `Cache-Control:
  no-store`, and nothing outside it.
- **Address.** `http://127.0.0.1:<web port>/<role>/?process=<id>&control=<control URL>`
  followed by the role's query pairs, every value percent-encoded, e.g.
  `http://127.0.0.1:52001/web-client/?process=web-client-1&control=ws%3A%2F%2F127.0.0.1%3A52000&connect=127.0.0.1%3A8801`.
  It is the status's `url`.
- **Opening it.** With the program the `BROWSER` environment variable names (the address as
  its only argument), or when it is unset the platform's opener (`open` on macOS, `cmd /C
  start` on Windows, `xdg-open` elsewhere), or not at all when it is `none`. Failing to open is
  noted in the process's log, not an error; anyone may open the `url`. Headless runs set
  `BROWSER=none` and open the address themselves.
- **Lifecycle.** A page has no pid (`"pid": null`). It is `running` from `start_process` until
  `stop_process`, which marks it exited (`"exit": "stopped"`) and closes its tab's control
  channel with the reason `the dev host stopped this page`; `connected` says whether a tab
  has it open now. A tab reloaded or opened again at the address attaches again under the
  same id, and a second tab replaces the first, whose channel closes with the reason `this
  page was opened in another tab`. The page shows the reason after `Stopped: `.
  `restart_process` rebuilds and sends an attached tab `restart`, so it loads
  itself again, or opens the page when no tab is attached, then waits for the new
  connection. A tool forwarded to a page with no tab open is an error that gives the address.
  Its log is what the page sends plus the dev host's `[host]` lines.
- **Files.** A page cannot read the project, so on attaching it gets `welcome`, then one
  `content` message with every file under `game/` (tests included, names starting with `.`
  left out), base64 encoded; and each `files_changed` notice to it follows a `content` with the
  same paths, carrying their new bytes, or none for a file that is gone. A file the host
  cannot read is left out and noted in the page's log, so the page keeps the version it has.
  Native processes get neither `content` nor `restart`.
- **Origin.** Any page in a browser may open a WebSocket to loopback, so a control
  connection carrying an `Origin` header is refused at the handshake (HTTP 403) unless it is
  the web listener's own, `http://127.0.0.1:<web port>`. A connection without one, from a
  native process, is accepted as before. A page's hello names a running browser process and
  has no pid.

## File changes

The dev host sends every connected process a `files_changed` notice listing the files under
`game/` that were created, modified or deleted since the last notice, judged by modification
time and size against what it last saw (names starting with `.` are skipped). It looks when the
file watcher reports activity (debounced by 100 ms) and again before forwarding every game-side
tool call, on the same channel as the call: a call made right after an edit reaches the game
behind the notice of that edit, however late the watcher is.
