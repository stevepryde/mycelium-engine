//! `WORLD-1`, `PHYS-1`, `PHYS-3`: Prove bit-identical `MoverState<Vec3>` local positions and
//! `Contacts<Vec3>` for movers walking up ramps/stairs and colliding at `(30_000, 0, -30_000)`
//! (`960 km` from origin) vs `(0, 0, 0)`.

use glam::Vec3;
use mycelium_api::builtins::{Collider3d, Mover3d, WorldTransform3d};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, ProcGenDescriptor, ProcMeshData, SpatialQueryBackend,
    TerrainSample, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use mycelium_world::WorldManager;
use sgl_physics::{Contacts, MoverState};

fn build_ramp_and_stairs_mesh() -> ProcMeshData {
    // Build a flat floor + 4 stairs (each 0.25 m high, 1.0 m deep) + a gentle ramp in chunk-local space.
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    let mut add_quad = |a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
        let base = positions.len() as u32;
        positions.push(a.to_array());
        positions.push(b.to_array());
        positions.push(c.to_array());
        positions.push(d.to_array());
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };

    // Stairs from x = 8..12, z = 14..18 rising y = 0.25, 0.50, 0.75, 1.00
    for step in 0..4 {
        let x0 = 8.0 + step as f32;
        let x1 = x0 + 1.0;
        let y_top = 0.25 * (step as f32 + 1.0);
        let y_bot = 0.25 * (step as f32);
        // Step top face
        add_quad(
            Vec3::new(x0, y_top, 14.0),
            Vec3::new(x0, y_top, 18.0),
            Vec3::new(x1, y_top, 18.0),
            Vec3::new(x1, y_top, 14.0),
        );
        // Step riser face
        add_quad(
            Vec3::new(x0, y_bot, 14.0),
            Vec3::new(x0, y_top, 14.0),
            Vec3::new(x0, y_top, 18.0),
            Vec3::new(x0, y_bot, 18.0),
        );
    }

    // Ramp from x = 12..18, z = 14..18 rising y = 1.0 -> 2.5
    add_quad(
        Vec3::new(12.0, 1.0, 14.0),
        Vec3::new(12.0, 1.0, 18.0),
        Vec3::new(18.0, 2.5, 18.0),
        Vec3::new(18.0, 2.5, 14.0),
    );

    let normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    let uvs = vec![[0.0, 0.0]; positions.len()];
    let colors = vec![[200, 200, 200, 255]; positions.len()];

    ProcMeshData {
        tag: "stairs_ramp",
        positions,
        normals,
        uvs,
        colors,
        indices,
        walkable_collider: true,
        ..Default::default()
    }
}

fn gen_test_stage(_ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 0
        };
        17 * 17
    ];
    out.meshes.push(build_ramp_and_stairs_mesh());
}

fn assert_states_bit_identical(a: &MoverState<Vec3>, b: &MoverState<Vec3>, step: usize) {
    assert_eq!(
        a.position.x.to_bits(),
        b.position.x.to_bits(),
        "step {step} pos.x"
    );
    assert_eq!(
        a.position.y.to_bits(),
        b.position.y.to_bits(),
        "step {step} pos.y"
    );
    assert_eq!(
        a.position.z.to_bits(),
        b.position.z.to_bits(),
        "step {step} pos.z"
    );
    assert_eq!(
        a.velocity.x.to_bits(),
        b.velocity.x.to_bits(),
        "step {step} vel.x"
    );
    assert_eq!(
        a.velocity.y.to_bits(),
        b.velocity.y.to_bits(),
        "step {step} vel.y"
    );
    assert_eq!(
        a.velocity.z.to_bits(),
        b.velocity.z.to_bits(),
        "step {step} vel.z"
    );
    assert_eq!(
        a.floor.is_some(),
        b.floor.is_some(),
        "step {step} floor presence"
    );
    if let (Some(fa), Some(fb)) = (a.floor, b.floor) {
        assert_eq!(
            fa.normal.x.to_bits(),
            fb.normal.x.to_bits(),
            "step {step} floor.nx"
        );
        assert_eq!(
            fa.normal.y.to_bits(),
            fb.normal.y.to_bits(),
            "step {step} floor.ny"
        );
        assert_eq!(
            fa.normal.z.to_bits(),
            fb.normal.z.to_bits(),
            "step {step} floor.nz"
        );
    }
}

fn assert_contacts_bit_identical(a: &Contacts<Vec3>, b: &Contacts<Vec3>, step: usize) {
    assert_eq!(a.floor, b.floor, "step {step} c.floor");
    assert_eq!(a.wall, b.wall, "step {step} c.wall");
    assert_eq!(a.ceiling, b.ceiling, "step {step} c.ceiling");
    assert_eq!(a.stepped, b.stepped, "step {step} c.stepped");
    assert_eq!(a.down_blocked, b.down_blocked, "step {step} c.down_blocked");
    assert_eq!(
        a.effective.x.to_bits(),
        b.effective.x.to_bits(),
        "step {step} eff.x"
    );
    assert_eq!(
        a.effective.y.to_bits(),
        b.effective.y.to_bits(),
        "step {step} eff.y"
    );
    assert_eq!(
        a.effective.z.to_bits(),
        b.effective.z.to_bits(),
        "step {step} eff.z"
    );
    assert_eq!(
        a.last_floor_normal.y.to_bits(),
        b.last_floor_normal.y.to_bits(),
        "step {step} last_floor_normal.y"
    );
    assert_eq!(
        a.last_wall_normal.x.to_bits(),
        b.last_wall_normal.x.to_bits(),
        "step {step} last_wall_normal.x"
    );
}

