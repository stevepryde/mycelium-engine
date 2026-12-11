//! `PHYS-4`: Moving-platform linear/rotational carry, cross-chunk far-origin determinism,
//! jump-off velocity inheritance, mock-backend fallback carry, and all three `CrushEvent3d`
//! geometries (rising lift, descending crusher, closing door push-out vs wall crush) with
//! `Gameplay` + `PostSim` event delivery and `BLAKE3` repeatability.

use std::sync::Mutex;

use glam::{Quat, Vec2, Vec3};
use mycelium_api::prelude::*;
use mycelium_api::{
    EmptySpatialNavBackend, GroundHit3d, LogicModuleHeader, LogicVTable, OverlapHit3d, RayHit3d,
    SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_sim::SimRunner;
use sgl_physics::{
    Collider, ColliderSet, Contacts, Convex, MoverConfig, MoverOptions, MoverSettings, MoverState,
    Shape, Unanswered, move_and_slide,
};

const CHUNK_SIZE: f32 = 32.0;

struct DynamicCollider {
    chunk: ChunkCoord,
    collider: Collider<Vec3>,
}

/// Velocity-aware chunk-relative `SpatialQueryBackend` mirroring `PhysicsPartition` for `mycelium-sim` tests.
struct KinematicTestBackend {
    chunk_size: f32,
    colliders: Vec<DynamicCollider>,
}

impl KinematicTestBackend {
    fn new(chunk_size: f32) -> Self {
        Self {
            chunk_size,
            colliders: Vec::new(),
        }
    }

    fn set_box(
        &mut self,
        id: u64,
        chunk: ChunkCoord,
        local_pos: Vec3,
        rot: Quat,
        half: Vec3,
        velocity: Vec3,
    ) {
        let shape = if rot.angle_between(Quat::IDENTITY) < 1e-4 {
            Shape::Box { half }
        } else {
            let corners = [
                Vec3::new(-half.x, -half.y, -half.z),
                Vec3::new(half.x, -half.y, -half.z),
                Vec3::new(half.x, half.y, -half.z),
                Vec3::new(-half.x, half.y, -half.z),
                Vec3::new(-half.x, -half.y, half.z),
                Vec3::new(half.x, -half.y, half.z),
                Vec3::new(half.x, half.y, half.z),
                Vec3::new(-half.x, half.y, half.z),
            ];
            Shape::Convex(Convex::hull(&corners, rot))
        };
        let col = Collider::new(id, shape, local_pos)
            .with_layers(LAYER_WORLD_SOLID)
            .with_velocity(velocity);
        if let Some(existing) = self.colliders.iter_mut().find(|c| c.collider.id == id) {
            existing.chunk = chunk;
            existing.collider = col;
        } else {
            self.colliders.push(DynamicCollider {
                chunk,
                collider: col,
            });
        }
    }
}

impl SpatialQueryBackend for KinematicTestBackend {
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
        for entry in &self.colliders {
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
            floor: mover.grounded.then(|| sgl_physics::Floor {
                normal: mover.floor_normal,
                id: mover.floor_entity.get().map_or(0, EntityId::raw),
            }),
        };
        let body = Shape::Capsule {
            half_axis: Vec3::Y * mover.half_height,
            radius: mover.radius,
        };
        let config = MoverConfig::new(MoverSettings {
            up: Vec3::Y,
            skin: mover.skin.max(1e-4),
            snap_distance: mover.snap_distance.max(0.0),
            normal_threshold: mover.normal_threshold.clamp(0.01, 0.99),
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height.max(0.0),
            ledge_drop: (mover.ledge_drop > 0.0).then_some(mover.ledge_drop),
            drop_through: mover.drop_through,
            mask: mover.collision_mask,
        };
        *out_contacts = move_and_slide(&mut state, &body, dt, &local_set, &config, &options)?;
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

    fn pick_ray3d(&self, _: WorldPos3d, _: Vec3, _: f32, _: u32) -> Option<RayHit3d> {
        None
    }

    fn cast_sphere3d(
        &self,
        _: WorldPos3d,
        _: f32,
        _: Vec3,
        _: f32,
        _: u32,
        _: u64,
    ) -> Option<SphereCastHit3d> {
        None
    }

    fn ground_under3d(&self, _: WorldPos3d, _: f32, _: f32, _: u32) -> Option<GroundHit3d> {
        None
    }

    fn overlap_sphere3d_slice(
        &self,
        _: WorldPos3d,
        _: f32,
        _: u32,
        _: &mut [OverlapHit3d],
    ) -> usize {
        0
    }

    fn overlap_sphere3d(&self, _: WorldPos3d, _: f32, _: u32, out_ids: &mut Vec<u64>) {
        out_ids.clear();
    }
}

static EVENT_TEST_LOCK: Mutex<()> = Mutex::new(());
static GAMEPLAY_CRUSHES: Mutex<Vec<CrushEvent3d>> = Mutex::new(Vec::new());
static POSTSIM_CRUSHES: Mutex<Vec<CrushEvent3d>> = Mutex::new(Vec::new());

fn collect_crush_gameplay(ctx: &mut SystemCtx<'_>) {
    let mut guard = GAMEPLAY_CRUSHES.lock().unwrap();
    ctx.read_events::<CrushEvent3d>(|ev| guard.push(ev));
}

fn collect_crush_postsim(ctx: &mut SystemCtx<'_>) {
    let mut guard = POSTSIM_CRUSHES.lock().unwrap();
    ctx.read_events::<CrushEvent3d>(|ev| guard.push(ev));
}

static CRUSH_SYSTEMS: &[SystemDescriptor] = &[
    SystemDescriptor::new("collect_crush_gameplay", collect_crush_gameplay)
        .in_phase(SystemPhase::Gameplay),
    SystemDescriptor::new("collect_crush_postsim", collect_crush_postsim)
        .in_phase(SystemPhase::PostSim),
];

static CRUSH_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: CRUSH_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

fn run_platform_carry_scenario(
    base_chunk: ChunkCoord,
    provide_collider_velocity: bool,
) -> (WorldTransform3d, Mover3d, Vec3, [u8; 32]) {
    let dt = 1.0_f32 / 60.0;
    let plat_vel = Vec3::new(4.0, 1.5, 0.0);
    let yaw_rate = 0.6_f32; // rad/s around +Y
    let plat_half = Vec3::new(3.0, 0.5, 3.0);

    let mut world = World::new(6301, 60, SimRole::Standalone);
    let mut runner = SimRunner::new(60.0);
    let mut backend = KinematicTestBackend::new(CHUNK_SIZE);
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    // Start near the +X chunk edge (x = 30.0) so diagonal motion (+4.0 m/s for 60 ticks = +4.0 m)
    // crosses cleanly into chunk (base.x + 1, base.y, base.z).
    let mut plat_tf = WorldTransform3d {
        chunk: base_chunk,
        local_position: Vec3::new(30.0, 1.0, 16.0),
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
        ..Default::default()
    };
    let platform = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("platform"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world.insert_component(platform, plat_tf).unwrap();
    world
        .insert_component(
            platform,
            Collider3d {
                half_extents: plat_half,
                layers: LAYER_WORLD_SOLID,
                ..Default::default()
            },
        )
        .unwrap();

    // Passenger standing off-center (+1.0 m along X from platform center) so turntable rotation
    // produces measurable tangential displacement and liftoff velocity.
    let passenger = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("passenger"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            WorldTransform3d {
                chunk: base_chunk,
                local_position: Vec3::new(31.0, 2.41, 16.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            passenger,
            Mover3d {
                radius: 0.4,
                half_height: 0.5,
                velocity: Vec3::new(0.0, -2.0, 0.0),
                snap_distance: 0.25,
                ..Default::default()
            },
        )
        .unwrap();

    // Settle onto stationary platform for 2 ticks so grounded == true & floor_entity == Some(platform).
    backend.set_box(
        platform.raw(),
        plat_tf.chunk,
        plat_tf.local_position,
        plat_tf.rotation,
        plat_half,
        Vec3::ZERO,
    );
    for _ in 0..2 {
        runner.step_tick(&mut world, &backend, &nav, false);
    }
    let settled = world.get_component::<Mover3d>(passenger).unwrap();
    assert!(settled.grounded, "passenger must settle on platform");
    assert_eq!(settled.floor_entity.get(), Some(platform));

    // Step 60 ticks while platform translates diagonally (+4.0, +1.5, 0.0) m/s and rotates around +Y.
    for tick in 0..60 {
        plat_tf.local_position += plat_vel * dt;
        plat_tf.normalize(CHUNK_SIZE);
        plat_tf.rotation = (Quat::from_rotation_y(yaw_rate * dt) * plat_tf.rotation).normalize();
        world.insert_component(platform, plat_tf).unwrap();

        let sync_vel = if provide_collider_velocity {
            plat_vel
        } else {
            Vec3::ZERO
        };
        backend.set_box(
            platform.raw(),
            plat_tf.chunk,
            plat_tf.local_position,
            plat_tf.rotation,
            plat_half,
            sync_vel,
        );

        let mut m = world.get_component::<Mover3d>(passenger).unwrap();
        m.velocity = Vec3::new(0.0, -9.81 * dt, 0.0);
        world.insert_component(passenger, m).unwrap();

        runner.step_tick(&mut world, &backend, &nav, false);

        let m_after = world.get_component::<Mover3d>(passenger).unwrap();
        assert!(
            m_after.grounded,
            "passenger must stay grounded on tick {tick}"
        );
        assert_eq!(
            m_after.floor_entity.get(),
            Some(platform),
            "passenger must stay on platform on tick {tick}"
        );
    }

    let riding_tf = world.get_component::<WorldTransform3d>(passenger).unwrap();
    let riding_mover = world.get_component::<Mover3d>(passenger).unwrap();
    let digest = world.state_digest().0;

    // Platform crossed into chunk.x == base_chunk.x + 1; passenger must follow across the boundary.
    assert_eq!(plat_tf.chunk.x, base_chunk.x + 1);
    assert_eq!(riding_tf.chunk.x, base_chunk.x + 1);

    // Check passenger tracked the rotated + translated platform offset!
    let expected_arm = plat_tf.rotation * Vec3::new(1.0, 0.0, 0.0);
    let actual_rel = WorldPos3d::new(plat_tf.chunk, plat_tf.local_position).delta_to(
        WorldPos3d::new(riding_tf.chunk, riding_tf.local_position),
        CHUNK_SIZE,
    );
    assert!(
        (actual_rel.x - expected_arm.x).abs() < 0.08
            && (actual_rel.z - expected_arm.z).abs() < 0.08,
        "passenger must follow linear + rotational displacement: actual_rel={actual_rel:?}, expected_arm={expected_arm:?}"
    );
    assert!(
        (actual_rel.y - 1.4).abs() < 0.08,
        "passenger must track vertical lift height: actual_rel.y={}",
        actual_rel.y
    );

    // Now jump off the moving + rotating platform and verify horizontal + vertical + tangential velocity inheritance!
    plat_tf.local_position += plat_vel * dt;
    plat_tf.normalize(CHUNK_SIZE);
    plat_tf.rotation = (Quat::from_rotation_y(yaw_rate * dt) * plat_tf.rotation).normalize();
    world.insert_component(platform, plat_tf).unwrap();
    backend.set_box(
        platform.raw(),
        plat_tf.chunk,
        plat_tf.local_position,
        plat_tf.rotation,
        plat_half,
        if provide_collider_velocity {
            plat_vel
        } else {
            Vec3::ZERO
        },
    );
    let mut jump_mover = world.get_component::<Mover3d>(passenger).unwrap();
    jump_mover.velocity = Vec3::new(0.0, 6.0, 0.0);
    world.insert_component(passenger, jump_mover).unwrap();

    runner.step_tick(&mut world, &backend, &nav, false);
    let liftoff_mover = world.get_component::<Mover3d>(passenger).unwrap();
    assert!(!liftoff_mover.grounded, "jumped passenger must be airborne");

    // Expected tangential velocity for arm rotated around +Y: omega x r = (0, yaw_rate, 0) x (rx, 0, rz) = (yaw_rate * rz, 0, -yaw_rate * rx)
    let expected_tangential = Vec3::new(yaw_rate * actual_rel.z, 0.0, -yaw_rate * actual_rel.x);
    let expected_vel = Vec3::new(0.0, 6.0, 0.0) + plat_vel + expected_tangential;
    assert!(
        (liftoff_mover.velocity - expected_vel).length() < 0.12,
        "liftoff velocity must inherit linear + tangential platform velocity: got {:?}, expected {:?}",
        liftoff_mover.velocity,
        expected_vel
    );

    (riding_tf, riding_mover, liftoff_mover.velocity, digest)
}

#[test]
fn moving_platform_carry_far_origin_bit_identical_and_mock_fallback() {
    let (tf_origin, _m_origin, vel_origin, digest_a) =
        run_platform_carry_scenario(ChunkCoord::ZERO, true);
    let (_, _, _, digest_b) = run_platform_carry_scenario(ChunkCoord::ZERO, true);
    assert_eq!(
        digest_a, digest_b,
        "BLAKE3 state_digest must be deterministic across runs"
    );

    let (tf_far, _m_far, vel_far, _) =
        run_platform_carry_scenario(ChunkCoord::new(30_000, 0, -30_000), true);
    assert_eq!(
        tf_origin.local_position.x.to_bits(),
        tf_far.local_position.x.to_bits(),
        "local_position.x must be bit-identical at 960 km"
    );
    assert_eq!(
        tf_origin.local_position.y.to_bits(),
        tf_far.local_position.y.to_bits(),
        "local_position.y must be bit-identical at 960 km"
    );
    assert_eq!(
        tf_origin.local_position.z.to_bits(),
        tf_far.local_position.z.to_bits(),
        "local_position.z must be bit-identical at 960 km"
    );
    assert_eq!(vel_origin.x.to_bits(), vel_far.x.to_bits());
    assert_eq!(vel_origin.y.to_bits(), vel_far.y.to_bits());
    assert_eq!(vel_origin.z.to_bits(), vel_far.z.to_bits());

    // Also verify mock-backend fallback carry when collider velocity is zero!
    let (tf_fallback, _, vel_fallback, _) = run_platform_carry_scenario(ChunkCoord::ZERO, false);
    assert!(
        (tf_fallback.local_position - tf_origin.local_position).length() < 0.05,
        "mock-backend fallback carry must match native carry without double-carrying"
    );
    assert!(
        (vel_fallback - vel_origin).length() < 0.1,
        "mock-backend fallback liftoff velocity must inherit platform linear + tangential velocity"
    );
}

#[test]
fn crush_detection_rising_lift_descending_crusher_and_closing_door() {
    let _guard = EVENT_TEST_LOCK.lock().unwrap();
    let dt = 1.0_f32 / 60.0;
    let nav = EmptySpatialNavBackend {
        chunk_size: CHUNK_SIZE,
    };

    // -------------------------------------------------------------------------
    // Geometry 1: Rising lift (`from_carrier == true`) pressing passenger into overhead ceiling
    // -------------------------------------------------------------------------
    GAMEPLAY_CRUSHES.lock().unwrap().clear();
    POSTSIM_CRUSHES.lock().unwrap().clear();
    {
        let mut world = World::new(6310, 60, SimRole::Standalone);
        world.apply_logic_module(&CRUSH_VTABLE).unwrap();
        let mut runner = SimRunner::new(60.0);
        let mut backend = KinematicTestBackend::new(CHUNK_SIZE);

        let lift_half = Vec3::new(1.5, 0.5, 1.5); // width 3.0 m > 2 * 0.4 m
        let ceiling_half = Vec3::new(3.0, 0.5, 3.0);

        let ceiling = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("ceiling"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        backend.set_box(
            ceiling.raw(),
            ChunkCoord::ZERO,
            Vec3::new(16.0, 3.6, 16.0), // bottom at y = 3.1
            Quat::IDENTITY,
            ceiling_half,
            Vec3::ZERO,
        );

        let lift = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("rising_lift"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        let mut lift_tf = WorldTransform3d {
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::new(16.0, 0.5, 16.0), // top at y = 1.0
            ..Default::default()
        };
        world.insert_component(lift, lift_tf).unwrap();
        world
            .insert_component(
                lift,
                Collider3d {
                    half_extents: lift_half,
                    layers: LAYER_WORLD_SOLID,
                    ..Default::default()
                },
            )
            .unwrap();

        let passenger = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("passenger"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                passenger,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(16.0, 1.91, 16.0), // total capsule height = 1.8 m (center at 1.91)
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                passenger,
                Mover3d {
                    radius: 0.4,
                    half_height: 0.5,
                    velocity: Vec3::new(0.0, -2.0, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();

        backend.set_box(
            lift.raw(),
            lift_tf.chunk,
            lift_tf.local_position,
            Quat::IDENTITY,
            lift_half,
            Vec3::ZERO,
        );
        for _ in 0..2 {
            runner.step_tick(&mut world, &backend, &nav, false);
        }
        assert_eq!(
            world
                .get_component::<Mover3d>(passenger)
                .unwrap()
                .floor_entity
                .get(),
            Some(lift)
        );

        let lift_vel = Vec3::new(0.0, 6.0, 0.0);
        for _ in 0..30 {
            lift_tf.local_position += lift_vel * dt;
            world.insert_component(lift, lift_tf).unwrap();
            backend.set_box(
                lift.raw(),
                lift_tf.chunk,
                lift_tf.local_position,
                Quat::IDENTITY,
                lift_half,
                lift_vel,
            );
            runner.step_tick(&mut world, &backend, &nav, false);
            if !GAMEPLAY_CRUSHES.lock().unwrap().is_empty() {
                break;
            }
        }

        let gp = GAMEPLAY_CRUSHES.lock().unwrap().clone();
        let ps = POSTSIM_CRUSHES.lock().unwrap().clone();
        assert!(
            !gp.is_empty(),
            "rising lift must emit CrushEvent3d to Gameplay"
        );
        assert_eq!(
            gp, ps,
            "Gameplay and PostSim must receive identical CrushEvent3d"
        );
        let ev = gp[0];
        assert_eq!(ev.victim.get(), Some(passenger));
        assert_eq!(ev.crusher.get(), Some(lift));
        assert_eq!(ev.support_entity.get(), Some(lift));
        assert!(
            ev.from_carrier,
            "rising lift crush must set from_carrier == true"
        );
    }

    // -------------------------------------------------------------------------
    // Geometry 2: Descending crusher (`from_carrier == false`) pressing mover into floor
    // -------------------------------------------------------------------------
    GAMEPLAY_CRUSHES.lock().unwrap().clear();
    POSTSIM_CRUSHES.lock().unwrap().clear();
    {
        let mut world = World::new(6311, 60, SimRole::Standalone);
        world.apply_logic_module(&CRUSH_VTABLE).unwrap();
        let mut runner = SimRunner::new(60.0);
        let mut backend = KinematicTestBackend::new(CHUNK_SIZE);

        let floor_half = Vec3::new(4.0, 0.5, 4.0);
        let crusher_half = Vec3::new(1.5, 0.5, 1.5);

        let floor = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("floor"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        backend.set_box(
            floor.raw(),
            ChunkCoord::ZERO,
            Vec3::new(16.0, 0.5, 16.0), // top at y = 1.0
            Quat::IDENTITY,
            floor_half,
            Vec3::ZERO,
        );

        let crusher = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("descending_crusher"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        let mut crusher_tf = WorldTransform3d {
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::new(16.0, 3.6, 16.0), // bottom at y = 3.1
            ..Default::default()
        };
        world.insert_component(crusher, crusher_tf).unwrap();
        world
            .insert_component(
                crusher,
                Collider3d {
                    half_extents: crusher_half,
                    layers: LAYER_WORLD_SOLID,
                    ..Default::default()
                },
            )
            .unwrap();

        let victim = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("victim"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                victim,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(16.0, 1.91, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                victim,
                Mover3d {
                    radius: 0.4,
                    half_height: 0.5,
                    velocity: Vec3::new(0.0, -2.0, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();

        backend.set_box(
            crusher.raw(),
            crusher_tf.chunk,
            crusher_tf.local_position,
            Quat::IDENTITY,
            crusher_half,
            Vec3::ZERO,
        );
        for _ in 0..2 {
            runner.step_tick(&mut world, &backend, &nav, false);
        }

        let crusher_vel = Vec3::new(0.0, -6.0, 0.0);
        for _ in 0..30 {
            crusher_tf.local_position += crusher_vel * dt;
            world.insert_component(crusher, crusher_tf).unwrap();
            backend.set_box(
                crusher.raw(),
                crusher_tf.chunk,
                crusher_tf.local_position,
                Quat::IDENTITY,
                crusher_half,
                crusher_vel,
            );
            runner.step_tick(&mut world, &backend, &nav, false);
            if !GAMEPLAY_CRUSHES.lock().unwrap().is_empty() {
                break;
            }
        }

        let gp = GAMEPLAY_CRUSHES.lock().unwrap().clone();
        let ps = POSTSIM_CRUSHES.lock().unwrap().clone();
        assert!(
            !gp.is_empty(),
            "descending crusher must emit CrushEvent3d to Gameplay"
        );
        assert_eq!(gp, ps);
        let ev = gp[0];
        assert_eq!(ev.victim.get(), Some(victim));
        assert_eq!(ev.crusher.get(), Some(crusher));
        assert_eq!(ev.support_entity.get(), Some(floor));
        assert!(
            !ev.from_carrier,
            "descending crusher must set from_carrier == false"
        );
    }

    // -------------------------------------------------------------------------
    // Geometry 3: Closing horizontal door — unobstructed push-out (no crush), then trapped against wall (crush!)
    // -------------------------------------------------------------------------
    let run_door = || -> ([u8; 32], Vec<CrushEvent3d>, Vec<CrushEvent3d>, f32) {
        GAMEPLAY_CRUSHES.lock().unwrap().clear();
        POSTSIM_CRUSHES.lock().unwrap().clear();

        let mut world = World::new(6312, 60, SimRole::Standalone);
        world.apply_logic_module(&CRUSH_VTABLE).unwrap();
        let mut runner = SimRunner::new(60.0);
        let mut backend = KinematicTestBackend::new(CHUNK_SIZE);

        // Floor across x=[10..22]
        let floor = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("floor"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        backend.set_box(
            floor.raw(),
            ChunkCoord::ZERO,
            Vec3::new(16.0, 0.5, 16.0),
            Quat::IDENTITY,
            Vec3::new(6.0, 0.5, 4.0),
            Vec3::ZERO,
        );

        // Static wall at x=19.0 (left face at x = 18.0)
        let wall = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_STATIC,
                Some("wall"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        backend.set_box(
            wall.raw(),
            ChunkCoord::ZERO,
            Vec3::new(19.0, 2.5, 16.0),
            Quat::IDENTITY,
            Vec3::new(1.0, 2.0, 3.0),
            Vec3::ZERO,
        );

        // Closing door starting at x=14.0 (right face at x=15.0) moving +X toward victim at x=15.6
        let door_half = Vec3::new(1.0, 2.0, 2.0);
        let door = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("closing_door"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        let mut door_tf = WorldTransform3d {
            chunk: ChunkCoord::ZERO,
            local_position: Vec3::new(14.0, 2.5, 16.0),
            ..Default::default()
        };
        world.insert_component(door, door_tf).unwrap();
        world
            .insert_component(
                door,
                Collider3d {
                    half_extents: door_half,
                    layers: LAYER_WORLD_SOLID,
                    ..Default::default()
                },
            )
            .unwrap();

        let victim = world
            .spawn_immediate(
                None,
                EntityFlags::DEFAULT_ACTOR,
                Some("victim"),
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(
                victim,
                WorldTransform3d {
                    chunk: ChunkCoord::ZERO,
                    local_position: Vec3::new(15.6, 1.91, 16.0),
                    ..Default::default()
                },
            )
            .unwrap();
        world
            .insert_component(
                victim,
                Mover3d {
                    radius: 0.4,
                    half_height: 0.5,
                    velocity: Vec3::new(0.0, -2.0, 0.0),
                    ..Default::default()
                },
            )
            .unwrap();

        backend.set_box(
            door.raw(),
            door_tf.chunk,
            door_tf.local_position,
            Quat::IDENTITY,
            door_half,
            Vec3::ZERO,
        );
        for _ in 0..2 {
            runner.step_tick(&mut world, &backend, &nav, false);
        }

        // Phase A: Door advances +1.2 m (right face 15.0 -> 16.2): unobstructed push-out must move victim
        // forward WITHOUT emitting CrushEvent3d!
        let door_vel = Vec3::new(4.8, 0.0, 0.0); // 0.08 m/tick
        for _ in 0..15 {
            door_tf.local_position += door_vel * dt;
            world.insert_component(door, door_tf).unwrap();
            backend.set_box(
                door.raw(),
                door_tf.chunk,
                door_tf.local_position,
                Quat::IDENTITY,
                door_half,
                door_vel,
            );
            runner.step_tick(&mut world, &backend, &nav, false);
        }
        let pushed_x = world
            .get_component::<WorldTransform3d>(victim)
            .unwrap()
            .local_position
            .x;
        assert!(
            pushed_x > 16.3,
            "unobstructed closing door should push victim forward, x={pushed_x}"
        );
        assert!(
            GAMEPLAY_CRUSHES.lock().unwrap().is_empty(),
            "unobstructed push-out must NOT emit CrushEvent3d"
        );

        // Phase B: Door continues closing until victim is pinned against wall at x=18.0 -> CrushEvent3d!
        for _ in 0..25 {
            door_tf.local_position += door_vel * dt;
            world.insert_component(door, door_tf).unwrap();
            backend.set_box(
                door.raw(),
                door_tf.chunk,
                door_tf.local_position,
                Quat::IDENTITY,
                door_half,
                door_vel,
            );
            runner.step_tick(&mut world, &backend, &nav, false);
            if !GAMEPLAY_CRUSHES.lock().unwrap().is_empty() {
                break;
            }
        }

        let gp = GAMEPLAY_CRUSHES.lock().unwrap().clone();
        let ps = POSTSIM_CRUSHES.lock().unwrap().clone();
        assert!(
            !gp.is_empty(),
            "trapped closing door must emit CrushEvent3d"
        );
        assert_eq!(gp, ps);
        assert_eq!(gp[0].victim.get(), Some(victim));
        assert_eq!(gp[0].crusher.get(), Some(door));
        assert!(!gp[0].from_carrier);
        (world.state_digest().0, gp, ps, pushed_x)
    };

    let (digest_1, gp_1, ps_1, _) = run_door();
    let (digest_2, gp_2, ps_2, _) = run_door();
    assert_eq!(
        digest_1, digest_2,
        "crush scenario BLAKE3 digest must be deterministic"
    );
    assert_eq!(gp_1, gp_2);
    assert_eq!(ps_1, ps_2);
}
