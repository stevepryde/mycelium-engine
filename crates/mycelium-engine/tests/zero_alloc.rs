//! Zero-steady-state heap allocation tests for `EngineRuntime` simulation stepping and
//! chunk visual synchronization (`ARCH-4`).

use mycelium_api::prelude::*;
use mycelium_engine::{EngineRuntime, RuntimeManifest};
use mycelium_test_alloc::{CountingAllocator, count_allocations};

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "alloc_probe_actor")]
#[repr(C)]
struct AllocProbeActor {
    pub counter: u32,
}

fn tick_probe_sys(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut::<AllocProbeActor>(|_id, actor| {
        actor.counter = actor.counter.wrapping_add(1);
    });
}

export_game!(
    components: [AllocProbeActor],
    events: [],
    tuners: [],
    systems: [SystemDescriptor::new("tick_probe_sys", tick_probe_sys)],
    procgen: [],
    probes: [],
);

#[test]
fn steady_state_engine_step_and_resident_chunk_collection_allocate_zero_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest::default(),
    )
    .expect("EngineRuntime");

    let e = rt
        .world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    rt.world
        .insert_component(e, AllocProbeActor { counter: 0 })
        .unwrap();

    // Note: `dev` feature records rewind keyframes/inputs; test steady-state non-dev stepping
    // plus `WorldManager::collect_resident_chunks_into` unconditionally.
    let mut resident_scratch = Vec::with_capacity(64);
    for _ in 0..5 {
        if !cfg!(feature = "dev") {
            let _ = rt.step_once();
        }
        rt.world_manager
            .collect_resident_chunks_into(&mut resident_scratch);
    }

    let allocs = count_allocations(|| {
        for _ in 0..60 {
            if !cfg!(feature = "dev") {
                let _ = rt.step_once();
            }
            rt.world_manager
                .collect_resident_chunks_into(&mut resident_scratch);
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state EngineRuntime::step_once + collect_resident_chunks_into must allocate 0 heap bytes, got {allocs}"
    );
}

#[cfg(all(feature = "client", feature = "render-3d"))]
#[test]
fn steady_state_sync_chunks_to_render_bridge_allocates_zero_bytes() {
    let Ok(mut bridge) =
        mycelium_engine::mycelium_render::RenderBridge::new_headless(128, 128, 32.0)
    else {
        eprintln!("skipping sync_chunks_to_render_bridge zero_alloc test: no wgpu adapter");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = EngineRuntime::with_manifest(
        logic_vtable(),
        SimRole::Standalone,
        tmp.path().to_path_buf(),
        RuntimeManifest::default(),
    )
    .expect("EngineRuntime");
    rt.configure_render_bridge(&mut bridge);

    for _ in 0..3 {
        rt.sync_chunks_to_render_bridge(&mut bridge)
            .expect("warmup sync");
    }

    let allocs = count_allocations(|| {
        for _ in 0..60 {
            rt.sync_chunks_to_render_bridge(&mut bridge)
                .expect("steady-state sync");
        }
    });
    assert_eq!(
        allocs, 0,
        "steady-state EngineRuntime::sync_chunks_to_render_bridge must allocate 0 heap bytes, got {allocs}"
    );
}
