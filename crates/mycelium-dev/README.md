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
        "standalone": (package: "client", args: ["--role", "standalone"]),
        "client": (package: "client", args: ["--role", "client"]),
        "server": (package: "server"),
    },
)
```

Each role is built with `cargo build -p <package> --features editor` in the project root
and its executable is run with `args`, from the project root. `bin: Some("name")` picks the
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
| `start_process` | Build a role and start a new process (`role`); returns once it has connected |
| `stop_process` | Kill a process |
| `restart_process` | Stop, rebuild and start again under the same id |
| `rebuild` | Build one role or all, returning compiler errors |
| `read_logs` | Captured stdout/stderr, game logs and diagnostics (`tail`, `errors_only`) |

Game-side tools, forwarded to a process (declared in `mycelium-protocol`, listed even with no
game running): `screenshot`, `query_entities`, `inspect_entity`, `scene_info`, `performance`,
`read_trace`, `pause`, `resume`, `step`, `inject_input`, `eval`, `load_scene`, `spawn_prefab`,
`snapshot_world`, `restore_world`, `run_tests`, `describe_game`.

Every tool that targets a process takes an optional `process` id; it defaults to the only
process, or the only running one. A process that has exited, has not connected, or does not
implement the tool gives an error result saying so.

## Process environment

The dev host sets `MYCELIUM_CONTROL_URL` (the `ws://127.0.0.1:<port>` control channel) and
`MYCELIUM_PROCESS_ID` on every process it starts. It watches `game/` and sends every connected
process a debounced `files_changed` notice. A process whose protocol or engine version differs
from the dev host's is refused.