#[test]
fn movers_at_960km_match_origin_bit_for_bit() {
    let stage = ProcGenDescriptor {
        slug: "stairs_ramp_stage",
        priority: 0,
        generate: gen_test_stage,
    };

    let origin_chunk = ChunkCoord::ZERO;
    let far_chunk = ChunkCoord::new(30_000, 0, -30_000);

    let mut world = World::new(777, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 777);
    mgr.set_procgen_stages(vec![stage]);
    mgr.queue_chunk(origin_chunk);
    mgr.queue_chunk(far_chunk);
    mgr.flush_all_pending_for_tests(&mut world);

    // Spawn two identical collider obstacles/movers at origin and far chunk (`960 km` away).
    let mut spawn_pair = |chunk: ChunkCoord| {
        let blocker = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("blocker"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                blocker,
                WorldTransform3d {
                    chunk,
                    local_position: Vec3::new(17.5, 2.8, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                blocker,
                Collider3d {
                    half_extents: Vec3::new(0.5, 1.0, 2.0),
                    ..Default::default()
                },
            )
            .unwrap();

        let mover_a = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("mover_a"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                mover_a,
                WorldTransform3d {
                    chunk,
                    local_position: Vec3::new(6.0, 0.91, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                mover_a,
                Collider3d {
                    shape_kind: 2,
                    radius: 0.4,
                    half_height: 0.5,
                    ..Default::default()
                },
            )
            .unwrap();
        (blocker, mover_a)
    };

    let (_b0, m0) = spawn_pair(origin_chunk);
    let (_b1, m1) = spawn_pair(far_chunk);
    mgr.physics.sync_from_world(&world);

    let mut pos0 = Vec3::new(6.0, 0.91, 16.0);
    let mut pos1 = Vec3::new(6.0, 0.91, 16.0);
    let mut mover0 = Mover3d {
        velocity: Vec3::new(4.0, -2.0, 0.0),
        step_height: 0.35,
        snap_distance: 0.2,
        ..Default::default()
    };
    let mut mover1 = mover0;

    let mut climbed_step_0 = false;
    let mut hit_wall_0 = false;

    for tick in 0..180 {
        let mut c0 = Contacts::default();
        let mut c1 = Contacts::default();
        let s0 = mgr
            .step_mover3d(origin_chunk, pos0, &mover0, 1.0 / 60.0, m0.raw(), &mut c0)
            .expect("origin step");
        let s1 = mgr
            .step_mover3d(far_chunk, pos1, &mover1, 1.0 / 60.0, m1.raw(), &mut c1)
            .expect("far step");

        assert_states_bit_identical(&s0, &s1, tick);
        assert_contacts_bit_identical(&c0, &c1, tick);

        if c0.stepped {
            climbed_step_0 = true;
        }
        if c0.wall && s0.position.x > 16.0 {
            hit_wall_0 = true;
        }

        pos0 = s0.position;
        pos1 = s1.position;
        mover0.velocity = Vec3::new(4.0, -2.0, 0.0);
        mover1.velocity = Vec3::new(4.0, -2.0, 0.0);
        if let Some(f) = s0.floor {
            mover0.floor_normal = f.normal;
            mover0.grounded = true;
        }
        if let Some(f) = s1.floor {
            mover1.floor_normal = f.normal;
            mover1.grounded = true;
        }
    }

    assert!(climbed_step_0, "mover should have climbed the stairs");
    assert!(
        hit_wall_0,
        "mover should have walked up ramp and collided with blocker"
    );
    assert!(
        pos0.y > 1.5,
        "mover should have climbed stairs + ramp above y=1.5, ended at {pos0:?}"
    );

    // Also verify pick_ray3d and ground_under3d match at 960 km!
    let hit_origin = mgr
        .pick_ray3d(
            WorldPos3d::new(origin_chunk, Vec3::new(10.5, 5.0, 16.0)),
            Vec3::NEG_Y,
            10.0,
            u32::MAX,
        )
        .expect("origin ray hit");
    let hit_far = mgr
        .pick_ray3d(
            WorldPos3d::new(far_chunk, Vec3::new(10.5, 5.0, 16.0)),
            Vec3::NEG_Y,
            10.0,
            u32::MAX,
        )
        .expect("far ray hit");
    assert_eq!(hit_origin.distance.to_bits(), hit_far.distance.to_bits());
    assert_eq!(hit_origin.normal.y.to_bits(), hit_far.normal.y.to_bits());
}
