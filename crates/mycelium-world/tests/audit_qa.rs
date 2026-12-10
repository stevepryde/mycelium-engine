//! `AGT-8`: Deterministic spatial, NavMesh, and lighting/visual QA auditing tests.

use glam::Vec3;
use mycelium_api::builtins::{
    AuditPlacement3d, Collider3d, DirectionalLight3d, Environment3d, Mesh3d, NavLink3d,
    WorldTransform3d,
};
use mycelium_api::{
    ChunkGenCtx, ChunkGenOutput, NavQueryBackend, ProcGenDescriptor, ProcMeshData, SimRole,
    TerrainSample, WorldPos3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, LineageId};
use mycelium_world::{AuditBounds, AuditLintKind, OriginKind, VisualHealthInput, WorldManager};

fn add_box_top_and_sides(
    positions: &mut Vec<[f32; 3]>,
    indices: &mut Vec<u32>,
    min: Vec3,
    max: Vec3,
) {
    let mut add_quad = |a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
        let base = positions.len() as u32;
        positions.push(a.to_array());
        positions.push(b.to_array());
        positions.push(c.to_array());
        positions.push(d.to_array());
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    };
    add_quad(
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(max.x, max.y, min.z),
    );
    add_quad(
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(min.x, max.y, min.z),
    );
    add_quad(
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(max.x, max.y, max.z),
    );
    add_quad(
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
    );
    add_quad(
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    );
}

fn flat_terrain_with_optional_island(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 0,
        };
        17 * 17
    ];

    if ctx.chunk == ChunkCoord::new(1, 0, 1) {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        add_box_top_and_sides(
            &mut positions,
            &mut indices,
            Vec3::new(6.0, 3.5, 6.0),
            Vec3::new(10.0, 4.0, 10.0),
        );
        out.meshes.push(ProcMeshData {
            tag: "isolated_platform",
            normals: vec![[0.0, 1.0, 0.0]; positions.len()],
            uvs: vec![[0.0, 0.0]; positions.len()],
            colors: vec![[180, 180, 180, 255]; positions.len()],
            positions,
            indices,
            walkable_collider: true,
            ..Default::default()
        });
    }
}

fn flat_terrain_clean(_ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    out.height_grid_resolution = 17;
    out.height_samples = vec![
        TerrainSample {
            height: 0.0,
            material_id: 0,
        };
        17 * 17
    ];
}

#[test]
fn audit_region_detects_floating_penetration_zfighting_nav_and_clears_when_fixed() {
    let mut world = World::new(7, 60, mycelium_api::SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 7);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "audit_stage",
        priority: 0,
        generate: flat_terrain_with_optional_island,
    }]);

    let crate_prefab = r#"
