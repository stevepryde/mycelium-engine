//! End-to-end Phase 1 integration tests for `mycelium-engine` (`ECS-8`..`ECS-12`, `HOT-1`..`HOT-4`, `AGT-3`..`AGT-12`).
#![cfg(feature = "dev")]

use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::{ToolContent, ToolOutcome};
use serde_json::{Value as Json, json};

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "energy_meter", replicated)]
#[repr(C)]
struct EnergyMeter {
    pub level: i32,
    pub rate: i32,
}

fn charge_system(ctx: &mut SystemCtx<'_>) {
    let boost = if ctx.action_held(0, "boost") { 2 } else { 1 };
    ctx.for_each_mut::<EnergyMeter>(|_id, meter| {
        meter.level += meter.rate * boost;
    });
}

fn reach_100_probe(ctx: &mut SystemCtx<'_>, tick: u64) -> Option<ProbeOutcome> {
    if tick == 1 {
        ctx.spawn().with(EnergyMeter { level: 0, rate: 10 });
    }
    let mut best = 0i32;
    ctx.for_each1::<EnergyMeter>(|_id, m| {
        if m.level > best {
            best = m.level;
        }
    });
    if best >= 100 {
        Some(ProbeOutcome {
            passed: true,
            ticks_run: tick,
            message: format!("reached energy {best} at tick {tick}"),
            metrics: json!({ "best": best, "seed_sample": ctx.random_u64() % 1000 }),
        })
    } else {
        None
    }
}

export_game!(
    components: [EnergyMeter],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("charge_system", charge_system)],
    procgen: [],
    probes: [ProbeDescriptor {
        slug: "reach_100",
        description: "Verify EnergyMeter charges to >= 100.",
        step_bot: reach_100_probe,
    }],
);

fn parse_tool_json(outcome: ToolOutcome) -> Json {
    match outcome {
        ToolOutcome::Ok { content } => match content.into_iter().next() {
            Some(ToolContent::Text { text }) => {
                serde_json::from_str(&text).expect("valid JSON tool response")
            }
            other => panic!("expected Text content, got {other:?}"),
        },
        other => panic!("expected ToolOutcome::Ok, got {other:?}"),
    }
}

