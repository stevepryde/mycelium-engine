//! Tests for `FloatingOriginTracker`, `PoseInterpolator`, worker-thread `prepare_chunk_visual_mesh`,
//! and `ChunkUploadBudget` nearest-first throttling (`REN-2`, `REN-3`, `REN-4`, `REN-5`).

use glam::{Quat, Vec3};
use mycelium_api::WorldTransform3d;
use mycelium_render::{FloatingOriginTracker, PoseInterpolator};
use mycelium_schema::ChunkCoord;

#[test]
fn floating_origin_shifts_only_beyond_drift_threshold() {
    let mut origin = FloatingOriginTracker::new(ChunkCoord::ZERO, 32.0);
    assert_eq!(origin.max_chunk_drift, 1);

    // Within 1 chunk on all axes -> no shift.
    assert_eq!(origin.update(ChunkCoord::new(1, 0, -1)), None);
    assert_eq!(origin.render_origin_chunk, ChunkCoord::ZERO);
    assert_eq!(origin.update(ChunkCoord::new(-1, 1, 1)), None);

    // Crossing 2 chunks along +X triggers chunk-aligned shift of 64 m.
    let shift = origin.update(ChunkCoord::new(2, 0, 0));
    assert_eq!(shift, Some(Vec3::new(64.0, 0.0, 0.0)));
    assert_eq!(origin.render_origin_chunk, ChunkCoord::new(2, 0, 0));

    // Within 1 chunk of new origin (2, 0, 0) -> no shift.
    assert_eq!(origin.update(ChunkCoord::new(1, 0, 0)), None);
    assert_eq!(origin.update(ChunkCoord::new(3, 1, -1)), None);

    // Multi-axis shift beyond threshold.
    let shift2 = origin.update(ChunkCoord::new(4, -2, 2));
    assert_eq!(shift2, Some(Vec3::new(64.0, -64.0, 64.0)));
    assert_eq!(origin.render_origin_chunk, ChunkCoord::new(4, -2, 2));
}

