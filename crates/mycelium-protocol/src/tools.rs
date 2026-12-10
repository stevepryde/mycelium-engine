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
            "Read the human's live Director/God-Mode context: active mode, camera chunk/pose, current tick, active @pin anchors (with EntityId, surface normal, Lineage source file/procgen stage, walkability, and thumbnail), @zone volumes, @clip rewind bookmarks, and uncommitted #[tune] values.",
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
                "limit": { "type": "integer", "minimum": 1, "default": 100 }
            }),
            &[],
        ),
        tool(
            "inspect_entity",
            "Inspect one entity by raw u64 EntityId or @pin name: all reflected component values, parent/children, flags, world transform, and Lineage.",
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
                "since_tick": { "type": "integer" },
                "limit": { "type": "integer", "minimum": 1, "default": 50 }
            }),
            &[],
        ),
        tool(
            "spatial_query",
            "Execute raycast3d, cast_sphere3d, ground_under, overlap_sphere, or nav_path spatial queries against the live or forked world.",
            json!({
                "target": { "type": "string" },
                "kind": { "type": "string", "enum": ["raycast3d", "cast_sphere3d", "ground_under", "overlap_sphere", "nav_path"] },
                "params": { "type": "object" }
            }),
            &["kind", "params"],
        ),
        tool(
            "patch_world",
            "Apply ephemeral runtime mutations (spawn, despawn, set_component, teleport, pause, resume) to test hypotheses without modifying files.",
            json!({
                "target": { "type": "string" },
                "op": { "type": "string", "enum": ["spawn", "despawn", "set_component", "teleport", "pause", "resume"] },
                "entity": { "type": "integer" },
                "component": { "type": "string" },
                "fields": { "type": "object" },
                "prefab": { "type": "string" }
            }),
            &["op"],
        ),
        tool(
            "observe_view",
            "Render the independent offscreen AgentView camera without disturbing PlayerView/DirectorView, returning RGB, annotated @id overlay, depth, normal, or segmentation PNGs.",
            json!({
                "eye": { "type": "array", "items": { "type": "number" } },
                "look_at": { "type": "array", "items": { "type": "number" } },
                "pin": { "type": "string" },
                "preset": { "type": "string", "enum": ["single", "turntable_4", "ortho_top_map"] },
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
                "x": { "type": "integer", "minimum": 0 },
                "y": { "type": "integer", "minimum": 0 },
                "view": { "type": "string", "enum": ["agent", "director"], "default": "agent" }
            }),
            &["x", "y"],
        ),
        tool(
            "audit_region",
            "Run automated deterministic spatial, NavMesh, lighting, and GPU performance lints over a @zone, sphere, or chunk range (detecting floating props, solid penetrations, coplanar z-fighting, disconnected NavMesh islands, and exposure extremes).",
            json!({
                "target": { "type": "string" },
                "zone": { "type": "string" },
                "center_chunk": { "type": "array", "items": { "type": "integer" } },
                "radius_chunks": { "type": "integer", "default": 1 }
            }),
            &[],
        ),
        tool(
            "capture_clip",
            "Step a live or forked world at fixed virtual dt and record an offscreen MP4/WebM video + keyframe contact sheet PNG + offline spatial PCM AudioTelemetry.",
            json!({
                "target": { "type": "string" },
                "duration_ticks": { "type": "integer", "minimum": 1, "maximum": 3600 },
                "fps": { "type": "integer", "enum": [30, 60], "default": 30 },
                "include_audio": { "type": "boolean", "default": true },
                "probe": { "type": "string" }
            }),
            &["duration_ticks"],
        ),
        tool(
            "fork_world",
            "Clone the live world (or a rewind tick / @clip / fresh seed) via <1 ms 64 KiB CoW pages into an isolated headless background fork.",
            json!({
                "from": { "type": "string", "default": "live", "description": "`live`, `rewind:<ticks_ago>`, `clip:<name>`, or `fresh_seed:<u64>`." },
                "name": { "type": "string" }
            }),
            &[],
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
            "Execute a zero-compile 60 Hz tactical action sequence (Teleport, MoveTo, LookAt, HoldAction, TapAction, Interact, WaitTicks, WaitUntil, Assert) with optional watchpoints.",
            json!({
                "target": { "type": "string" },
                "steps": { "type": "array", "items": { "type": "object" } },
                "watchpoints": { "type": "array", "items": { "type": "object" } }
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