#[test]
fn tools_fork_rewind_watchpoint_probe_batch_and_tape_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let manifest = RuntimeManifest {
        title: "Phase1Test".into(),
        tick_hz: 60,
        world_seed: 42,
        ..RuntimeManifest::default()
    };
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        manifest,
    )
    .expect("create runtime");

    // 1. describe_schemas
    let schemas =
        parse_tool_json(rt.handle_tool("describe_schemas", &json!({ "filter": "energy" })));
    assert_eq!(schemas["components"].as_array().unwrap().len(), 1);
    assert_eq!(schemas["components"][0]["slug"], "energy_meter");

    // 2. patch_world -> spawn an entity with EnergyMeter { level: 5, rate: 3 }
    let spawned = parse_tool_json(rt.handle_tool(
        "patch_world",
        &json!({
            "op": "spawn",
            "name": "reactor_alpha",
            "component": "energy_meter",
            "fields": { "level": 5, "rate": 3 }
        }),
    ));
    let entity_raw = spawned["spawned"].as_u64().unwrap();

    // 3. Step 20 ticks, hold "boost" at tick 20, step 20 more ticks
    let step1 = parse_tool_json(rt.handle_tool("step_sim", &json!({ "ticks": 20 })));
    assert_eq!(step1["tick"], 20);
    // At tick 20: level = 5 + 20 * 3 = 65
    let digest_at_20 = step1["blake3_digest"].as_str().unwrap().to_string();

    rt.set_player_action(0, "boost", true, 1.0);
    let step2 = parse_tool_json(rt.handle_tool("step_sim", &json!({ "ticks": 20 })));
    assert_eq!(step2["tick"], 40);
    // At tick 40: level = 65 + 20 * 6 = 185

    let inspected =
        parse_tool_json(rt.handle_tool("inspect_entity", &json!({ "entity": entity_raw })));
    assert_eq!(inspected["name"], "reactor_alpha");
    assert_eq!(inspected["components"]["energy_meter"]["level"], 185);

    // 4. Fork from rewind:20 (reconstructing exact tick 20!) and verify BLAKE3 digest matches!
    let rewound_fork = parse_tool_json(rt.handle_tool(
        "fork_world",
        &json!({ "from": "rewind:20", "name": "at_tick_20" }),
    ));
    assert_eq!(rewound_fork["tick"], 20);
    assert_eq!(rewound_fork["blake3_digest"], digest_at_20);

    // 5. Fork live and step with a watchpoint halting as soon as level >= 200
    let live_fork = parse_tool_json(
        rt.handle_tool("fork_world", &json!({ "from": "live", "name": "wp_test" })),
    );
    assert_eq!(live_fork["tick"], 40);

    let wp_run = parse_tool_json(rt.handle_tool(
        "step_sim",
        &json!({
            "target": "wp_test",
            "ticks": 1000,
            "watchpoints": [{
                "entity": entity_raw,
                "component": "energy_meter",
                "field": "level",
                "op": "ge",
                "value": 200
            }]
        }),
    ));
    assert_eq!(wp_run["status"], "watchpoint_triggered");
    // 185 + 6 + 6 + 6 = 203 in 3 ticks (tick 43)!
    assert_eq!(wp_run["ticks_run"], 3);
    assert_eq!(wp_run["tick"], 43);
    assert_eq!(wp_run["watchpoint"]["value"], 203);
    // Live world remained untouched at tick 40!
    assert_eq!(rt.world.tick(), 40);

    // 6. read_trace sees mutations
    let trace = parse_tool_json(rt.handle_tool(
        "read_trace",
        &json!({ "entity": entity_raw, "component": "energy_meter", "limit": 5 }),
    ));
    assert!(trace["count"].as_u64().unwrap() >= 1);

    // 7. run_probe & parallel sim_batch
    let probe_res = parse_tool_json(rt.handle_tool(
        "run_probe",
        &json!({ "probe": "reach_100", "max_ticks": 50 }),
    ));
    assert_eq!(probe_res["passed"], true);

    let batch_res = parse_tool_json(rt.handle_tool(
        "sim_batch",
        &json!({ "probe": "reach_100", "seeds": [1, 2, 3, 4], "max_ticks": 50 }),
    ));
    assert_eq!(batch_res["total_runs"], 4);
    assert_eq!(batch_res["passed"], 4);

    // 8. save_tape & replay_tape on a deterministic fresh seed
    let mut tape_rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest {
            world_seed: 777,
            tick_hz: 60,
            ..RuntimeManifest::default()
        },
    )
    .unwrap();
    tape_rt.set_player_action(0, "boost", true, 1.0);
    let _ = tape_rt.handle_tool("step_sim", &json!({ "ticks": 15 }));
    tape_rt.set_player_action(0, "boost", false, 0.0);
    let _ = tape_rt.handle_tool("step_sim", &json!({ "ticks": 15 }));

    let saved = parse_tool_json(tape_rt.handle_tool(
        "save_tape",
        &json!({ "path": "tapes/boost_check.tape.ron" }),
    ));
    assert_eq!(saved["total_ticks"], 30);

    let replayed = parse_tool_json(tape_rt.handle_tool(
        "replay_tape",
        &json!({ "path": "tapes/boost_check.tape.ron", "verify_digests": true }),
    ));
    assert_eq!(replayed["ticks_replayed"], 30);
    assert_eq!(replayed["checkpoints_verified"], 1);
    assert_eq!(
        replayed["final_blake3_digest"],
        tape_rt.world.state_digest().to_hex()
    );
}
