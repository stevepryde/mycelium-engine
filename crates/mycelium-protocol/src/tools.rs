//! Game-side MCP tool definitions (`AGT-3`..`AGT-12`).

use serde_json::{Value as Json, json};

#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Json,
}

fn tool(
    name: &'static str,
    description: &'static str,
    properties: Json,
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

/// Complete catalogue of MCP tools answered by a running game process (or its headless forks).
#[must_use]
pub fn game_tools() -> Vec<ToolDef> {
    vec![
        tool(
            "get_director_focus",
            "Read the human's live Director/God-Mode context: active mode, camera chunk/pose, current tick, active @pin anchors (with EntityId, surface normal, Lineage source file/procgen stage, walkability, and thumbnail), @zone volumes, @clip rewind bookmarks, persistent world annotations (including notes, rules and instructions), and uncommitted #[tune] values. Consult the relevant rules before changing an object.",
            json!({}),
            &[],
        ),
        tool(
            "describe_schemas",
            "List registered Component, Event, Tune resource, ProcGenStage, Probe, Prefab, and Region schemas with fields, byte sizes, defaults, and replication/prediction flags.",
            json!({
                "filter": { "type": "string", "description": "Optional substring filter on schema slug." }
            }),
            &[],
        ),
        tool(
            "present_tuners",
            "Open specific #[tune] fields in the human's in-game Director scrub drawer.",
            json!({
                "fields": { "type": "array", "items": { "type": "string" }, "description": "List of `slug.field` specifiers." }
            }),
            &["fields"],
        ),
        tool(
            "commit_tuners",
            "Write dirty live #[tune] values back to their owning .ron or .rs source spans.",
            json!({}),
            &[],
        ),
        tool(
            "query_entities",
            "Query live entities in the world or a fork, filtered by required/excluded component slugs, name, lineage substring, or proximity to a world position / @pin.",
            json!({
                "target": { "type": "string", "description": "Optional fork_id; defaults to live world." },
                "components": { "type": "array", "items": { "type": "string" } },
                "without": { "type": "array", "items": { "type": "string" } },
                "name": { "type": "string" },
                "lineage": { "type": "string" },
                "near": { "type": "object", "description": "Optional `{ \"pin\": \"@1\", \"radius\": 10.0 }` or `{ \"chunk\": [0,0,0], \"local\": [x,y,z], \"radius\": 10.0 }`." },
                "limit": { "type": "integer", "minimum": 1, "default": 100 }
            }),
            &[],
        ),
        tool(
            "inspect_entity",
            "Inspect one entity by raw u64 EntityId or @pin name: all reflected component values, parent/children, flags, world transform, velocity, AABB, Lineage, and recent causal trace entries.",
            json!({
                "target": { "type": "string" },
                "entity": { "type": "integer", "description": "Raw EntityId u64." },
                "pin": { "type": "string", "description": "Alternative @pin name such as `@1`." }
            }),
            &[],
        ),
        tool(
            "read_trace",
            "Read recent entries from the causal trace ring (spawns, despawns, emitted events, panics, and component mutations).",
            json!({
                "target": { "type": "string" },
                "entity": { "type": "integer" },
                "component": { "type": "string" },
                "event": { "type": "string" },
                "system": { "type": "string" },
                "kind": { "type": "string" },
                "since_tick": { "type": "integer" },
                "limit": { "type": "integer", "minimum": 1, "default": 50 }
            }),
            &[],
        ),
        tool(
            "spatial_query",
            "Execute single or batched raycast3d, cast_sphere3d, sweep_capsule, ground_under, overlap_sphere, nav_path, or line_of_sight spatial queries against the live or forked world.",
            json!({
                "target": { "type": "string" },
                "kind": { "type": "string", "enum": ["raycast3d", "cast_sphere3d", "sweep_capsule", "ground_under", "overlap_sphere", "nav_path", "line_of_sight"] },
                "params": { "type": "object" },
                "queries": { "type": "array", "items": { "type": "object" }, "description": "Optional batch list of `{ \"kind\": ..., \"params\": ... }` queries." }
            }),
            &[],
        ),
        tool(
            "patch_world",
            "Apply ephemeral runtime mutations (spawn, despawn, set_component, teleport, set_tuner, set_time_scale, pause, resume) to test hypotheses without modifying files.",
            json!({
                "target": { "type": "string" },
                "op": { "type": "string", "enum": ["spawn", "despawn", "set_component", "teleport", "set_tuner", "set_time_scale", "pause", "resume"] },
                "entity": { "type": "integer" },
                "component": { "type": "string" },
                "tuner": { "type": "string" },
                "fields": { "type": "object" },
                "prefab": { "type": "string" },
                "time_scale": { "type": "number" }
            }),
            &["op"],
        ),
        tool(
            "observe_view",
            "Render the independent offscreen AgentView camera without disturbing PlayerView/DirectorView, returning RGB, annotated @id overlay, depth, normal, or segmentation PNGs (single, turntable_4, ortho_top_map, or before_after).",
            json!({
                "target": { "type": "string" },
                "pose": { "type": "object" },
                "orbit": { "type": "object" },
                "eye": { "type": "array", "items": { "type": "number" } },
                "eye_chunk": { "type": "array", "items": { "type": "integer" } },
                "eye_local": { "type": "array", "items": { "type": "number" } },
                "look_at": { "type": "array", "items": { "type": "number" } },
                "look_at_chunk": { "type": "array", "items": { "type": "integer" } },
                "look_at_local": { "type": "array", "items": { "type": "number" } },
                "fov_y": { "type": "number" },
                "pin": { "type": "string" },
                "zone": { "type": "string" },
                "width": { "type": "integer", "minimum": 64, "maximum": 2048, "default": 384 },
                "height": { "type": "integer", "minimum": 64, "maximum": 2048, "default": 384 },
                "preset": { "type": "string", "enum": ["single", "turntable_4", "ortho_top_map", "before_after"] },
                "annotated": { "type": "boolean", "default": false },
                "include_hud": { "type": "boolean", "default": false },
                "channels": { "type": "array", "items": { "type": "string", "enum": ["rgb", "annotated", "depth", "normal", "segmentation"] } }
            }),
            &[],
        ),
        tool(
            "pick_pixel",
            "Resolve exact (EntityId, WorldPos, normal, material, Lineage) at pixel (x, y) of AgentView or DirectorView.",
            json!({
                "target": { "type": "string" },
                "x": { "type": "integer", "minimum": 0 },
                "y": { "type": "integer", "minimum": 0 },
                "width": { "type": "integer", "default": 384 },
                "height": { "type": "integer", "default": 384 },
                "view": { "type": "string", "enum": ["agent", "director"], "default": "agent" }
            }),
            &["x", "y"],
        ),
        tool(
            "audit_region",
            "Run automated deterministic spatial, NavMesh, lighting, and GPU performance lints over a @zone, sphere, or chunk range (detecting floating props, solid penetrations, coplanar z-fighting, disconnected NavMesh islands, and exposure extremes).",
            json!({
                "target": { "type": "string" },
                "bounds": { "description": "`\"@zone_1\"`, `{ \"center\": [x,y,z], \"radius\": r }`, or `{ \"chunks\": [[x0,y0,z0],[x1,y1,z1]] }`." },
                "zone": { "type": "string" },
                "center_chunk": { "type": "array", "items": { "type": "integer" } },
                "radius_chunks": { "type": "integer", "default": 1 }
            }),
            &[],
        ),
        tool(
            "capture_clip",
            "Record offscreen video, contact sheet and audio telemetry at fixed dt. Native requests run on a background snapshot by default. Target a fork to advance it, or explicitly target live to step the game on its main thread.",
            json!({
                "target": { "type": "string" },
                "camera": { "type": "object" },
                "width": { "type": "integer", "minimum": 64, "maximum": 1920, "default": 384 },
                "height": { "type": "integer", "minimum": 64, "maximum": 1080, "default": 216 },
                "duration_ticks": { "type": "integer", "minimum": 1, "maximum": 3600 },
                "fps": { "type": "integer", "default": 30 },
                "include_audio": { "type": "boolean", "default": true },
                "probe": { "type": "string" },
                "sequence": { "type": "array", "items": { "type": "object" } }
            }),
            &["duration_ticks"],
        ),
        tool(
            "fork_world",
            "Create an isolated temporary fork. Pass its fork_id as target to every test operation. Always call dispose_fork when finished. No merge or writeback. Forks expire after 5 idle minutes, disconnect, hot swap or a tool error.",
            json!({
                "from": { "type": "string", "default": "live", "description": "`live`, `director` (current inspected view), `tick:<tick>`, `rewind:<ticks_ago>`, `clip:<name>`, or `fresh_seed:<u64>`." },
                "name": { "type": "string" }
            }),
            &[],
        ),
        tool(
            "dispose_fork",
            "Destroy a temporary fork and discard all simulated changes. Never affects the live world.",
            json!({ "target": { "type": "string", "description": "The fork_id returned by fork_world." } }),
            &["target"],
        ),
        tool(
            "step_sim",
            "Advance the live world or a headless fork by `ticks` (1..=100000, running 100x-1000x real-time on forks), stopping early if any watchpoint predicate or panic triggers.",
            json!({
                "target": { "type": "string" },
                "ticks": { "type": "integer", "minimum": 1, "maximum": 100000, "default": 1 },
                "watchpoints": { "type": "array", "items": { "type": "object" } }
            }),
            &[],
        ),
        tool(
            "run_sequence",
            "Execute a zero-compile 60 Hz tactical action sequence (Teleport, MoveTo, LookAt, HoldAction, TapAction, Interact, WaitTicks, WaitUntil, Assert) with optional watchpoints and optional clip capture.",
            json!({
                "target": { "type": "string" },
                "steps": { "type": "array", "items": { "type": "object" } },
                "watchpoints": { "type": "array", "items": { "type": "object" } },
                "capture_clip": { "type": "boolean", "default": false }
            }),
            &["steps"],
        ),
        tool(
            "run_probe",
            "Run a compiled Rust ProbeDescriptor bot/scenario in `game-logic` up to `max_ticks` and return its ProbeOutcome.",
            json!({
                "target": { "type": "string" },
                "probe": { "type": "string" },
                "max_ticks": { "type": "integer", "minimum": 1, "maximum": 100000, "default": 600 }
            }),
            &["probe"],
        ),
        tool(
            "sim_batch",
            "Run a compiled Rust ProbeDescriptor across multiple seeds in parallel CoW headless forks for Monte Carlo balance/solvability verification.",
            json!({
                "probe": { "type": "string" },
                "seeds": { "type": "array", "items": { "type": "integer" } },
                "max_ticks": { "type": "integer", "minimum": 1, "maximum": 100000, "default": 1200 }
            }),
            &["probe", "seeds"],
        ),
        tool(
            "save_tape",
            "Save a deterministic .tape.ron input and BLAKE3 state-digest replay file from a @clip bookmark or fork history.",
            json!({
                "path": { "type": "string" },
                "from": { "type": "string", "default": "live" }
            }),
            &["path"],
        ),
        tool(
            "replay_tape",
            "Replay a .tape.ron file in an isolated headless fork and verify every BLAKE3 checkpoint digest.",
            json!({
                "path": { "type": "string" },
                "verify_digests": { "type": "boolean", "default": true }
            }),
            &["path"],
        ),
    ]
}
