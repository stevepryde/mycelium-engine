# mycelium-dev

The dev host: a game project's single MCP endpoint. It builds and supervises the game's
processes and forwards game-side tools to them over the control channel. A game repository's
dev shell is one line:

```rust
fn main() -> std::io::Result<()> {
    mycelium_dev::run(".") // the project root, holding myce.ron
}
```

It runs until Ctrl-C and kills the processes it started on exit.

## `myce.ron`

```ron
(
    // Loopback port of the MCP endpoint, fixed per project.
    mcp_port: 7801,
    // Processes the dev host can start, by role name.
    roles: {
        "standalone": (package: "client"),
    },
)
```

Each role is built with `cargo build -p <package> --features editor` in the project root
and its executable is run from the project root. A role may also give `args: [..]`, passed to
the executable (the template's client takes none), and `bin: Some("name")`, which picks the
binary when a package has several.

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
| `list_processes` | Roles from `myce.ron`, and every process: id, role, running or exited, pid, connected |
| `start_process` | Build a role and start a new process (`role`); returns once it has connected, or after 10 s |
| `stop_process` | Kill a process; its logs stay readable |
| `restart_process` | Stop, rebuild and start again under the same id |
| `rebuild` | Build one role or all, returning compiler errors |
| `read_logs` | Captured stdout/stderr, game logs and diagnostics (`tail`, default 200; `errors_only`): a diagnostic is one `error <file>:<line>: <message>` or `warning ...` line, a print `[info] ...` |
| `read_guide` | The engine's agent guides by `topic`: `overview` (default), `world`, `builtins`, `workflow`, embedded at build time from `docs/guide/` |

The server's MCP instructions tell an agent to read the `overview` guide first.

Game-side tools, forwarded to a process (declared in `mycelium-protocol`, listed even with no
game running): `screenshot`, `query_entities`, `inspect_entity`, `scene_info`, `performance`,
`read_trace`, `pause`, `resume`, `step`, `inject_input`, `eval`, `load_scene`, `spawn_prefab`,
`snapshot_world`, `restore_world`, `run_tests`, `describe_game`, `reload_status`. Their
arguments are in `mycelium-protocol`'s catalogue and the `workflow` guide.

Every tool that targets a process takes an optional `process` id; it defaults to the only
process, or the only running one. A process that has exited, has not connected, or does not
implement the tool gives an error result saying so.

## Process environment

The dev host sets `MYCELIUM_CONTROL_URL` (the `ws://127.0.0.1:<port>` control channel) and
`MYCELIUM_PROCESS_ID` on every process it starts. A process whose protocol or engine version
differs from the dev host's is refused.

## File changes

The dev host sends every connected process a `files_changed` notice listing the files under
`game/` that were created, modified or deleted since the last notice, judged by modification
time and size against what it last saw (names starting with `.` are skipped). It looks when the
file watcher reports activity (debounced by 100 ms) and again before forwarding every game-side
tool call, on the same channel as the call: a call made right after an edit reaches the game
behind the notice of that edit, however late the watcher is.
