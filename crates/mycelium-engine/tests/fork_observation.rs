//! Agent observations must not share geometry between simulations.
#![cfg(all(feature = "dev", feature = "render-3d", not(target_arch = "wasm32")))]

use mycelium_api::TerrainSample;
use mycelium_api::prelude::*;
use mycelium_director::sgl_2d::assets::Texture;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_protocol::{ReplayTape, ToolContent, ToolOutcome};
use mycelium_render::RenderBridge;
use serde_json::{Value as Json, json};

fn terrain(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    if ctx.chunk.y == 0 && ctx.world_seed == 1 {
        out.height_grid_resolution = 9;
        out.height_samples = vec![
            TerrainSample {
                height: 0.0,
                material_id: 1
            };
            81
        ];
    }
}

export_game!(
    components: [], events: [], tuners: [], systems: [],
    procgen: [ProcGenDescriptor { slug: "terrain", priority: 0, generate: terrain }],
    probes: [],
);

fn capture(
    rt: &mut EngineRuntime,
    bridge: &mut RenderBridge,
    target: &str,
    preset: &str,
) -> [Vec<u8>; 2] {
    let outcome = rt.handle_tool_with_bridge(
        "observe_view",
        &json!({
            "target":target, "preset":preset, "eye":[16,8,20], "look_at":[16,0,16],
            "width":96, "height":64, "channels":["rgb","depth"]
        }),
        Some(bridge),
    );
    let ToolOutcome::Ok { ref content } = outcome else {
        panic!("{outcome:?}")
    };
    let ToolContent::Text { text } = &content[0] else {
        panic!("missing file paths")
    };
    let meta: Json = serde_json::from_str(text).unwrap();
    ["rgb", "depth"].map(|ch| {
        Texture::load(std::path::Path::new(meta["files"][ch].as_str().unwrap()))
            .unwrap()
            .rgba
    })
}

#[test]
fn before_after_uses_live_terrain_even_during_a_tape_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().into(),
        RuntimeManifest {
            world_seed: 1,
            sim_radius: 1,
            render_radius: 1,
            ..Default::default()
        },
    )
    .unwrap();
    rt.flush_deterministic_streaming_anchors();
    let Ok(mut bridge) = RenderBridge::new_headless(96, 64, 32.0) else {
        eprintln!("No GPU adapter for offscreen observations");
        return;
    };
    rt.configure_render_bridge(&mut bridge);
    let live = capture(&mut rt, &mut bridge, "live", "single");
    let _ = rt.handle_tool("fork_world", &json!({"from":"fresh_seed:2","name":"empty"}));
    let empty = capture(&mut rt, &mut bridge, "empty", "single");

    let tape = ReplayTape {
        name: "empty".into(),
        world_seed: 2,
        tick_hz: 60,
        start_tick: 0,
        total_ticks: 1,
        inputs: vec![],
        aims: vec![],
        presentation: vec![],
        checkpoints: vec![],
    };
    std::fs::write(
        tmp.path().join("empty.tape.ron"),
        tape.to_ron_pretty().unwrap(),
    )
    .unwrap();
    rt.review_tape("empty.tape.ron", 0, 1).unwrap();
    rt.sync_chunks_to_render_bridge(&mut bridge).unwrap();
    let preview_meshes = bridge.chunks.resident_count();
    let comparison = capture(&mut rt, &mut bridge, "empty", "before_after");
    let current = capture(&mut rt, &mut bridge, "live", "single");
    assert!(rt.reviewing_tape());
    assert_eq!(bridge.chunks.resident_count(), preview_meshes);

    for ch in 0..2 {
        // Skip the panel labels. Each image should resemble its own
        // independent reference more closely than the other simulation.
        let distance = |pixels: &[u8], reference: &[u8], panels: usize, panel: usize| -> u64 {
            let stride = 96 * 4;
            pixels
                .chunks_exact(panels * stride)
                .zip(reference.chunks_exact(stride))
                .skip(14)
                .map(|(row, other)| {
                    row[panel * stride..][..stride]
                        .iter()
                        .zip(other)
                        .map(|(a, b)| u64::from(a.abs_diff(*b)))
                        .sum::<u64>()
                })
                .sum()
        };
        let sheet = &comparison[ch];
        assert!(
            distance(sheet, &live[ch], 3, 0) < distance(sheet, &empty[ch], 3, 0),
            "before channel {ch}"
        );
        assert!(
            distance(sheet, &empty[ch], 3, 1) < distance(sheet, &live[ch], 3, 1),
            "after channel {ch}"
        );
        assert!(
            distance(&current[ch], &live[ch], 1, 0) < distance(&current[ch], &empty[ch], 1, 0),
            "live channel {ch}"
        );
    }
}
