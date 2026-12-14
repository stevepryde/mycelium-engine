//! Determinism, chunk-boundary normalization, `sgl-physics` collision/step-up/slide,
//! `CollisionEvent3d` delivery, `Push::Soft` crowd separation, and `BLAKE3` digest tests (`PHYS-1`, `PHYS-4`).

use std::sync::atomic::{AtomicUsize, Ordering};

use glam::{Vec2, Vec3};
use mycelium_api::prelude::*;
use mycelium_api::{
    EmptySpatialNavBackend, GroundHit3d, LogicModuleHeader, LogicVTable, OverlapHit3d, RayHit3d,
    SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::World;
use sgl_physics::{
    Collider, ColliderSet, Contacts, MoverConfig, MoverOptions, MoverSettings, MoverState, Shape,
    Unanswered, move_and_slide,
};

use mycelium_sim::SimRunner;

const CHUNK_SIZE: f32 = 32.0;

struct ChunkColliderEntry {
    chunk: ChunkCoord,
    collider: Collider<Vec3>,
}

/// Chunk-relative `SpatialQueryBackend` backed by `sgl_physics::ColliderSet` and `move_and_slide`.
struct MockChunkPhysicsBackend {
    chunk_size: f32,
    colliders_3d: Vec<ChunkColliderEntry>,
}

impl MockChunkPhysicsBackend {
    fn new(chunk_size: f32) -> Self {
        Self {
            chunk_size,
            colliders_3d: Vec::new(),
        }
    }

    fn add_box_3d(&mut self, id: u64, chunk: ChunkCoord, local_center: Vec3, half: Vec3) {
        self.colliders_3d.push(ChunkColliderEntry {
            chunk,
            collider: Collider::new(id, Shape::Box { half }, local_center),
        });
    }
}

impl SpatialQueryBackend for MockChunkPhysicsBackend {
    fn chunk_size(&self) -> f32 {
        self.chunk_size
    }

    fn step_mover3d(
        &self,
        base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        let mut local_set = ColliderSet::new(4.0);
        for entry in &self.colliders_3d {
            if entry.collider.id == ignore_collider_id {
                continue;
            }
            let rel_pos = (entry.chunk.to_ivec3() - base_chunk.to_ivec3()).as_vec3()
                * self.chunk_size
                + entry.collider.position;
            local_set.insert(Collider {
                position: rel_pos,
                ..entry.collider
            });
        }

        let mut state = MoverState {
            position: local_pos,
            velocity: mover.velocity,
            floor: if mover.grounded {
                Some(sgl_physics::Floor {
                    normal: mover.floor_normal,
                    id: mover.floor_entity.get().map_or(0, EntityId::raw),
                })
            } else {
                None
            },
        };
        let body = Shape::Capsule {
            half_axis: Vec3::new(0.0, mover.half_height, 0.0),
            radius: mover.radius,
        };
        let config = MoverConfig::new(MoverSettings {
            up: Vec3::Y,
            skin: mover.skin,
            snap_distance: mover.snap_distance,
            normal_threshold: mover.normal_threshold,
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height,
            ledge_drop: (mover.ledge_drop > 0.0).then_some(mover.ledge_drop),
            drop_through: mover.drop_through,
            mask: mover.collision_mask,
        };

        let contacts = move_and_slide(&mut state, &body, dt, &local_set, &config, &options)?;
        *out_contacts = contacts;
        Ok(state)
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn pick_ray3d(
        &self,
        _origin: WorldPos3d,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
    ) -> Option<RayHit3d> {
        None
    }

    fn cast_sphere3d(
        &self,
        _origin: WorldPos3d,
        _radius: f32,
        _dir: Vec3,
        _max_dist: f32,
        _mask: u32,
        _ignore_collider_id: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(
        &self,
        _pos: WorldPos3d,
        _radius: f32,
        _max_drop: f32,
        _mask: u32,
    ) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        _out: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(
        &self,
        _center: WorldPos3d,
        _radius: f32,
        _mask: u32,
        out_ids: &mut Vec<u64>,
    ) {
        out_ids.clear();
    }
}

static GAMEPLAY_COLLISION_COUNT: AtomicUsize = AtomicUsize::new(0);
static POSTSIM_COLLISION_COUNT: AtomicUsize = AtomicUsize::new(0);

fn count_collisions_gameplay(ctx: &mut SystemCtx<'_>) {
    ctx.read_events::<CollisionEvent3d>(|_ev| {
        GAMEPLAY_COLLISION_COUNT.fetch_add(1, Ordering::Relaxed);
    });
}

fn count_collisions_postsim(ctx: &mut SystemCtx<'_>) {
    ctx.read_events::<CollisionEvent3d>(|_ev| {
        POSTSIM_COLLISION_COUNT.fetch_add(1, Ordering::Relaxed);
    });
}

static EVENT_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("count_collisions_gameplay", count_collisions_gameplay)
        .in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("count_collisions_postsim", count_collisions_postsim)
        .in_phase(SystemPhase::PostSim),
];

static EVENT_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: EVENT_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

fn build_arena_backend(origin_chunk: ChunkCoord) -> MockChunkPhysicsBackend {
    let mut backend = MockChunkPhysicsBackend::new(CHUNK_SIZE);
    // Floor spanning across chunk boundary x = 32.0: centered at local x = 32.0, y = -0.5, z = 16.0
    backend.add_box_3d(
        1,
        origin_chunk,
        Vec3::new(32.0, -0.5, 16.0),
        Vec3::new(16.0, 0.5, 16.0),
    );
    // Step of height 0.25m at local x = 32.5..36.5, z = 14.0..18.0 (within step_height = 0.35m)
    backend.add_box_3d(
        2,
        origin_chunk,
        Vec3::new(34.5, 0.125, 16.0),
        Vec3::new(2.0, 0.125, 2.0),
    );
    // Angled/offset wall at local z = 18.0 to force sliding along +X when moving (+X, +Z)
    backend.add_box_3d(
        3,
        origin_chunk,
        Vec3::new(32.0, 1.5, 18.5),
        Vec3::new(16.0, 1.5, 0.5),
    );
    backend
}

fn run_walk_step_and_slide_sim(
    origin_chunk: ChunkCoord,
) -> (WorldTransform3d, Mover3d, sgl_core::Digest) {
    let mut world = World::new(42, 60, SimRole::Standalone);
    world.apply_logic_module(&EVENT_VTABLE).unwrap();
    let backend = build_arena_backend(origin_chunk);
    let nav = EmptySpatialNavBackend::default();
    let mut runner = SimRunner::new(60.0);

    let actor = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            actor,
            WorldTransform3d {
                chunk: origin_chunk,
                local_position: Vec3::new(31.0, 0.91, 16.5),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            actor,
            Mover3d {
                // Move diagonally into wall (+Z) and across chunk boundary (+X) and down (-Y)
                velocity: Vec3::new(6.0, -1.0, 4.0),
                radius: 0.4,
                half_height: 0.5,
                step_height: 0.35,
                snap_distance: 0.2,
                skin: 0.01,
                normal_threshold: 0.7,
                ..Default::default()
            },
        )
        .unwrap();

    for _ in 0..45 {
        runner.step_tick(&mut world, &backend, &nav, false);
    }

    let wt = world.get_component::<WorldTransform3d>(actor).unwrap();
    let mv = world.get_component::<Mover3d>(actor).unwrap();
    let digest = world.state_digest();
    (wt, mv, digest)
}

#[test]
fn mover3d_walks_slides_steps_up_and_is_bit_identical_at_30000_chunks() {
    GAMEPLAY_COLLISION_COUNT.store(0, Ordering::Relaxed);
    POSTSIM_COLLISION_COUNT.store(0, Ordering::Relaxed);

    let origin_zero = ChunkCoord::ZERO;
    let origin_far = ChunkCoord::new(30_000, 0, -30_000);

    let (wt0, mv0, digest0_a) = run_walk_step_and_slide_sim(origin_zero);
    let (_, _, digest0_b) = run_walk_step_and_slide_sim(origin_zero);
    assert_eq!(
        digest0_a, digest0_b,
        "repeat runs must produce identical BLAKE3 digests"
    );

    let gameplay_hits = GAMEPLAY_COLLISION_COUNT.load(Ordering::Relaxed);
    let postsim_hits = POSTSIM_COLLISION_COUNT.load(Ordering::Relaxed);
    assert!(
        gameplay_hits > 0,
        "Gameplay system must observe CollisionEvent3d"
    );
    assert!(
        postsim_hits > 0,
        "PostSim system must observe CollisionEvent3d"
    );
    assert_eq!(
        gameplay_hits, postsim_hits,
        "Gameplay and PostSim must observe the exact same CollisionEvent3d count"
    );

    // Crossed chunk boundary x = 32.0 into chunk +1, climbed 0.25m step (center y ~= 1.15), grounded, slid along Z wall
    assert_eq!(wt0.chunk, ChunkCoord::new(1, 0, 0));
    assert!(mv0.grounded);
    assert!(
        wt0.local_position.y > 1.10,
        "expected mover to climb 0.25m step, got y={}",
        wt0.local_position.y
    );
    assert!(
        wt0.local_position.z < 18.0,
        "wall at z=18.0 must block +Z motion while sliding along +X, got z={}",
        wt0.local_position.z
    );

    let (wt_far, mv_far, _) = run_walk_step_and_slide_sim(origin_far);
    assert_eq!(
        wt_far.chunk,
        ChunkCoord::new(30_001, 0, -30_000),
        "far run must cross chunk boundary identically"
    );
    assert_eq!(
        wt0.local_position.x.to_bits(),
        wt_far.local_position.x.to_bits()
    );
    assert_eq!(
        wt0.local_position.y.to_bits(),
        wt_far.local_position.y.to_bits()
    );
    assert_eq!(
        wt0.local_position.z.to_bits(),
        wt_far.local_position.z.to_bits()
    );
    assert_eq!(mv0.velocity.x.to_bits(), mv_far.velocity.x.to_bits());
    assert_eq!(mv0.velocity.y.to_bits(), mv_far.velocity.y.to_bits());
    assert_eq!(mv0.velocity.z.to_bits(), mv_far.velocity.z.to_bits());
    assert_eq!(mv0.grounded, mv_far.grounded);
    assert_eq!(mv0.floor_normal, mv_far.floor_normal);
}

fn run_soft_push_pair(swap_spawn_order: bool, base_chunk: ChunkCoord) -> (Vec3, Vec3) {
    let mut world = World::new(99, 60, SimRole::Standalone);
    let backend = EmptySpatialNavBackend::default();
    let nav = EmptySpatialNavBackend::default();
    let mut runner = SimRunner::new(60.0);

    let pos_left = Vec3::new(10.0, 1.0, 10.0);
    let pos_right = Vec3::new(10.3, 1.0, 10.0);
    let mover = Mover3d {
        radius: 0.4,
        half_height: 0.5,
        soft_push_limit: 0.25,
        ..Default::default()
    };

    let (left, right) = if !swap_spawn_order {
        let a = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let b = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        world
            .insert_component(
                a,
                WorldTransform3d {
                    chunk: base_chunk,
                    local_position: pos_left,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(a, mover).unwrap();
        world
            .insert_component(
                b,
                WorldTransform3d {
                    chunk: base_chunk,
                    local_position: pos_right,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(b, mover).unwrap();
        (a, b)
    } else {
        let b = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let a = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        world
            .insert_component(
                b,
                WorldTransform3d {
                    chunk: base_chunk,
                    local_position: pos_right,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(b, mover).unwrap();
        world
            .insert_component(
                a,
                WorldTransform3d {
                    chunk: base_chunk,
                    local_position: pos_left,
                    ..Default::default()
                },
            )
            .unwrap();
        world.insert_component(a, mover).unwrap();
        (a, b)
    };

    for _ in 0..5 {
        runner.step_tick(&mut world, &backend, &nav, false);
    }

    let wt_left = world.get_component::<WorldTransform3d>(left).unwrap();
    let wt_right = world.get_component::<WorldTransform3d>(right).unwrap();
    (wt_left.local_position, wt_right.local_position)
}

#[test]
fn soft_push_separation_is_deterministic_regardless_of_spawn_order_and_chunk() {
    let (l1, r1) = run_soft_push_pair(false, ChunkCoord::ZERO);
    let (l2, r2) = run_soft_push_pair(true, ChunkCoord::ZERO);
    let (lf, rf) = run_soft_push_pair(true, ChunkCoord::new(30_000, 0, -30_000));

    assert!(
        r1.x - l1.x >= 0.799,
        "actors must separate to ~2*radius (0.8m), got {}",
        r1.x - l1.x
    );
    assert_eq!(l1.x.to_bits(), l2.x.to_bits());
    assert_eq!(r1.x.to_bits(), r2.x.to_bits());
    assert_eq!(l1.x.to_bits(), lf.x.to_bits());
    assert_eq!(r1.x.to_bits(), rf.x.to_bits());
}

#[test]
fn menu_pause_is_local_to_standalone_and_replays_across_both_schedulers() {
    let backend = build_arena_backend(ChunkCoord::ZERO);
    let nav = EmptySpatialNavBackend::default();
    let run = |role, transactional| {
        let mut world = World::new(42, 60, role);
        let mut runner = SimRunner::new(60.);
        let id = world
            .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
            .unwrap();
        let start = Vec3::new(24., 1., 16.);
        world
            .insert_component(
                id,
                WorldTransform3d {
                    local_position: start,
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                id,
                Mover3d {
                    velocity: Vec3::X * 6.,
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(id, GameplayPause { active: true })
            .unwrap();
        for _ in 0..5 {
            runner.step_tick(&mut world, &backend, &nav, transactional);
        }
        let during = world
            .get_component::<WorldTransform3d>(id)
            .unwrap()
            .local_position;
        if role == SimRole::Standalone {
            assert_eq!(during, start);
        } else {
            assert!(during.x > start.x);
        }
        world
            .insert_component(id, GameplayPause { active: false })
            .unwrap();
        runner.step_tick(&mut world, &backend, &nav, transactional);
        assert!(
            world
                .get_component::<WorldTransform3d>(id)
                .unwrap()
                .local_position
                .x
                > during.x
        );
        world.state_digest()
    };
    for role in [SimRole::Standalone, SimRole::Server, SimRole::Client] {
        assert_eq!(run(role, false), run(role, true));
    }
}