(
    slug: "wooden_crate",
    components: {
        "world_transform3d": { "local_position": [0.0, 0.5, 0.0] },
        "collider3d": { "half_extents": [0.5, 0.5, 0.5] },
        "mesh3d": { "primitive_kind": 0, "visible": true },
    },
)
"#;
    mgr.prefabs
        .load_prefab_ron("prefabs/wooden_crate.prefab.ron", crate_prefab)
        .expect("load crate prefab");

    for z in 0..=1 {
        for x in 0..=1 {
            mgr.queue_chunk(ChunkCoord::new(x, 0, z));
        }
    }
    mgr.flush_all_pending_for_tests(&mut world);

    // 1. Floating crate 0.25 m above y = 0.0 ground (center y = 0.75 for half_extents.y = 0.5).
    let floating_crate = mgr
        .prefabs
        .spawn_prefab_at(
            "wooden_crate",
            &mut world,
            &mut mgr.lineage,
            Some(WorldPos3d::new(
                ChunkCoord::new(0, 0, 0),
                Vec3::new(8.0, 0.75, 8.0),
            )),
            None,
        )
        .expect("spawn floating crate");
    let floating_lineage = world.entities().get(floating_crate).unwrap().lineage;
    assert!(matches!(
        mgr.lineage.origin(floating_lineage),
        Some(OriginKind::Prefab { prefab_slug, .. }) if prefab_slug == "wooden_crate"
    ));

    // 2. Solid penetration: two static crates overlapping by 0.30 m on X (centers 0.70 m apart).
    let pen_a = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("pen_a"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            pen_a,
            WorldTransform3d {
                chunk: ChunkCoord::new(1, 0, 0),
                local_position: Vec3::new(10.0, 0.5, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(pen_a, Collider3d::default())
        .unwrap();
    world.insert_component(pen_a, Mesh3d::default()).unwrap();

    let pen_b = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("pen_b"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            pen_b,
            WorldTransform3d {
                chunk: ChunkCoord::new(1, 0, 0),
                local_position: Vec3::new(10.7, 0.5, 10.0),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(pen_b, Collider3d::default())
        .unwrap();
    world.insert_component(pen_b, Mesh3d::default()).unwrap();

    // 3. Coplanar Z-fighting: two static meshes shifted by 0.0005 m.
    let zf_a = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("zf_a"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            zf_a,
            WorldTransform3d {
                chunk: ChunkCoord::new(0, 0, 1),
                local_position: Vec3::new(14.0, 0.5, 14.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(zf_a, Mesh3d::default()).unwrap();

    let zf_b = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("zf_b"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            zf_b,
            WorldTransform3d {
                chunk: ChunkCoord::new(0, 0, 1),
                local_position: Vec3::new(14.0, 0.5005, 14.0),
                ..Default::default()
            },
        )
        .unwrap();
    world.insert_component(zf_b, Mesh3d::default()).unwrap();

    let bounds = AuditBounds::ChunkBox {
        min: ChunkCoord::new(0, 0, 0),
        max: ChunkCoord::new(1, 0, 1),
    };
    let report = mgr.audit_region(&world, &bounds, None);

    assert!(!report.passed);
    assert_eq!(report.chunks_checked, 4);
    assert_eq!(report.entities_checked, 5);

    let float_finding = report
        .findings
        .iter()
        .find(|f| f.kind == AuditLintKind::FloatingProp && f.entity == Some(floating_crate.raw()))
        .expect("expected FloatingProp finding for floating_crate");
    assert!((float_finding.metric_metres - 0.25).abs() < 1e-3);
    assert_eq!(float_finding.lineage, floating_lineage);

    let pen_finding = report
        .findings
        .iter()
        .find(|f| f.kind == AuditLintKind::SolidPenetration)
        .expect("expected SolidPenetration finding");
    assert!((pen_finding.metric_metres - 0.3).abs() < 1e-3);
    assert_eq!(pen_finding.entity, Some(pen_a.raw()));
    assert_eq!(pen_finding.secondary_entity, Some(pen_b.raw()));

    // Ensure the solid penetration pair did NOT produce a spurious CoplanarZFighting lint.
    assert!(
        !report
            .findings
            .iter()
            .any(|f| f.kind == AuditLintKind::CoplanarZFighting
                && f.entity == Some(pen_a.raw())
                && f.secondary_entity == Some(pen_b.raw()))
    );

    let zf_finding = report
        .findings
        .iter()
        .find(|f| f.kind == AuditLintKind::CoplanarZFighting)
        .expect("expected CoplanarZFighting finding");
    assert!(zf_finding.metric_metres < 0.002);
    assert_eq!(zf_finding.entity, Some(zf_a.raw()));
    assert_eq!(zf_finding.secondary_entity, Some(zf_b.raw()));

    assert!(report.nav_islands.island_count >= 2);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == AuditLintKind::NavMeshDefect)
    );

    // Fix all defects:
    // 1. Ground the floating crate onto y = 0.0 (center y = 0.5).
    let mut crate_wt = world
        .get_component::<WorldTransform3d>(floating_crate)
        .unwrap();
    crate_wt.local_position.y = 0.5;
    world.insert_component(floating_crate, crate_wt).unwrap();

    // 2. Separate penetrating crates cleanly (1.05 m apart).
    let mut pen_b_wt = world.get_component::<WorldTransform3d>(pen_b).unwrap();
    pen_b_wt.local_position.x = 11.05;
    world.insert_component(pen_b, pen_b_wt).unwrap();

    // 3. Remove duplicate z-fighting mesh.
    world.despawn_immediate(zf_b);

    // 4. Rebuild chunk (1, 0, 1) without the isolated platform to resolve NavMeshDefect.
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "audit_stage_clean",
        priority: 0,
        generate: flat_terrain_clean,
    }]);
    mgr.queue_chunk(ChunkCoord::new(1, 0, 1));
    mgr.flush_all_pending_for_tests(&mut world);

    let clean = mgr.audit_region(&world, &bounds, None);
    assert!(
        clean.passed,
        "expected clean audit, got {:?}",
        clean.findings
    );
    assert!(clean.findings.is_empty());
    assert_eq!(clean.nav_islands.island_count, 1);
}

#[test]
fn audit_bounds_volumes_and_lighting_visual_health() {
    let mut world = World::new(19, 60, mycelium_api::SimRole::Standalone);
    let mgr = WorldManager::new(32.0, 19);

    let box_b = AuditBounds::BoxVolume {
        center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(31.0, 1.0, 10.0)),
        half_extents: Vec3::splat(2.0),
    };
    assert!(box_b.contains_pos(
        WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(0.5, 1.0, 10.0)),
        32.0
    ));
    assert!(!box_b.contains_pos(
        WorldPos3d::new(ChunkCoord::new(1, 0, 0), Vec3::new(2.0, 1.0, 10.0)),
        32.0
    ));
    assert_eq!(
        box_b.chunk_range(32.0),
        (ChunkCoord::new(0, -1, 0), ChunkCoord::new(1, 0, 0))
    );

    let cyl_b = AuditBounds::CylinderVolume {
        center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(10.0, 2.0, 10.0)),
        radius: 3.0,
        half_height: 1.5,
    };
    assert!(cyl_b.contains_pos(
        WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(12.0, 3.0, 10.0)),
        32.0
    ));
    assert!(!cyl_b.contains_pos(
        WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(10.0, 4.0, 10.0)),
        32.0
    ));

    let sph_b = AuditBounds::SphereVolume {
        center: WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(10.0, 2.0, 10.0)),
        radius: 2.0,
    };
    assert!(sph_b.contains_pos(
        WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(11.0, 3.0, 10.0)),
        32.0
    ));
    assert!(!sph_b.contains_pos(
        WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(11.5, 3.5, 10.0)),
        32.0
    ));

    // Pitch-black unlit + extreme exposure + visual blowout
    world.set_tuner(Environment3d {
        hemisphere_intensity: 0.0,
        exposure_stops: 10.0,
        ..Default::default()
    });
    let visual = VisualHealthInput {
        mean_luminance: 0.01,
        dark_pixel_ratio: 0.96,
        clipped_pixel_ratio: 0.40,
        triangle_count: 1000,
        draw_calls: 10,
        gpu_frame_ms: Some(1.2),
    };
    let bounds = AuditBounds::ChunkBox {
        min: ChunkCoord::ZERO,
        max: ChunkCoord::ZERO,
    };
    let bad = mgr.audit_region(&world, &bounds, Some(&visual));
    assert!(!bad.passed);
    let lighting_count = bad
        .findings
        .iter()
        .filter(|f| f.kind == AuditLintKind::LightingExposure)
        .count();
    assert_eq!(lighting_count, 4);

    // Fix lighting with active directional light + valid exposure + healthy visual metrics.
    let sun = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("sun"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(sun, DirectionalLight3d::default())
        .unwrap();
    world.set_tuner(Environment3d {
        hemisphere_intensity: 0.0,
        exposure_stops: 0.0,
        ..Default::default()
    });
    let good_visual = VisualHealthInput {
        mean_luminance: 0.45,
        dark_pixel_ratio: 0.10,
        clipped_pixel_ratio: 0.02,
        triangle_count: 1000,
        draw_calls: 10,
        gpu_frame_ms: Some(1.2),
    };
    let ok = mgr.audit_region(&world, &bounds, Some(&good_visual));
    assert!(
        ok.passed,
        "expected clean lighting audit, got {:?}",
        ok.findings
    );
}

