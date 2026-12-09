//! Tests for `#[derive(ClientIntent)]` (`NET-4`), `replication_schema_digest` (`NET-3`),
//! `spawn_replicated_with_id` (`NET-7`), and `SystemDomain::Presentation` local entity
//! namespace & server-entity mutation guards (`NET-9`).

use mycelium_api::prelude::*;
use mycelium_ecs::{StepOutcome, World};

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "net_score", replicated)]
#[repr(C)]
struct NetScore {
    pub points: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
#[component(slug = "vfx_particle")]
#[repr(C)]
struct VfxParticle {
    pub ttl: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ClientIntent)]
#[client_intent(slug = "award_points")]
#[repr(C)]
struct AwardPointsIntent {
    pub delta: i32,
}

fn send_intent_in_presim(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 1 {
        ctx.send_intent_as(7, AwardPointsIntent { delta: 25 });
    }
}

fn handle_intent_in_authority(ctx: &mut SystemCtx<'_>) {
    let mut total_delta = 0;
    ctx.read_intents::<AwardPointsIntent>(|player, intent| {
        if player == 7 {
            total_delta += intent.delta;
        }
    });
    if total_delta != 0 {
        ctx.for_each_mut::<NetScore>(|_id, score| {
            score.points += total_delta;
        });
    }
}

fn presentation_vfx_sys(ctx: &mut SystemCtx<'_>) {
    if ctx.tick() == 1 {
        let e = ctx
            .spawn()
            .with(VfxParticle { ttl: 1.0 })
            .with(NetScore { points: 999 })
            .id();
        assert!(
            e.is_local(),
            "Presentation spawn must use LOCAL_SLOT_BIT namespace"
        );
    } else {
        let mut to_despawn = Vec::new();
        ctx.for_each_mut::<VfxParticle>(|id, p| {
            p.ttl -= 0.5;
            if p.ttl <= 0.0 {
                to_despawn.push(id);
            }
        });
        for id in to_despawn {
            ctx.despawn(id);
        }
    }
}

export_game!(
    components: [NetScore, VfxParticle],
    events: [],
    tuners: [],
    intents: [AwardPointsIntent],
    systems: [
        SystemDescriptor::new("send_intent_in_presim", send_intent_in_presim)
            .in_phase(SystemPhase::PreSim)
            .in_domain(SystemDomain::Predicted),
        SystemDescriptor::new("handle_intent_in_authority", handle_intent_in_authority)
            .in_phase(SystemPhase::Gameplay)
            .in_domain(SystemDomain::Authority),
        SystemDescriptor::new("presentation_vfx_sys", presentation_vfx_sys)
            .in_phase(SystemPhase::PostSim)
            .in_domain(SystemDomain::Presentation),
    ],
    procgen: [],
    probes: [],
);

#[test]
fn client_intent_standalone_and_client_server_roundtrip_and_local_entities() {
    // 1. Standalone runs Predicted + Authority + Presentation seamlessly.
    let mut standalone = World::new(1, 60, SimRole::Standalone);
    standalone.apply_logic_module(logic_vtable()).unwrap();
    let server_actor = standalone
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("hero"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    assert!(!server_actor.is_local());
    standalone
        .insert_component(server_actor, NetScore { points: 10 })
        .unwrap();

    standalone.step();
    assert_eq!(
        standalone.get_component::<NetScore>(server_actor),
        Some(NetScore { points: 35 })
    );
    // Local VFX entity was spawned with LOCAL_SLOT_BIT + LOCAL_ONLY; authoritative replicated digest ignores it!
    assert_eq!(standalone.entities().live_count(), 2);

    // 2. Client queues outbound intent instead of running Authority system; Server validates & executes it.
    let mut client = World::new(1, 60, SimRole::Client);
    client.apply_logic_module(logic_vtable()).unwrap();
    let mut server = World::new(1, 60, SimRole::Server);
    server.apply_logic_module(logic_vtable()).unwrap();
    assert_eq!(
        client.replication_schema_digest(),
        server.replication_schema_digest()
    );

    let rep_id = EntityId::new(42, 3).unwrap();
    server
        .spawn_replicated_with_id(
            rep_id,
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("rep"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    server
        .insert_component(rep_id, NetScore { points: 10 })
        .unwrap();

    client
        .spawn_replicated_with_id(
            rep_id,
            None,
            EntityFlags::DEFAULT_ACTOR,
            Some("rep"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    client
        .insert_component(rep_id, NetScore { points: 10 })
        .unwrap();

    client.step();
    // Authority system did NOT run on client, so rep_id still has 10 points until replicated,
    // while Presentation spawned a non-colliding local entity!
    assert_eq!(
        client.get_component::<NetScore>(rep_id),
        Some(NetScore { points: 10 })
    );
    let mut outbound = Vec::new();
    client.drain_outbound_intents(&mut outbound);
    assert_eq!(outbound.len(), 1);

    for item in outbound {
        server
            .push_validated_client_intent(item.player, item.slug_hash, &item.payload)
            .unwrap();
    }
    server.step();
    assert_eq!(
        server.get_component::<NetScore>(rep_id),
        Some(NetScore { points: 35 })
    );
}

fn illegal_presentation_mut(ctx: &mut SystemCtx<'_>) {
    ctx.for_each_mut::<NetScore>(|_id, s| {
        s.points = -1;
    });
}

mod illegal_mod {
    use super::*;
    export_game!(
        components: [NetScore],
        events: [],
        tuners: [],
        systems: [
            SystemDescriptor::new("illegal_presentation_mut", illegal_presentation_mut)
                .in_phase(SystemPhase::PostSim)
                .in_domain(SystemDomain::Presentation),
        ],
        procgen: [],
        probes: [],
    );
}

#[test]
fn presentation_mutating_server_replicated_component_traps_in_standalone_and_client() {
    for role in [SimRole::Standalone, SimRole::Client] {
        let mut world = World::new(1, 60, role);
        world
            .apply_logic_module(illegal_mod::logic_vtable())
            .unwrap();
        let server_e = EntityId::new(5, 1).unwrap();
        world
            .spawn_replicated_with_id(
                server_e,
                None,
                EntityFlags::DEFAULT_ACTOR,
                None,
                LineageId::DYNAMIC,
            )
            .unwrap();
        world
            .insert_component(server_e, NetScore { points: 100 })
            .unwrap();

        let outcome = world.step_transactional();
        match outcome {
            StepOutcome::Panicked {
                system_slug,
                message,
            } => {
                assert_eq!(system_slug, "illegal_presentation_mut");
                assert!(message.contains("NET-9 violation"), "got: {message}");
            }
            other => panic!("expected NET-9 panic trap in {role:?}, got {other:?}"),
        }
        // Transactional rollback preserved original score!
        assert_eq!(
            world.get_component::<NetScore>(server_e),
            Some(NetScore { points: 100 })
        );
    }
}
