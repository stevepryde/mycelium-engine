//! 2D kinematic mover stepping and transactional panic rollback integration test (`PHYS-4`, `HOT-4`).

use glam::Vec2;
use mycelium_api::prelude::*;
use mycelium_api::{
    EmptySpatialNavBackend, GroundHit3d, LogicModuleHeader, LogicVTable, OverlapHit3d, RayHit3d,
    SpatialQueryBackend, SphereCastHit3d, WorldPos3d,
};
use mycelium_ecs::{StepOutcome, World};
use sgl_physics::{
    Collider, ColliderSet, Contacts, MoverConfig, MoverOptions, MoverSettings, MoverState, Shape,
    Unanswered, move_and_slide,
};

use mycelium_sim::SimRunner;

struct Mock2dBackend {
    colliders_2d: ColliderSet<Vec2>,
}

impl Mock2dBackend {
    fn new() -> Self {
        let mut colliders_2d = ColliderSet::new(4.0);
        colliders_2d.insert(Collider::new(
            10,
            Shape::Box {
                half: Vec2::new(50.0, 5.0),
            },
            Vec2::new(0.0, -5.0),
        ));
        Self { colliders_2d }
    }
}

impl SpatialQueryBackend for Mock2dBackend {
    fn chunk_size(&self) -> f32 {
        32.0
    }

    fn step_mover3d(
        &self,
        _base_chunk: ChunkCoord,
        local_pos: Vec3,
        mover: &Mover3d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec3>,
    ) -> Result<MoverState<Vec3>, Unanswered> {
        *out_contacts = Contacts::default();
        Ok(MoverState {
            position: local_pos + mover.velocity * dt,
            velocity: mover.velocity,
            floor: None,
        })
    }

    fn step_mover2d(
        &self,
        pos: Vec2,
        mover: &Mover2d,
        dt: f32,
        _ignore_collider_id: u64,
        out_contacts: &mut Contacts<Vec2>,
    ) -> Result<MoverState<Vec2>, Unanswered> {
        let mut state = MoverState {
            position: pos,
            velocity: mover.velocity,
            floor: if mover.grounded {
                Some(sgl_physics::Floor {
                    normal: Vec2::Y,
                    id: 0,
                })
            } else {
                None
            },
        };
        let body = Shape::Box {
            half: mover.half_extents,
        };
        let config = MoverConfig::new(MoverSettings {
            up: Vec2::Y,
            skin: mover.skin,
            snap_distance: mover.snap_distance,
            normal_threshold: 0.7,
            block_epsilon: 1e-4,
        });
        let options = MoverOptions {
            step_height: mover.step_height,
            ledge_drop: None,
            drop_through: false,
            mask: mover.collision_mask,
        };
        let contacts =
            move_and_slide(&mut state, &body, dt, &self.colliders_2d, &config, &options)?;
        *out_contacts = contacts;
        Ok(state)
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

fn panicking_gameplay(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 2 {
        panic!("deliberate test panic");
    }
}

static PANIC_SYSTEMS: &[SystemDescriptor] =
    &[
        SystemDescriptor::new("panicking_gameplay", panicking_gameplay)
            .in_phase(SystemPhase::Gameplay),
    ];

static PANIC_VTABLE: LogicVTable = LogicVTable {
    header: LogicModuleHeader::current(),
    components: &[],
    events: &[],
    tuners: &[],
    intents: &[],
    systems: PANIC_SYSTEMS,
    procgen_stages: &[],
    procedural_models: None,
    probes: &[],
};

#[test]
fn mover2d_steps_against_colliders_and_transactional_panic_rolls_back_mover() {
    let mut world = World::new(7, 60, SimRole::Standalone);
    world.apply_logic_module(&PANIC_VTABLE).unwrap();

    let backend = Mock2dBackend::new();
    let nav = EmptySpatialNavBackend::default();
    let mut runner = SimRunner::new(60.0);

    let e2d = world
        .spawn_immediate(None, EntityFlags::DEFAULT_ACTOR, None, LineageId::DYNAMIC)
        .unwrap();
    world
        .insert_component(
            e2d,
            Transform2d {
                position: Vec2::new(0.0, 8.10),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            e2d,
            Mover2d {
                velocity: Vec2::new(6.0, -10.0),
                half_extents: Vec2::splat(8.0),
                skin: 0.05,
                ..Default::default()
            },
        )
        .unwrap();

    let out1 = runner.step_tick(&mut world, &backend, &nav, true);
    assert_eq!(out1, StepOutcome::Ok { tick: 1 });
    let pos_after_1 = world.get_component::<Transform2d>(e2d).unwrap().position;
    assert!(pos_after_1.x > 0.0);
    assert!(world.get_component::<Mover2d>(e2d).unwrap().grounded);

    let digest_after_1 = world.state_digest();

    let out2 = runner.step_tick(&mut world, &backend, &nav, true);
    assert!(matches!(out2, StepOutcome::Panicked { .. }));
    assert_eq!(world.state_digest(), digest_after_1);
    assert_eq!(
        world.get_component::<Transform2d>(e2d).unwrap().position,
        pos_after_1
    );
}