#[test]
fn pose_interpolator_crosses_chunk_boundaries_and_detects_teleports() {
    let interp = PoseInterpolator::default();
    let origin = ChunkCoord::new(100, 0, 0);

    let prev = WorldTransform3d {
        chunk: ChunkCoord::new(100, 0, 0),
        local_position: Vec3::new(31.0, 2.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        ..Default::default()
    };
    let curr = WorldTransform3d {
        chunk: ChunkCoord::new(101, 0, 0),
        local_position: Vec3::new(1.0, 2.0, 0.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        ..Default::default()
    };

    let mid = interp.interpolate(&prev, &curr, origin, 32.0, 0.5);
    assert!(!mid.camera_cut);
    assert!((mid.position - Vec3::new(32.0, 2.0, 0.0)).length() < 1e-4);

    // Large teleport (> 16 m default) flags `camera_cut` and snaps to `curr`.
    let far = WorldTransform3d {
        chunk: ChunkCoord::new(105, 0, 0),
        local_position: Vec3::new(0.0, 2.0, 0.0),
        ..Default::default()
    };
    let cut = interp.interpolate(&prev, &far, origin, 32.0, 0.25);
    assert!(cut.camera_cut);
    assert!((cut.position - Vec3::new(160.0, 2.0, 0.0)).length() < 1e-4);
}

#[cfg(feature = "render-3d")]
#[test]
fn worker_prepared_chunks_throttle_to_budget_nearest_first() {
    use mycelium_api::ChunkVisualMesh;
    use mycelium_render::{
        ChunkSceneTable, ChunkUploadBudget, PreparedChunkUpload, RenderDevice,
        prepare_chunk_visual_mesh,
    };
    use mycelium_schema::LineageId;
    use sgl_3d::Scene;

    let Ok(gpu) = RenderDevice::new_headless() else {
        eprintln!("skipping GPU chunk budget test: no wgpu adapter available");
        return;
    };

    let mut scene = Scene::new(&gpu.device, &gpu.queue);
    let mut table =
        ChunkSceneTable::new(&mut scene, &gpu.device, &gpu.queue).expect("chunk scene table init");
    let material = table.default_material();

    let make_chunk_mesh = |cx: i32, extra_quads: usize| -> ChunkVisualMesh {
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut uvs = Vec::new();
        let mut colors = Vec::new();
        let mut indices = Vec::new();
        for q in 0..=extra_quads {
            let y = q as f32 * 0.01;
            let base = positions.len() as u32;
            positions.extend_from_slice(&[
                [0.0, y, 0.0],
                [1.0, y, 0.0],
                [1.0, y, 1.0],
                [0.0, y, 1.0],
            ]);
            normals.extend_from_slice(&[[0.0, 1.0, 0.0]; 4]);
            uvs.extend_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
            colors.extend_from_slice(&[[200, 220, 180, 255]; 4]);
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        ChunkVisualMesh {
            chunk: ChunkCoord::new(cx, 0, 0),
            generation: 1,
            lineage: LineageId(1),
            positions,
            normals,
            uvs,
            colors,
            indices,
            base_color: [1.0; 4],
            roughness: 0.85,
            metallic: 0.0,
            ..ChunkVisualMesh::default()
        }
    };

    // Prepare 24 chunks in parallel on worker threads (`std::thread::spawn`).
    let mut handles = Vec::new();
    for cx in (0..24).rev() {
        let mesh = make_chunk_mesh(cx, 4);
        handles.push(std::thread::spawn(move || {
            prepare_chunk_visual_mesh(&mesh, material)
        }));
    }
    let prepared: Vec<PreparedChunkUpload> = handles
        .into_iter()
        .map(|h| {
            h.join()
                .expect("worker join")
                .expect("prepare_chunk_visual_mesh")
        })
        .collect();
    assert_eq!(prepared.len(), 24);

    for upload in prepared {
        table.queue(upload);
    }
    assert_eq!(table.pending_count(), 24);

    // Default budget: 16 chunks / 8 MiB per frame, nearest-to-camera first!
    let budget = ChunkUploadBudget::default();
    assert_eq!(budget.max_chunks_per_frame, 16);
    assert_eq!(budget.max_bytes_per_frame, 8 * 1024 * 1024);

    let stats1 = table
        .flush(
            &mut scene,
            &gpu.device,
            &gpu.queue,
            ChunkCoord::ZERO,
            ChunkCoord::ZERO,
            32.0,
            budget,
        )
        .expect("first flush");
    assert_eq!(stats1.admitted_chunks, 16);
    assert_eq!(stats1.remaining_pending, 8);
    assert_eq!(table.resident_count(), 16);

    // Nearest chunks (0..16) must have been admitted first; 16..24 remain pending.
    for cx in 0..16 {
        assert!(
            table.has_chunk(ChunkCoord::new(cx, 0, 0)),
            "expected near chunk {cx} to be resident"
        );
    }
    for cx in 16..24 {
        assert!(
            !table.has_chunk(ChunkCoord::new(cx, 0, 0)),
            "expected far chunk {cx} to stay queued"
        );
    }

    // Second flush admits the remaining 8 chunks.
    let stats2 = table
        .flush(
            &mut scene,
            &gpu.device,
            &gpu.queue,
            ChunkCoord::ZERO,
            ChunkCoord::ZERO,
            32.0,
            budget,
        )
        .expect("second flush");
    assert_eq!(stats2.admitted_chunks, 8);
    assert_eq!(stats2.remaining_pending, 0);
    assert_eq!(table.resident_count(), 24);

    // Byte-budget throttle test: queue 4 large-ish chunks and cap `max_bytes_per_frame`.
    let big_a = prepare_chunk_visual_mesh(&make_chunk_mesh(100, 100), material).unwrap();
    let single_bytes = big_a.byte_size;
    let big_b = prepare_chunk_visual_mesh(&make_chunk_mesh(101, 100), material).unwrap();
    let big_c = prepare_chunk_visual_mesh(&make_chunk_mesh(102, 100), material).unwrap();
    table.queue(big_a);
    table.queue(big_b);
    table.queue(big_c);

    let byte_capped = ChunkUploadBudget {
        max_chunks_per_frame: 16,
        max_bytes_per_frame: single_bytes * 2,
        max_static_edits_per_frame: 1023,
    };
    let stats_bytes = table
        .flush(
            &mut scene,
            &gpu.device,
            &gpu.queue,
            ChunkCoord::new(100, 0, 0),
            ChunkCoord::ZERO,
            32.0,
            byte_capped,
        )
        .expect("byte-capped flush");
    assert_eq!(stats_bytes.admitted_chunks, 2);
    assert_eq!(stats_bytes.remaining_pending, 1);

    // Evict distant chunks cleanly.
    let evicted = table
        .evict_outside(&mut scene, ChunkCoord::ZERO, 10, 2)
        .expect("evict_outside");
    assert!(evicted > 0);
    assert!(!table.has_chunk(ChunkCoord::new(100, 0, 0)));
}