fn gen_indoor_room_with_roof_and_mezzanine(ctx: &mut ChunkGenCtx, out: &mut ChunkGenOutput) {
    if ctx.chunk != ChunkCoord::ZERO {
        return;
    }
    // Lower indoor floor at y = 0.0 (walkable)
    let mut floor_pos = Vec::new();
    let mut floor_idx = Vec::new();
    add_box_top_and_sides(
        &mut floor_pos,
        &mut floor_idx,
        Vec3::new(2.0, -0.5, 2.0),
        Vec3::new(28.0, 0.0, 28.0),
    );
    out.meshes.push(ProcMeshData {
        tag: "indoor_floor",
        normals: vec![[0.0, 1.0, 0.0]; floor_pos.len()],
        uvs: vec![[0.0, 0.0]; floor_pos.len()],
        colors: vec![[180, 180, 180, 255]; floor_pos.len()],
        positions: floor_pos,
        indices: floor_idx,
        walkable_collider: true,
        nav_walkable: true,
        ..Default::default()
    });

    // Upper mezzanine platform at y = 4.0 (walkable, reached via lift NavLink3d)
    let mut mezz_pos = Vec::new();
    let mut mezz_idx = Vec::new();
    add_box_top_and_sides(
        &mut mezz_pos,
        &mut mezz_idx,
        Vec3::new(18.0, 3.6, 18.0),
        Vec3::new(26.0, 4.0, 26.0),
    );
    out.meshes.push(ProcMeshData {
        tag: "mezzanine",
        normals: vec![[0.0, 1.0, 0.0]; mezz_pos.len()],
        uvs: vec![[0.0, 0.0]; mezz_pos.len()],
        colors: vec![[180, 180, 180, 255]; mezz_pos.len()],
        positions: mezz_pos,
        indices: mezz_idx,
        walkable_collider: true,
        nav_walkable: true,
        ..Default::default()
    });

    // Exterior shadow-sealing roof slab at y = 9.0 (`walkable_collider: true` for bullets/physics,
    // `nav_walkable: false` so it never creates an unplayable roof NavMesh island).
    let mut roof_pos = Vec::new();
    let mut roof_idx = Vec::new();
    add_box_top_and_sides(
        &mut roof_pos,
        &mut roof_idx,
        Vec3::new(2.0, 8.65, 2.0),
        Vec3::new(28.0, 9.0, 28.0),
    );
    out.meshes.push(ProcMeshData {
        tag: "exterior_roof_cap",
        normals: vec![[0.0, 1.0, 0.0]; roof_pos.len()],
        uvs: vec![[0.0, 0.0]; roof_pos.len()],
        colors: vec![[120, 120, 120, 255]; roof_pos.len()],
        positions: roof_pos,
        indices: roof_idx,
        walkable_collider: true,
        nav_walkable: false,
        ..Default::default()
    });
}

