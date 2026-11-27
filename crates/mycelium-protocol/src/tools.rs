//! Catalogue of game-side MCP tools: implemented inside a game process and forwarded to it by
//! the dev host. Declared here so the dev host can list them with no game running.

use serde_json::{Value, json};

/// An MCP tool definition.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the tool's arguments (an `object` schema).
    pub input_schema: Value,
}

fn tool(
    name: &'static str,
    description: &'static str,
    properties: Value,
    required: &[&str],
) -> ToolDef {
    ToolDef {
        name,
        description,
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
    }
}

/// Every tool a game process may implement. Each process answers the ones it does not
/// handle with [`crate::ToolOutcome::NotImplemented`].
pub fn game_tools() -> Vec<ToolDef> {
    vec![
        // Observe
        tool(
            "screenshot",
            "Capture the game's canvas as a PNG image, drawn after every edit and call made before this one. A server has no window: call it on a client.",
            json!({}),
            &[],
        ),
        tool(
            "query_entities",
            "List entities in the live world (id, name, visible, enabled, persistent, prefab, parent, component names, behaviours), optionally filtered by component, prefab, or name.",
            json!({
                "component": { "type": "string", "description": "Only entities with this component." },
                "prefab": { "type": "string", "description": "Only entities built from a prefab whose name contains this text." },
                "name": { "type": "string", "description": "Only entities whose authored name contains this text." },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum entities to return (default 100)." }
            }),
            &[],
        ),
        tool(
            "inspect_entity",
            "Read one entity: its components and their values, its parent, children and behaviours, its world transform and, for 3D placement, its world position and matrix (four columns).",
            json!({ "entity": { "type": "integer", "minimum": 1, "description": "Entity id." } }),
            &["entity"],
        ),
        tool(
            "scene_info",
            "Read the process's role (standalone, server or client), its players, on a client its connection to the server, the loaded scene, the active 3D camera entity (lowest id), the root entity, the tick, whether paused, and every prefab (any prefab can be loaded as a scene).",
            json!({}),
            &[],
        ),
        tool(
            "performance",
            "Read recent performance figures: tick, step times, entity count and, unless the process is a server, fps and frame times.",
            json!({}),
            &[],
        ),
        tool(
            "read_trace",
            "Read the recent events, oldest first: each with its cause, the handlers that ran for it, the fields each changed (old to new), and what each spawned, removed or sent. Use it to find which handler changed a field, or what happened to an entity. A `tick` handler that did nothing is not in it.",
            json!({
                "entity": { "type": "integer", "minimum": 1, "description": "Only events sent to this entity or with a handler that touched it, and only those handlers." },
                "event": { "type": "string", "description": "Only events of this name." },
                "exclude": { "type": "array", "items": { "type": "string" }, "description": "Leave out events of these names: `[\"tick\"]` when a handler changes something every step." },
                "changed": { "type": "string", "description": "Only handlers that changed this component, or `component.field`." },
                "limit": { "type": "integer", "minimum": 1, "description": "How many of the most recent matching events to return (default 20)." }
            }),
            &[],
        ),
        tool(
            "list_exports",
            "Read live exported variables, grouped by behaviour and variable name, in this game process. See describe_game for types and defaults.",
            json!({}),
            &[],
        ),
        tool(
            "set_export",
            "Set a behaviour's exported variable immediately in this process, including while paused. Pass its value as JSON. The edit survives hot reload.",
            json!({
                "behaviour": { "type": "string" },
                "name": { "type": "string" },
                "value": { "description": "Value matching the export's declared type." }
            }),
            &["behaviour", "name", "value"],
        ),
        // Control
        tool(
            "pause",
            "Pause the simulation. A client refuses it: call it on the server.",
            json!({}),
            &[],
        ),
        tool(
            "resume",
            "Resume the simulation, and give real input back if `block_real_input` blocked it. A client refuses it: call it on the server.",
            json!({}),
            &[],
        ),
        tool(
            "step",
            "Pause the simulation if it is running, then advance it by a number of fixed ticks, spread over frames so the window keeps drawing. Answers once every tick has run, leaving it paused. Calls made meanwhile wait behind it. A client refuses it: call it on the server.",
            json!({ "ticks": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "Ticks to advance (default 1)." } }),
            &[],
        ),
        tool(
            "play_script",
            "Pause the simulation if running, then run up to `ticks` fixed steps while executing a Nybl controller script before each step to read the live world and choose input actions (`set_action`), spread over frames so the window keeps drawing. Supports calling `stop(value?)` to end early. Leaves the game paused when done. Refused on a client (call on standalone or server).",
            json!({
                "code": {
                    "type": "string",
                    "description": "Nybl code run before each tick. Has the read-only behaviour host API (plus `print`), `set_action(action, held, value?, player?)`, and `stop(value?)`, with `step` (0-based integer index of the tick within this run) in scope."
                },
                "ticks": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Maximum ticks to run."
                }
            }),
            &["code", "ticks"],
        ),
        tool(
            "inject_input",
            "Drive a declared input action as if a player did. `press` holds it until `release`; `tap` holds it for the next tick only, even while paused. On a client it is that client's player on the server. A server has no input devices: call it on a client.",
            json!({
                "action": { "type": "string", "description": "Input action name from game.ron." },
                "state": { "type": "string", "enum": ["press", "release", "tap"], "description": "Default tap." }
            }),
            &["action"],
        ),
        tool(
            "block_real_input",
            "Ignore the real keyboard, mouse and controllers, so only `inject_input` drives the game, until called with `blocked: false` or `resume`. A client refuses `resume`: there only `blocked: false` gives them back.",
            json!({ "blocked": { "type": "boolean", "description": "Default true; false gives real input back." } }),
            &[],
        ),
        tool(
            "eval",
            "Evaluate a Nybl snippet against the live world, with the behaviour host API but no `me`. Returns its last expression's value as JSON and what it printed. Its requests (set, spawn, send, ...) are carried out when it ends; a snippet that fails changes nothing. Changes made this way are not saved to files. On a client it reads the copy of the server's world and may change only what is not replicated.",
            json!({ "code": { "type": "string", "description": "Nybl source, e.g. `get(root(), \"score\")`." } }),
            &["code"],
        ),
        tool(
            "load_scene",
            "Load a scene, replacing the current one. A client refuses it: call it on the server.",
            json!({ "scene": { "type": "string", "description": "Name of the scene's prefab." } }),
            &["scene"],
        ),
        tool(
            "spawn_prefab",
            "Spawn a single prefab into the current scene and return its entity id. A client refuses it: call it on the server.",
            json!({
                "prefab": { "type": "string", "description": "Prefab name." },
                "x": { "type": "number", "description": "Position relative to the scene; default the prefab's." },
                "y": { "type": "number", "description": "Position relative to the scene; default the prefab's." },
                "z": { "type": "number", "description": "Depth in metres relative to the scene. Positions use transform3d when the prefab has it or z is supplied. Omitted axes keep their authored values." }
            }),
            &["prefab"],
        ),
        // Isolate
        tool(
            "snapshot_world",
            "Save the whole world state in the game process under a name; several are kept (the oldest beyond 16 are dropped). Lost when the process exits.",
            json!({ "name": { "type": "string", "description": "Snapshot name; default s1, s2, ... A name in use is replaced." } }),
            &[],
        ),
        tool(
            "restore_world",
            "Put the world back to a snapshot from snapshot_world. Content stays as now loaded, so restoring after a script edit replays the situation with the new script. When a declared component, event or behaviour export has changed shape since the snapshot, compatible saved fields are kept, removed ones are dropped, and added or type-changed ones take the current prefab-authored value or declared default. Refused, leaving the world unchanged, when the snapshot names a component, event, behaviour, input action or pending scene that is not loaded. A server keeps its players and what they hold through a restore, and refuses a snapshot taken with other players than are joined now. A client refuses it: call it on the server.",
            json!({ "snapshot": { "type": "string", "description": "Snapshot name; default the latest." } }),
            &[],
        ),
        tool(
            "run_tests",
            "Run the game's tests (`<name>.test.nybl`) headless, each in a fresh world from the content on disk, and report each test with file, line, and for a failure the message, expected and actual.",
            json!({ "filter": { "type": "string", "description": "Only tests whose name (`file::test_fn`) contains this text." } }),
            &[],
        ),
        // Reference
        tool(
            "describe_game",
            "Read what the running game declares: settings, input actions, components (fields, types, defaults, and `replicated` on one a server sends to its clients), events, asks, prefabs, behaviours with their side (authority, presentation or any) and wiring (handled events, what each handler sends, asks answered and put), modules, event cycles, and the script host API, test API, and play_script API.",
            json!({}),
            &[],
        ),
        tool(
            "reload_status",
            "Check a file edit: what the last hot reload loaded, which game.ron settings it applied or need a restart, every content file that currently fails to load (file:line: why; its last good version keeps running), and the latest runtime errors and warnings.",
            json!({}),
            &[],
        ),
    ]
}
