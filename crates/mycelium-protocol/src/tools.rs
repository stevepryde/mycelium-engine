//! Catalogue of game-side MCP tools: implemented inside a game process and forwarded to it by
//! the dev host. Declared here so the dev host can list them with no game running.
//!
//! Names and parameters are provisional and expected to change as the game-side handlers
//! are written.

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
            "Capture the current frame of the game window as a PNG image.",
            json!({}),
            &[],
        ),
        tool(
            "query_entities",
            "List entities in the live world (id, prefab, parent, component names), optionally only those with a component or built from a prefab.",
            json!({
                "component": { "type": "string", "description": "Only entities with this component." },
                "prefab": { "type": "string", "description": "Only entities built from a prefab whose name contains this text." },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum entities to return (default 100)." }
            }),
            &[],
        ),
        tool(
            "inspect_entity",
            "Read one entity: its components and their values, its parent and children, and its world transform.",
            json!({ "entity": { "type": "integer", "minimum": 1, "description": "Entity id." } }),
            &["entity"],
        ),
        tool(
            "scene_info",
            "Read the loaded scene and the scenes the game declares.",
            json!({}),
            &[],
        ),
        tool(
            "performance",
            "Read recent performance figures: tick and frame times, entity count.",
            json!({}),
            &[],
        ),
        tool(
            "read_trace",
            "Read the recent trace of events, the handlers that ran and what they changed.",
            json!({ "limit": { "type": "integer", "minimum": 1, "description": "Most recent entries to return (default 100)." } }),
            &[],
        ),
        // Control
        tool("pause", "Pause the simulation.", json!({}), &[]),
        tool("resume", "Resume the simulation.", json!({}), &[]),
        tool(
            "step",
            "Pause the simulation if it is running, then advance it by a number of fixed ticks.",
            json!({ "ticks": { "type": "integer", "minimum": 1, "maximum": 10000, "description": "Ticks to advance (default 1)." } }),
            &[],
        ),
        tool(
            "inject_input",
            "Drive a declared input action as if a player did. `press` holds it until `release`; `tap` holds it for the next tick only, even while paused.",
            json!({
                "action": { "type": "string", "description": "Input action name from game.ron." },
                "state": { "type": "string", "enum": ["press", "release", "tap"], "description": "Default tap." }
            }),
            &["action"],
        ),
        tool(
            "eval",
            "Evaluate Nybl source against the live world and return its result. Changes made this way are not saved (AUTH-1).",
            json!({ "code": { "type": "string" } }),
            &["code"],
        ),
        tool(
            "load_scene",
            "Load a scene, replacing the current one.",
            json!({ "scene": { "type": "string", "description": "Name of the scene's prefab." } }),
            &["scene"],
        ),
        tool(
            "spawn_prefab",
            "Spawn a single prefab into the current scene and return its entity id.",
            json!({
                "prefab": { "type": "string", "description": "Prefab name." },
                "x": { "type": "number", "description": "Position relative to the scene; default the prefab's." },
                "y": { "type": "number", "description": "Position relative to the scene; default the prefab's." }
            }),
            &["prefab"],
        ),
        // Isolate
        tool(
            "snapshot_world",
            "Save the live world state in memory and return a snapshot id.",
            json!({}),
            &[],
        ),
        tool(
            "restore_world",
            "Restore the world to a snapshot taken with snapshot_world.",
            json!({ "snapshot": { "type": "string" } }),
            &["snapshot"],
        ),
        tool(
            "run_tests",
            "Run the game's tests headless and report the results.",
            json!({ "filter": { "type": "string", "description": "Only tests whose name contains this text." } }),
            &[],
        ),
        // Reference
        tool(
            "describe_game",
            "Read the declared components, events, input actions and host API of the running game.",
            json!({}),
            &[],
        ),
    ]
}