#[test]
fn indoor_placement_exemptions_non_nav_roof_caps_and_nav_links_pass_audit_and_pathfind() {
    let mut world = World::new(7, 60, SimRole::Standalone);
    let mut mgr = WorldManager::new(32.0, 7);
    mgr.set_procgen_stages(vec![ProcGenDescriptor {
        slug: "indoor_room",
        priority: 0,
        generate: gen_indoor_room_with_roof_and_mezzanine,
    }]);
    mgr.queue_chunk(ChunkCoord::ZERO);
    mgr.flush_all_pending_for_tests(&mut world);

    // 1. Ceiling spotlight (`AuditPlacement3d::mounted()`), hover pickup (`floating()`),
    //    and origin-at-base floor lantern (`grounded_base()`) on a y=0.75 dais.
    let dais = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("dais"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            dais,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(10.0, 0.375, 10.0),
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            dais,
            Collider3d {
                half_extents: Vec3::new(1.5, 0.375, 1.5),
                active: true,
                ..Default::default()
            },
        )
        .unwrap();

    let lantern = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("base_origin_lantern"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            lantern,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(10.0, 0.75, 10.0),
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            lantern,
            Mesh3d {
                visible: true,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(lantern, AuditPlacement3d::grounded_base())
        .unwrap();

    let ceiling_light = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("ceiling_light"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            ceiling_light,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(8.0, 8.5, 8.0),
                scale: Vec3::ONE,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            ceiling_light,
            Mesh3d {
                visible: true,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(ceiling_light, AuditPlacement3d::mounted())
        .unwrap();

    let hover_orb = world
        .spawn_immediate(
            None,
            EntityFlags::DEFAULT_STATIC,
            Some("hover_orb"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            hover_orb,
            WorldTransform3d {
                chunk: ChunkCoord::ZERO,
                local_position: Vec3::new(6.0, 1.5, 6.0),
                scale: Vec3::splat(0.5),
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(
            hover_orb,
            Mesh3d {
                visible: true,
                ..Default::default()
            },
        )
        .unwrap();
    world
        .insert_component(hover_orb, AuditPlacement3d::floating())
        .unwrap();

    mgr.physics.sync_from_world(&world);
    mgr.nav.sync_dynamic_blockers(&world);

    let bounds = AuditBounds::ChunkBox {
        min: ChunkCoord::ZERO,
        max: ChunkCoord::ZERO,
    };

    // Before adding the lift NavLink3d: roof cap (`nav_walkable: false`) produced 0 roof islands,
    // so there are exactly 2 islands (floor + mezzanine) and 0 FloatingProp findings!
    let pre_link = mgr.audit_region(&world, &bounds, None);
    assert_eq!(
        pre_link
            .findings
            .iter()
            .filter(|f| f.kind == AuditLintKind::FloatingProp)
            .count(),
        0,
        "mounted, floating, and grounded_base props must trigger 0 FloatingProp defects: {:?}",
        pre_link.findings
    );
    assert_eq!(
        pre_link.nav_islands.island_count, 2,
        "non-nav roof cap must not bake as a 3rd island: {:?}",
        pre_link.nav_islands
    );

    // 2. Add a lift `NavLink3d` initially at rest (`active: false, traversable_in_audit: true`).
    let lift_start = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(17.0, 0.0, 22.0));
    let lift_end = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(19.0, 4.0, 22.0));
    let link_ent = world
        .spawn_immediate(
            None,
            EntityFlags::default(),
            Some("lift_link"),
            LineageId::DYNAMIC,
        )
        .unwrap();
    world
        .insert_component(
            link_ent,
            NavLink3d::between(lift_start, lift_end).with_active(false),
        )
        .unwrap();
    mgr.nav.sync_dynamic_blockers(&world);

    let with_inactive_link = mgr.audit_region(&world, &bounds, None);
    assert!(
        with_inactive_link.passed,
        "audit_region must pass with 0 findings when lift NavLink3d connects mezzanine: {:?}",
        with_inactive_link.findings
    );
    assert_eq!(with_inactive_link.nav_islands.island_count, 1);
    assert_eq!(with_inactive_link.nav_islands.disconnected_polygons, 0);

    let floor_pt = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(5.0, 0.0, 5.0));
    let mezz_pt = WorldPos3d::new(ChunkCoord::ZERO, Vec3::new(24.0, 4.0, 24.0));
    let mut path = Vec::new();
    assert!(
        !mgr.find_path(0, floor_pt, mezz_pt, &mut path),
        "inactive NavLink3d must not be traversed at runtime while lift/bridge is closed"
    );

    // 3. Activate the lift `NavLink3d` -> runtime A* traverses floor -> lift_start -> lift_end -> mezz!
    world
        .insert_component(
            link_ent,
            NavLink3d::one_way(lift_start, lift_end).with_active(true),
        )
        .unwrap();
    mgr.nav.sync_dynamic_blockers(&world);

    assert!(mgr.is_reachable(0, floor_pt, mezz_pt));
    assert!(
        mgr.find_path(0, floor_pt, mezz_pt, &mut path) && path.len() >= 3,
        "active NavLink3d must route across multi-floor island: {path:?}"
    );
    assert!(
        !mgr.is_reachable(0, mezz_pt, floor_pt),
        "one-way NavLink3d must not allow reverse traversal"
    );
}
